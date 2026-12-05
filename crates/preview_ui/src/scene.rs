//! SceneKit renderer for STL, OBJ, PLY, glTF, 3MF and USDZ.
//!
//! Thread split: `prepare` (background) parses the mesh and builds each object's vertex buffer in
//! Rust: positions plus per-face normals, interleaved and unindexed (3 vertices per triangle, 24
//! bytes each). `into_view` (main) wraps those bytes in `NSData` without copying and only then
//! creates SceneKit objects.
//!
//! Pane: no SceneKit, Metal or full `Mesh` in this (the main app) process. A 3MF package
//! thumbnail when there is one; otherwise the Quick Look thumbnail (rendered out of process),
//! else the file icon. Facts: binary STL is streamed (count from the header, bounds from the
//! triangles, nothing stored); other formats (3MF with a thumbnail too) are parsed for facts
//! only up to `PANE_PARSE_BYTES` and within the pane limits; above that, or when the parse
//! fails, only cheap facts are shown and the preview still appears.
//!
//! Viewer: an `SCNView` with camera control, Reset View / Fit / Wireframe and, for files with
//! several objects, an object list (popover) to hide objects. Every triangle is drawn, up to the
//! 5,000,000-triangle load limit (≈ 360 MB of vertex data, in the viewer process).
//!
//! USDZ: the pane uses the Quick Look thumbnail; the viewer loads `SCNScene(URL:)` on the main
//! thread (SceneKit owns the parsing; the viewer is its own process).
//!
//! Axes and units: SceneKit is Y-up. glTF is Y-up by specification; STL, OBJ, PLY and 3MF are
//! treated as Z-up (the 3D-printing convention) and turned so +Z points up. Scene units are
//! millimetres (`Mesh::unit_mm` applied on the model node).

use crate::apple::{SCALE, check, decode, image_view, ns_url, ql_preview_view, rect};
use crate::textview::{limits, thousands};
use crate::{Facts, Prepared, Purpose, Renderer, Request};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSButton, NSButtonType, NSColor, NSControlStateValueOff,
    NSControlStateValueOn, NSImageScaling, NSLineBreakMode, NSPopover, NSPopoverBehavior,
    NSScrollView, NSView, NSViewController,
};
use objc2_core_foundation::{CFData, CFRetained, CGFloat};
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    MainThreadMarker, NSArray, NSData, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRectEdge,
    NSSize, NSString,
};
use objc2_image_io::CGImageSource;
use objc2_quartz_core::CATransform3D;
use objc2_scene_kit::{
    SCNAntialiasingMode, SCNBoundingVolume, SCNCamera, SCNDebugOptions, SCNGeometry,
    SCNGeometryElement, SCNGeometryPrimitiveType, SCNGeometrySource,
    SCNGeometrySourceSemanticNormal, SCNGeometrySourceSemanticVertex, SCNLight,
    SCNLightTypeAmbient, SCNLightTypeDirectional, SCNLightingModelConstant,
    SCNLightingModelPhysicallyBased, SCNMaterial, SCNMatrix4, SCNNode, SCNScene, SCNSceneRenderer,
    SCNVector3, SCNView,
};
use preview::mesh::{Mesh, load_mesh};
use preview::threemf::thumbnail_3mf;
use preview::{Cancel, Error, Kind, MeshFormat};
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

/// Largest non-STL mesh file parsed in the pane, for facts only.
const PANE_PARSE_BYTES: u64 = 16 << 20;
/// Bytes per vertex: position then normal, 3 × f32 each.
const STRIDE: usize = 24;
/// Vertical field of view, degrees.
const FOV: f64 = 30.0;
/// Camera direction from the model centre (scene axes): front-right, above.
const VIEW_DIR: [f64; 3] = [0.8, 0.7, 1.0];
/// Framing radius used when there is nothing to frame (empty mesh, degenerate bounds).
const EMPTY_RADIUS: f64 = 10.0;
const GREY: [f32; 4] = [0.78, 0.78, 0.80, 1.0];
const TOOLBAR_H: f64 = 32.0;
const OBJECT_ROW_H: f64 = 22.0;
const OBJECT_LIST_W: f64 = 280.0;
const OBJECT_LIST_MAX_H: f64 = 320.0;
/// Objects listed in the popover (3MF plates rarely have more).
const OBJECT_LIST_MAX: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Up {
    Y,
    Z,
}

fn up_of(fmt: MeshFormat) -> Up {
    if fmt == MeshFormat::Gltf {
        Up::Y
    } else {
        Up::Z
    }
}

// ---- background: vertex buffers ----

/// One object's interleaved vertex buffer, built off the main thread.
struct ObjectBuffer {
    name: String,
    /// Native-endian f32 `[px, py, pz, nx, ny, nz]` per vertex, 3 vertices per triangle.
    vertices: Mapped,
    color: Option<[f32; 4]>,
    transform: [f32; 16],
}

/// A fixed-capacity byte buffer in its own anonymous memory mapping. Vertex buffers run to tens
/// of megabytes; the system allocator keeps freed blocks that size in the process footprint for
/// a long time, while an unmapped region is returned at once.
struct Mapped {
    ptr: NonNull<u8>,
    cap: usize,
    len: usize,
}

// SAFETY: the mapping is owned exclusively by this value.
unsafe impl Send for Mapped {}

impl Mapped {
    fn new(cap: usize) -> Result<Self, Error> {
        if cap == 0 {
            return Ok(Mapped {
                ptr: NonNull::dangling(),
                cap: 0,
                len: 0,
            });
        }
        // SAFETY: a fresh private anonymous mapping; checked for failure below.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                cap,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(Error::TooLarge);
        }
        Ok(Mapped {
            ptr: NonNull::new(p.cast()).ok_or(Error::TooLarge)?,
            cap,
            len: 0,
        })
    }

    fn len(&self) -> usize {
        self.len
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, values: &[f32]) {
        let n = std::mem::size_of_val(values);
        assert!(self.len + n <= self.cap, "vertex buffer overflow");
        // SAFETY: in bounds (checked above); source and mapping do not overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(
                values.as_ptr().cast::<u8>(),
                self.ptr.as_ptr().add(self.len),
                n,
            );
        }
        self.len += n;
    }

    /// The bytes as NSData without copying; the mapping goes when the NSData does.
    fn into_data(self) -> Retained<NSData> {
        let (ptr, cap, len) = (self.ptr, self.cap, self.len);
        std::mem::forget(self);
        let free = RcBlock::new(move |p: NonNull<c_void>, _: usize| {
            if cap > 0 {
                // SAFETY: unmapping the region this block was created for, exactly once.
                unsafe { libc::munmap(p.as_ptr(), cap) };
            }
        });
        // SAFETY: `ptr` is valid for `len` bytes until the deallocator runs.
        unsafe {
            NSData::initWithBytesNoCopy_length_deallocator(
                NSData::alloc(),
                ptr.cast(),
                len,
                Some(&free),
            )
        }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        if self.cap > 0 {
            // SAFETY: the mapping created in `new`, unmapped once.
            unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.cap) };
        }
    }
}

/// A mesh ready for SceneKit: everything but the Objective-C objects.
struct Built {
    objects: Vec<ObjectBuffer>,
    unit_mm: f32,
    up: Up,
    /// Millimetres, source axes, after transforms; zeros when empty.
    bounds: ([f32; 3], [f32; 3]),
}

fn finite(p: [f32; 3]) -> bool {
    p.iter().all(|c| c.is_finite())
}

fn face_normal(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let n = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len > 0.0 && len.is_finite() {
        [n[0] / len, n[1] / len, n[2] / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// Vertex buffers for every triangle. Triangles with out-of-range indices or non-finite
/// coordinates are skipped.
fn build(mesh: &Mesh, up: Up, cancel: &Cancel) -> Result<Built, Error> {
    let mut objects = Vec::with_capacity(mesh.objects.len());
    for o in &mesh.objects {
        check(cancel)?;
        let mut v = Mapped::new(o.indices.len() / 3 * 3 * STRIDE)?;
        for (i, t) in o.indices.as_chunks::<3>().0.iter().enumerate() {
            if i.is_multiple_of(65_536) {
                check(cancel)?;
            }
            let p = |k: usize| {
                o.positions
                    .get(t[k] as usize)
                    .copied()
                    .filter(|p| finite(*p))
            };
            let (Some(a), Some(b), Some(c)) = (p(0), p(1), p(2)) else {
                continue;
            };
            let n = face_normal(a, b, c);
            v.push(&[
                a[0], a[1], a[2], n[0], n[1], n[2], b[0], b[1], b[2], n[0], n[1], n[2], c[0], c[1],
                c[2], n[0], n[1], n[2],
            ]);
        }
        objects.push(ObjectBuffer {
            name: o.name.clone(),
            vertices: v,
            color: o.color,
            transform: o.transform,
        });
    }
    let (lo, hi) = mesh.bounds();
    let bounds = if finite(lo) && finite(hi) {
        (lo, hi)
    } else {
        ([0.0; 3], [0.0; 3])
    };
    Ok(Built {
        objects,
        unit_mm: mesh.unit_mm,
        up,
        bounds,
    })
}

// ---- facts ----

fn unit_name(fmt: MeshFormat, unit_mm: f32) -> String {
    match fmt {
        MeshFormat::Stl | MeshFormat::Obj | MeshFormat::Ply => "mm (assumed)".into(),
        MeshFormat::Gltf => "m".into(),
        MeshFormat::ThreeMf => {
            let named = [
                (0.001, "micron"),
                (1.0, "mm"),
                (10.0, "cm"),
                (25.4, "inch"),
                (304.8, "foot"),
                (1000.0, "m"),
            ];
            named
                .iter()
                .find(|(mm, _)| (unit_mm - mm).abs() <= mm * 1e-4)
                .map(|(_, n)| (*n).to_string())
                .unwrap_or_else(|| format!("{unit_mm} mm"))
        }
    }
}

/// What the facts are computed from: a parsed mesh or a streamed binary STL.
struct Summary {
    triangles: usize,
    objects: usize,
    /// Millimetres, source axes.
    bounds: ([f32; 3], [f32; 3]),
    unit_mm: f32,
}

impl Summary {
    fn of(mesh: &Mesh) -> Self {
        Summary {
            triangles: mesh.triangle_count(),
            objects: mesh.objects.len(),
            bounds: mesh.bounds(),
            unit_mm: mesh.unit_mm,
        }
    }
}

fn mesh_facts(m: &Summary, fmt: MeshFormat) -> Facts {
    let (lo, hi) = m.bounds;
    let d = |a: usize| {
        let v = hi[a] - lo[a];
        if v.is_finite() { v.max(0.0) } else { 0.0 }
    };
    // Width × depth × height: the vertical axis goes last.
    let (w, dep, h) = match up_of(fmt) {
        Up::Z => (d(0), d(1), d(2)),
        Up::Y => (d(0), d(2), d(1)),
    };
    Facts(vec![
        ("Triangles".into(), thousands(m.triangles)),
        ("Objects".into(), thousands(m.objects)),
        ("Size (mm)".into(), format!("{w:.1} × {dep:.1} × {h:.1}")),
        ("Units".into(), unit_name(fmt, m.unit_mm)),
    ])
}

/// Facts of a binary STL read as a stream: count from the header, bounds from the vertices,
/// nothing kept. `None` when the file is not an exactly sized binary STL.
fn binary_stl_summary(path: &Path, cancel: &Cancel) -> Result<Option<Summary>, Error> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut r = std::io::BufReader::with_capacity(1 << 16, file);
    let mut head = [0u8; 84];
    if len < 84 || r.read_exact(&mut head).is_err() {
        return Ok(None);
    }
    let n = u32::from_le_bytes([head[80], head[81], head[82], head[83]]) as u64;
    if len != 84 + 50 * n {
        return Ok(None);
    }
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    let mut rec = [0u8; 50];
    for i in 0..n {
        if i.is_multiple_of(65_536) {
            check(cancel)?;
        }
        r.read_exact(&mut rec)?;
        // Skip the 12-byte normal; then three vertices of three little-endian f32.
        for k in 0..9 {
            let o = 12 + 4 * k;
            let v = f32::from_le_bytes([rec[o], rec[o + 1], rec[o + 2], rec[o + 3]]);
            if v.is_finite() {
                lo[k % 3] = lo[k % 3].min(v);
                hi[k % 3] = hi[k % 3].max(v);
            }
        }
    }
    let bounds = if (0..3).all(|a| lo[a] <= hi[a]) {
        (lo, hi)
    } else {
        ([0.0; 3], [0.0; 3])
    };
    Ok(Some(Summary {
        triangles: n as usize,
        objects: 1,
        bounds,
        unit_mm: 1.0,
    }))
}

/// Pane facts without building a scene: streamed for binary STL, parsed for small files,
/// otherwise only what the format says.
fn pane_facts(path: &Path, fmt: MeshFormat, cancel: &Cancel) -> Result<Facts, Error> {
    if fmt == MeshFormat::Stl
        && let Some(s) = binary_stl_summary(path, cancel)?
    {
        return Ok(mesh_facts(&s, fmt));
    }
    if std::fs::metadata(path)?.len() <= PANE_PARSE_BYTES {
        let mesh = load_mesh(path, fmt, &limits(Purpose::Pane), cancel)?;
        return Ok(mesh_facts(&Summary::of(&mesh), fmt));
    }
    Ok(match fmt {
        MeshFormat::ThreeMf => Facts::default(),
        _ => Facts(vec![("Units".into(), unit_name(fmt, 1.0))]),
    })
}

/// `pane_facts`, but a file over the pane's limits or one that can't be read gives the facts
/// the format alone states (the preview is still shown); only cancellation is an error.
fn pane_facts_or_none(path: &Path, fmt: MeshFormat, cancel: &Cancel) -> Result<Facts, Error> {
    match pane_facts(path, fmt, cancel) {
        Err(Error::Cancelled) => Err(Error::Cancelled),
        Ok(f) => Ok(f),
        Err(_) => Ok(match fmt {
            MeshFormat::ThreeMf => Facts::default(),
            _ => Facts(vec![("Units".into(), unit_name(fmt, 1.0))]),
        }),
    }
}

// ---- main thread: scene assembly ----

fn v3(x: f64, y: f64, z: f64) -> SCNVector3 {
    SCNVector3 { x, y, z }
}

fn matrix(m: &[f32; 16]) -> SCNMatrix4 {
    // Column-major with the translation in m[12..15] is CATransform3D's row-vector layout.
    let c = |i: usize| m[i] as CGFloat;
    CATransform3D {
        m11: c(0),
        m12: c(1),
        m13: c(2),
        m14: c(3),
        m21: c(4),
        m22: c(5),
        m23: c(6),
        m24: c(7),
        m31: c(8),
        m32: c(9),
        m33: c(10),
        m34: c(11),
        m41: c(12),
        m42: c(13),
        m43: c(14),
        m44: c(15),
    }
}

/// Source axes and units → scene millimetres, Y-up.
fn model_matrix(up: Up, unit_mm: f32) -> SCNMatrix4 {
    let s = unit_mm as f64;
    let mut m = [0f32; 16];
    m[15] = 1.0;
    match up {
        Up::Y => {
            m[0] = s as f32;
            m[5] = s as f32;
            m[10] = s as f32;
        }
        // (x, y, z) → (x, z, −y)
        Up::Z => {
            m[0] = s as f32;
            m[6] = -s as f32;
            m[9] = s as f32;
        }
    }
    matrix(&m)
}

/// Millimetre bounds in source axes → scene axes.
fn scene_bounds(up: Up, (lo, hi): ([f32; 3], [f32; 3])) -> ([f64; 3], [f64; 3]) {
    let map = |p: [f32; 3]| -> [f64; 3] {
        let p = p.map(f64::from);
        match up {
            Up::Y => p,
            Up::Z => [p[0], p[2], -p[1]],
        }
    };
    let (a, b) = (map(lo), map(hi));
    (
        [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])],
        [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])],
    )
}

fn ns_color(c: [f32; 4]) -> Retained<NSColor> {
    let c = c.map(|v| (v as CGFloat).clamp(0.0, 1.0));
    NSColor::colorWithSRGBRed_green_blue_alpha(c[0], c[1], c[2], c[3])
}

fn as_any(o: &NSObject) -> &AnyObject {
    o
}

fn object_material(color: Option<[f32; 4]>) -> Retained<SCNMaterial> {
    // SAFETY: plain SceneKit material setup with valid contents objects.
    unsafe {
        let m = SCNMaterial::material();
        m.setLightingModelName(SCNLightingModelPhysicallyBased);
        m.diffuse()
            .setContents(Some(as_any(&ns_color(color.unwrap_or(GREY)))));
        m.metalness()
            .setContents(Some(as_any(&NSNumber::new_f64(0.0))));
        m.roughness()
            .setContents(Some(as_any(&NSNumber::new_f64(0.6))));
        // Mirrored transforms and inconsistent winding are common in printable meshes.
        m.setDoubleSided(true);
        m
    }
}

fn geometry(
    data: &NSData,
    vertex_count: usize,
    with_normals: bool,
    primitive: SCNGeometryPrimitiveType,
    primitive_count: usize,
) -> Retained<SCNGeometry> {
    let stride = if with_normals { STRIDE } else { 12 };
    // SAFETY: `data` holds `vertex_count` vertices of `stride` bytes laid out as described; the
    // element has no index data, which SceneKit reads as the implicit order 0, 1, 2, ….
    unsafe {
        let source = |semantic, offset: usize| {
            SCNGeometrySource::geometrySourceWithData_semantic_vectorCount_floatComponents_componentsPerVector_bytesPerComponent_dataOffset_dataStride(
                data,
                semantic,
                vertex_count as isize,
                true,
                3,
                4,
                offset as isize,
                stride as isize,
            )
        };
        let mut sources = vec![source(SCNGeometrySourceSemanticVertex, 0)];
        if with_normals {
            sources.push(source(SCNGeometrySourceSemanticNormal, 12));
        }
        let element =
            SCNGeometryElement::geometryElementWithData_primitiveType_primitiveCount_bytesPerIndex(
                None,
                primitive,
                primitive_count as isize,
                4,
            );
        SCNGeometry::geometryWithSources_elements(
            &NSArray::from_retained_slice(&sources),
            Some(&NSArray::from_retained_slice(&[element])),
        )
    }
}

/// The model node (named "model") and one child per object.
fn model_node(built: Built) -> (Retained<SCNNode>, Vec<Retained<SCNNode>>) {
    // SAFETY: SceneKit node setup on the main thread with valid objects.
    unsafe {
        let model = SCNNode::node();
        model.setName(Some(&NSString::from_str("model")));
        model.setTransform(model_matrix(built.up, built.unit_mm));
        let mut nodes = Vec::with_capacity(built.objects.len());
        for o in built.objects {
            let count = o.vertices.len() / STRIDE;
            let data = o.vertices.into_data();
            let g = geometry(
                &data,
                count,
                true,
                SCNGeometryPrimitiveType::Triangles,
                count / 3,
            );
            g.setFirstMaterial(Some(&object_material(o.color)));
            let node = SCNNode::nodeWithGeometry(Some(&g));
            node.setName(Some(&NSString::from_str(&o.name)));
            node.setTransform(matrix(&o.transform));
            model.addChildNode(&node);
            nodes.push(node);
        }
        (model, nodes)
    }
}

/// 1, 2 or 5 × 10ⁿ, at least `x`.
fn nice_step(x: f64) -> f64 {
    let p = 10f64.powf(x.log10().floor());
    let f = x / p;
    p * if f <= 1.0 {
        1.0
    } else if f <= 2.0 {
        2.0
    } else if f <= 5.0 {
        5.0
    } else {
        10.0
    }
}

/// Where the camera looks and how far out it must be to see everything.
#[derive(Debug, Clone, Copy)]
struct Framing {
    centre: [f64; 3],
    radius: f64,
    floor: f64,
}

impl Framing {
    fn new((lo, hi): ([f64; 3], [f64; 3])) -> Self {
        let centre = [0, 1, 2].map(|a| (lo[a] + hi[a]) / 2.0);
        let radius = 0.5
            * ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt();
        if centre.iter().all(|c| c.is_finite()) && radius.is_finite() && radius > 1e-6 {
            Framing {
                centre,
                radius,
                floor: lo[1],
            }
        } else {
            let c = if centre.iter().all(|c| c.is_finite()) {
                centre
            } else {
                [0.0; 3]
            };
            Framing {
                centre: c,
                radius: EMPTY_RADIUS,
                floor: c[1],
            }
        }
    }

    fn target(&self) -> SCNVector3 {
        v3(self.centre[0], self.centre[1], self.centre[2])
    }
}

/// Soft grid lines on the floor under the model.
fn grid_node(f: &Framing, dark: bool) -> Retained<SCNNode> {
    let extent = f.radius * 3.0;
    let step = nice_step(extent / 12.0);
    let half = (extent / 2.0 / step).ceil() * step;
    let (cx, cz) = (
        (f.centre[0] / step).round() * step,
        (f.centre[2] / step).round() * step,
    );
    let lines = (2.0 * half / step).round() as i64;
    let mut pts: Vec<u8> = Vec::with_capacity(((lines + 1) * 4 * 12) as usize);
    let y = f.floor as f32;
    let mut push = |x: f64, z: f64| {
        for c in [x as f32, y, z as f32] {
            pts.extend_from_slice(&c.to_ne_bytes());
        }
    };
    for i in 0..=lines {
        let o = -half + i as f64 * step;
        push(cx + o, cz - half);
        push(cx + o, cz + half);
        push(cx - half, cz + o);
        push(cx + half, cz + o);
    }
    let count = pts.len() / 12;
    let data = NSData::from_vec(pts);
    let g = geometry(
        &data,
        count,
        false,
        SCNGeometryPrimitiveType::Line,
        count / 2,
    );
    // SAFETY: SceneKit material and node setup with valid objects.
    unsafe {
        let m = SCNMaterial::material();
        m.setLightingModelName(SCNLightingModelConstant);
        let c = if dark {
            [0.62, 0.62, 0.64, 1.0]
        } else {
            [0.45, 0.45, 0.47, 1.0]
        };
        m.diffuse().setContents(Some(as_any(&ns_color(c))));
        m.setTransparency(0.35);
        m.setDoubleSided(true);
        g.setFirstMaterial(Some(&m));
        let node = SCNNode::nodeWithGeometry(Some(&g));
        node.setName(Some(&NSString::from_str("grid")));
        node.setCastsShadow(false);
        node
    }
}

/// A camera (named "camera") looking at the model from a 3/4 view, with a key light that follows
/// it.
fn camera_node(f: &Framing, aspect: f64) -> Retained<SCNNode> {
    let half_v = (FOV / 2.0).to_radians();
    let half_h = (half_v.tan() * aspect.max(0.1)).atan();
    let dist = f.radius / half_v.min(half_h).sin() * 1.1;
    let len = VIEW_DIR.iter().map(|d| d * d).sum::<f64>().sqrt();
    let pos = [0, 1, 2].map(|a| f.centre[a] + VIEW_DIR[a] / len * dist);
    // SAFETY: SceneKit camera, light and node setup with valid objects.
    unsafe {
        let cam = SCNCamera::camera();
        cam.setFieldOfView(FOV);
        cam.setAutomaticallyAdjustsZRange(true);
        let node = SCNNode::node();
        node.setName(Some(&NSString::from_str("camera")));
        node.setCamera(Some(&cam));
        node.setPosition(v3(pos[0], pos[1], pos[2]));
        node.lookAt(f.target());
        let key = SCNLight::light();
        key.setType(SCNLightTypeDirectional);
        key.setIntensity(700.0);
        let key_node = SCNNode::node();
        key_node.setLight(Some(&key));
        // Slightly above and left of the eye so faces facing the camera are not flat.
        key_node.setEulerAngles(v3(0.25, -0.2, 0.0));
        node.addChildNode(&key_node);
        node
    }
}

fn background(dark: bool) -> Retained<NSColor> {
    if dark {
        NSColor::colorWithSRGBRed_green_blue_alpha(0.16, 0.16, 0.17, 1.0)
    } else {
        NSColor::colorWithSRGBRed_green_blue_alpha(0.94, 0.94, 0.95, 1.0)
    }
}

/// A scene with everything the pane and viewer need to drive it.
struct Assembled {
    scene: Retained<SCNScene>,
    camera: Retained<SCNNode>,
    model: Retained<SCNNode>,
    objects: Vec<Retained<SCNNode>>,
    framing: Framing,
    empty: bool,
}

/// Add camera, lights, grid and background around `model` (already in scene millimetres).
fn stage(
    model: Retained<SCNNode>,
    objects: Vec<Retained<SCNNode>>,
    bounds: ([f64; 3], [f64; 3]),
    empty: bool,
    dark: bool,
    aspect: f64,
) -> Assembled {
    let framing = Framing::new(bounds);
    // SAFETY: SceneKit scene graph setup with valid objects.
    unsafe {
        let scene = SCNScene::scene();
        scene
            .background()
            .setContents(Some(as_any(&background(dark))));
        let root = scene.rootNode();
        root.addChildNode(&model);
        root.addChildNode(&grid_node(&framing, dark));
        let ambient = SCNLight::light();
        ambient.setType(SCNLightTypeAmbient);
        ambient.setIntensity(350.0);
        let ambient_node = SCNNode::node();
        ambient_node.setLight(Some(&ambient));
        root.addChildNode(&ambient_node);
        // Light from straight above so top faces read brightest.
        let top = SCNLight::light();
        top.setType(SCNLightTypeDirectional);
        top.setIntensity(500.0);
        let top_node = SCNNode::node();
        top_node.setLight(Some(&top));
        top_node.setEulerAngles(v3(-std::f64::consts::FRAC_PI_2, 0.0, 0.0));
        root.addChildNode(&top_node);
        let camera = camera_node(&framing, aspect);
        root.addChildNode(&camera);
        Assembled {
            scene,
            camera,
            model,
            objects,
            framing,
            empty,
        }
    }
}

fn assemble(built: Built, dark: bool, aspect: f64) -> Assembled {
    let bounds = scene_bounds(built.up, built.bounds);
    let empty = built.objects.iter().all(|o| o.vertices.is_empty());
    let (model, objects) = model_node(built);
    stage(model, objects, bounds, empty, dark, aspect)
}

/// The SceneKit scene for `mesh` (treated as Z-up): a node named "model" with one child per
/// object, a "camera" framing the model's bounds from a 3/4 view, a "grid" floor and lights.
pub fn scene_for(mesh: &Mesh, _mtm: MainThreadMarker) -> Retained<SCNScene> {
    let never: Cancel = Default::default();
    let built = build(mesh, Up::Z, &never).expect("not cancellable");
    assemble(built, false, 1.5).scene
}

fn aspect((w, h): (f64, f64)) -> f64 {
    if w > 0.0 && h > 0.0 { w / h } else { 1.5 }
}

// ---- pane ----

/// Another renderer's view (Quick Look's thumbnail) with this renderer's facts.
struct WithFacts {
    inner: Box<dyn Prepared>,
    facts: Facts,
}

impl Prepared for WithFacts {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        self.inner.into_view(mtm)
    }
    fn renderer(&self) -> Option<&'static str> {
        self.inner.renderer()
    }
}

/// A 3MF package thumbnail, decoded off the main thread, with the model's facts when a
/// bounded parse could read them.
struct PackageThumbnail {
    image: CFRetained<CGImage>,
    size: (f64, f64),
    facts: Facts,
}

impl Prepared for PackageThumbnail {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        let (w, h) = (
            CGImage::width(Some(&self.image)) as f64,
            CGImage::height(Some(&self.image)) as f64,
        );
        let img = crate::apple::ns_image(&self.image, Some(NSSize::new(w / SCALE, h / SCALE)));
        let iv = image_view(&img, self.size, mtm);
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        Retained::into_super(Retained::into_super(iv))
    }
}

fn decode_png(png: &[u8], size: (f64, f64)) -> Option<CFRetained<CGImage>> {
    let data = CFData::from_bytes(png);
    // SAFETY: valid data, no options.
    let src = unsafe { CGImageSource::with_data(&data, None) }?;
    decode(&src, size.0.max(size.1).max(16.0) * SCALE)
}

// ---- viewer ----

pub struct SceneViewerIvars {
    scn: Retained<SCNView>,
    camera: Retained<SCNNode>,
    home: SCNMatrix4,
    model: Retained<SCNNode>,
    objects: Vec<Retained<SCNNode>>,
    target: SCNVector3,
    empty: bool,
    popover: RefCell<Option<Retained<NSPopover>>>,
}

define_class!(
    /// The 3D viewer: an SCNView with a small toolbar above it.
    // SAFETY: NSView has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerriteSceneViewer"]
    #[ivars = SceneViewerIvars]
    pub struct SceneViewer;

    unsafe impl NSObjectProtocol for SceneViewer {}

    impl SceneViewer {
        #[unsafe(method(resetView:))]
        fn reset_view(&self, _sender: Option<&AnyObject>) {
            self.reset();
        }

        #[unsafe(method(fitView:))]
        fn fit_view(&self, _sender: Option<&AnyObject>) {
            let iv = self.ivars();
            if iv.empty {
                self.reset();
                return;
            }
            // SAFETY: SceneKit camera controller calls on the main thread.
            unsafe {
                let cc = iv.scn.defaultCameraController();
                cc.setPointOfView(iv.scn.pointOfView().as_deref());
                cc.frameNodes(&NSArray::from_slice(&[&*iv.model]));
                cc.setTarget(iv.target);
            }
        }

        #[unsafe(method(toggleWireframe:))]
        fn toggle_wireframe(&self, sender: Option<&NSButton>) {
            let scn = &self.ivars().scn;
            // SAFETY: reading and setting SCNView debug options.
            let on = unsafe {
                let opts = scn.debugOptions();
                let on = !opts.contains(SCNDebugOptions::RenderAsWireframe);
                let opts = if on {
                    opts | SCNDebugOptions::RenderAsWireframe
                } else {
                    opts - SCNDebugOptions::RenderAsWireframe
                };
                scn.setDebugOptions(opts);
                on
            };
            if let Some(b) = sender {
                b.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
            }
        }

        #[unsafe(method(showObjects:))]
        fn show_objects(&self, sender: &NSButton) {
            let mtm = self.mtm();
            let list = self.object_list(mtm);
            let vc = NSViewController::new(mtm);
            vc.setView(&list);
            let pop = NSPopover::new(mtm);
            pop.setBehavior(NSPopoverBehavior::Transient);
            pop.setContentViewController(Some(&vc));
            pop.setContentSize(list.frame().size);
            pop.showRelativeToRect_ofView_preferredEdge(sender.bounds(), sender, NSRectEdge::MaxY);
            self.ivars().popover.replace(Some(pop));
        }

        #[unsafe(method(toggleObject:))]
        fn toggle_object(&self, sender: &NSButton) {
            if let Some(node) = self.ivars().objects.get(sender.tag().max(0) as usize) {
                // SAFETY: hiding a node of this view's scene.
                unsafe { node.setHidden(sender.state() == NSControlStateValueOff) };
            }
        }
    }
);

impl SceneViewer {
    fn new(a: Assembled, size: (f64, f64), dark: bool, mtm: MainThreadMarker) -> Retained<Self> {
        let (w, h) = size;
        let scene_h = (h - TOOLBAR_H).max(0.0);
        // SAFETY: SCNView setup on the main thread.
        let scn = unsafe {
            let scn = SCNView::initWithFrame_options(SCNView::alloc(mtm), rect(w, scene_h), None);
            scn.setScene(Some(&a.scene));
            scn.setPointOfView(Some(&a.camera));
            scn.setAllowsCameraControl(true);
            scn.setAntialiasingMode(SCNAntialiasingMode::Multisampling4X);
            scn.setBackgroundColor(&background(dark));
            scn.defaultCameraController().setTarget(a.framing.target());
            scn
        };
        scn.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        // SAFETY: reading the camera node's transform.
        let home = unsafe { a.camera.transform() };
        let multi = a.objects.len() > 1;
        let this = Self::alloc(mtm).set_ivars(SceneViewerIvars {
            scn: scn.clone(),
            camera: a.camera,
            home,
            model: a.model,
            objects: a.objects,
            target: a.framing.target(),
            empty: a.empty,
            popover: RefCell::new(None),
        });
        // SAFETY: NSView's designated initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect(w, h)] };
        this.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        this.addSubview(&scn);
        let mut actions = vec![
            ("Reset View", sel!(resetView:)),
            ("Fit", sel!(fitView:)),
            ("Wireframe", sel!(toggleWireframe:)),
        ];
        if multi {
            actions.push(("Objects", sel!(showObjects:)));
        }
        let mut x = 8.0;
        for (title, action) in actions {
            // SAFETY: the target is this view, which owns the button; the action is defined above.
            let b = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(&this),
                    Some(action),
                    mtm,
                )
            };
            if title == "Wireframe" {
                b.setButtonType(NSButtonType::PushOnPushOff);
            }
            b.sizeToFit();
            let s = b.frame().size;
            b.setFrameOrigin(NSPoint::new(x, scene_h + (TOOLBAR_H - s.height) / 2.0));
            b.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewMinYMargin
                    | NSAutoresizingMaskOptions::ViewMaxXMargin,
            );
            this.addSubview(&b);
            x += s.width + 4.0;
        }
        this
    }

    fn reset(&self) {
        let iv = self.ivars();
        // SAFETY: SceneKit camera calls on the main thread.
        unsafe {
            iv.camera.setTransform(iv.home);
            iv.scn.setPointOfView(Some(&iv.camera));
            let cc = iv.scn.defaultCameraController();
            cc.setPointOfView(Some(&iv.camera));
            cc.setTarget(iv.target);
        }
    }

    /// Checkboxes to show or hide each object.
    fn object_list(&self, mtm: MainThreadMarker) -> Retained<NSView> {
        let objects = &self.ivars().objects;
        let n = objects.len().min(OBJECT_LIST_MAX);
        let content_h = n as f64 * OBJECT_ROW_H + 8.0;
        let doc = NSView::initWithFrame(NSView::alloc(mtm), rect(OBJECT_LIST_W, content_h));
        for (i, node) in objects.iter().take(n).enumerate() {
            // SAFETY: reading the node's name and hidden flag.
            let (name, hidden) = unsafe { (node.name(), node.isHidden()) };
            let name = name
                .map(|s| s.to_string())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Object {}", i + 1));
            // SAFETY: the target is this view, which outlives the popover; action defined above.
            let b = unsafe {
                NSButton::checkboxWithTitle_target_action(
                    &NSString::from_str(&name),
                    Some(self),
                    Some(sel!(toggleObject:)),
                    mtm,
                )
            };
            b.setTag(i as isize);
            b.setState(if hidden {
                NSControlStateValueOff
            } else {
                NSControlStateValueOn
            });
            b.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
            b.setFrame(objc2_foundation::NSRect::new(
                NSPoint::new(8.0, content_h - 4.0 - (i + 1) as f64 * OBJECT_ROW_H),
                NSSize::new(OBJECT_LIST_W - 16.0, OBJECT_ROW_H),
            ));
            doc.addSubview(&b);
        }
        let h = content_h.min(OBJECT_LIST_MAX_H);
        let sv = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(OBJECT_LIST_W, h));
        sv.setHasVerticalScroller(true);
        sv.setAutohidesScrollers(true);
        sv.setDrawsBackground(false);
        sv.setDocumentView(Some(&doc));
        // Start at the top of the list.
        doc.scrollPoint(NSPoint::new(0.0, content_h));
        Retained::into_super(sv)
    }
}

struct MeshViewer {
    built: Built,
    facts: Facts,
    size: (f64, f64),
    dark: bool,
}

impl Prepared for MeshViewer {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        let a = assemble(self.built, self.dark, aspect(self.size));
        Retained::into_super(SceneViewer::new(a, self.size, self.dark, mtm))
    }
}

struct UsdzViewer {
    path: PathBuf,
    size: (f64, f64),
    dark: bool,
}

/// The USDZ scene, re-parented under a "model" node and staged like a mesh.
fn usdz_assembled(path: &Path, dark: bool, aspect: f64) -> Option<Assembled> {
    // SAFETY: SceneKit loads the file; scene graph calls on the main thread.
    unsafe {
        let loaded = SCNScene::sceneWithURL_options_error(&ns_url(path), None).ok()?;
        let model = SCNNode::node();
        model.setName(Some(&NSString::from_str("model")));
        for child in loaded.rootNode().childNodes().iter() {
            child.removeFromParentNode();
            model.addChildNode(&child);
        }
        let mut lo = v3(0.0, 0.0, 0.0);
        let mut hi = v3(0.0, 0.0, 0.0);
        let has_box = model.getBoundingBoxMin_max(&mut lo, &mut hi);
        let bounds = if has_box {
            ([lo.x, lo.y, lo.z], [hi.x, hi.y, hi.z])
        } else {
            ([0.0; 3], [0.0; 3])
        };
        Some(stage(model, Vec::new(), bounds, !has_box, dark, aspect))
    }
}

impl Prepared for UsdzViewer {
    fn facts(&self) -> Facts {
        Facts::default()
    }
    fn into_view(self: Box<Self>, mtm: MainThreadMarker) -> Retained<NSView> {
        match usdz_assembled(&self.path, self.dark, aspect(self.size)) {
            Some(a) => Retained::into_super(SceneViewer::new(a, self.size, self.dark, mtm)),
            // SceneKit could not read it; Quick Look may.
            None => Retained::into_super(ql_preview_view(&self.path, self.size, mtm)),
        }
    }
}

// ---- renderer ----

/// Meshes (STL, OBJ, PLY, glTF, 3MF) and USDZ.
pub struct Scene;

impl Scene {
    fn prepare_mesh(
        &self,
        req: &Request,
        fmt: MeshFormat,
        cancel: &Cancel,
    ) -> Result<Box<dyn Prepared>, Error> {
        if req.purpose == Purpose::Pane && fmt == MeshFormat::ThreeMf {
            let image = thumbnail_3mf(&req.path).and_then(|png| decode_png(&png, req.size));
            check(cancel)?;
            if let Some(image) = image {
                let facts = pane_facts_or_none(&req.path, fmt, cancel)?;
                return Ok(Box::new(PackageThumbnail {
                    image,
                    size: req.size,
                    facts,
                }));
            }
        }
        if req.purpose == Purpose::Pane {
            let facts = pane_facts_or_none(&req.path, fmt, cancel)?;
            check(cancel)?;
            return Ok(Box::new(WithFacts {
                inner: crate::apple::to_quicklook(req, cancel)?,
                facts,
            }));
        }
        let mesh = load_mesh(&req.path, fmt, &limits(req.purpose), cancel)?;
        let facts = mesh_facts(&Summary::of(&mesh), fmt);
        let built = build(&mesh, up_of(fmt), cancel)?;
        drop(mesh);
        Ok(Box::new(MeshViewer {
            built,
            facts,
            size: req.size,
            dark: req.dark,
        }))
    }
}

impl Renderer for Scene {
    fn name(&self) -> &'static str {
        "scene"
    }
    fn supports(&self, kind: &Kind, _: Purpose) -> bool {
        matches!(kind, Kind::Mesh(_) | Kind::Usdz)
    }
    fn prepare(&self, req: &Request, cancel: &Cancel) -> Result<Box<dyn Prepared>, Error> {
        check(cancel)?;
        match (&req.kind, req.purpose) {
            (Kind::Usdz, Purpose::Pane) => crate::apple::to_quicklook(req, cancel),
            (Kind::Usdz, Purpose::Viewer) => Ok(Box::new(UsdzViewer {
                path: req.path.clone(),
                size: req.size,
                dark: req.dark,
            })),
            (Kind::Mesh(fmt), _) => self.prepare_mesh(req, *fmt, cancel),
            _ => Err(Error::Unsupported),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use preview::mesh::{IDENTITY, MeshObject};

    fn strip(n: usize) -> MeshObject {
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        for i in 0..n {
            let x = i as f32;
            let base = positions.len() as u32;
            positions.extend([[x, 0.0, 0.0], [x + 1.0, 0.0, 0.0], [x, 1.0, 0.0]]);
            indices.extend([base, base + 1, base + 2]);
        }
        MeshObject {
            name: String::new(),
            positions,
            indices,
            color: None,
            transform: IDENTITY,
        }
    }

    fn triangles(b: &Built) -> usize {
        b.objects
            .iter()
            .map(|o| o.vertices.len() / STRIDE / 3)
            .sum()
    }

    #[test]
    fn every_triangle_is_built() {
        let mesh = Mesh {
            objects: vec![strip(1001), strip(999)],
            unit_mm: 1.0,
        };
        let b = build(&mesh, Up::Z, &Cancel::default()).unwrap();
        assert_eq!(triangles(&b), 2000);
    }

    #[test]
    fn bad_triangles_are_skipped() {
        let mut o = strip(3);
        o.positions[4] = [f32::NAN, 0.0, 0.0];
        o.indices.extend([0, 1, 99]);
        let mesh = Mesh {
            objects: vec![o],
            unit_mm: 1.0,
        };
        let b = build(&mesh, Up::Z, &Cancel::default()).unwrap();
        assert_eq!(triangles(&b), 2);
    }

    #[test]
    fn normals_are_unit_and_per_face() {
        assert_eq!(
            face_normal([0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
            [0.0, 0.0, 1.0]
        );
        // Degenerate faces get a fixed normal, never NaN.
        assert_eq!(face_normal([0.0; 3], [0.0; 3], [0.0; 3]), [0.0, 0.0, 1.0]);
    }

    #[test]
    fn cancel_stops_building() {
        let mesh = Mesh {
            objects: vec![strip(10)],
            unit_mm: 1.0,
        };
        let cancel = Cancel::default();
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(matches!(
            build(&mesh, Up::Z, &cancel),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn empty_bounds_frame_without_nan() {
        let f = Framing::new(([0.0; 3], [0.0; 3]));
        assert_eq!(f.radius, EMPTY_RADIUS);
        let f = Framing::new(([f64::NAN; 3], [f64::INFINITY; 3]));
        assert!(f.centre.iter().all(|c| c.is_finite()));
    }

    #[test]
    fn z_up_maps_to_scene_y_up() {
        let (lo, hi) = scene_bounds(Up::Z, ([0.0, 0.0, 0.0], [10.0, 20.0, 30.0]));
        assert_eq!((lo, hi), ([0.0, 0.0, -20.0], [10.0, 30.0, 0.0]));
    }

    #[test]
    fn grid_steps_are_round() {
        assert_eq!(nice_step(0.7), 1.0);
        assert_eq!(nice_step(1.3), 2.0);
        assert_eq!(nice_step(3.0), 5.0);
        assert_eq!(nice_step(42.0), 50.0);
    }

    #[test]
    fn unit_names() {
        assert_eq!(unit_name(MeshFormat::ThreeMf, 25.4), "inch");
        assert_eq!(unit_name(MeshFormat::ThreeMf, 1.0), "mm");
        assert_eq!(unit_name(MeshFormat::Gltf, 1000.0), "m");
        assert_eq!(unit_name(MeshFormat::Stl, 1.0), "mm (assumed)");
    }
}
