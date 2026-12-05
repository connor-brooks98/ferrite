//! Triangle mesh model and loaders for STL, OBJ, PLY and glTF/GLB.

use crate::{Cancel, Error, Limits, MeshFormat};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::Ordering;

pub const IDENTITY: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

#[derive(Debug, Clone, PartialEq)]
pub struct MeshObject {
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub color: Option<[f32; 4]>,
    /// Column-major, applied at draw time.
    pub transform: [f32; 16],
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    pub objects: Vec<MeshObject>,
    /// 1.0 = millimetres; STL/OBJ/PLY are assumed mm, glTF metres -> 1000.0.
    pub unit_mm: f32,
}

impl Mesh {
    pub fn triangle_count(&self) -> usize {
        self.objects.iter().map(|o| o.indices.len() / 3).sum()
    }

    /// Axis-aligned bounds after transforms, in millimetres. Empty mesh gives zeros.
    pub fn bounds(&self) -> ([f32; 3], [f32; 3]) {
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for o in &self.objects {
            let m = &o.transform;
            for p in &o.positions {
                for (axis, (l, h)) in lo.iter_mut().zip(hi.iter_mut()).enumerate() {
                    let v =
                        (m[axis] * p[0] + m[4 + axis] * p[1] + m[8 + axis] * p[2] + m[12 + axis])
                            * self.unit_mm;
                    *l = l.min(v);
                    *h = h.max(v);
                }
            }
        }
        if lo[0] > hi[0] {
            return ([0.0; 3], [0.0; 3]);
        }
        (lo, hi)
    }
}

pub fn load_mesh(
    path: &Path,
    fmt: MeshFormat,
    limits: &Limits,
    cancel: &Cancel,
) -> Result<Mesh, Error> {
    check_cancel(cancel)?;
    match fmt {
        MeshFormat::Stl => load_stl(path, limits, cancel),
        MeshFormat::Obj => load_obj(path, limits, cancel),
        MeshFormat::Ply => load_ply(path, limits, cancel),
        MeshFormat::Gltf => load_gltf(path, limits, cancel),
        MeshFormat::ThreeMf => crate::threemf::load_3mf(path, limits, cancel),
    }
}

fn check_cancel(cancel: &Cancel) -> Result<(), Error> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

/// Run a dependency call that might panic on hostile input; a panic becomes `Malformed`.
fn guarded<T>(f: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    catch_unwind(AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(Error::Malformed("parser failed on invalid data".into())))
}

/// Reader that aborts with an I/O error as soon as `cancel` is set.
struct CancelRead<'a, R> {
    inner: R,
    cancel: &'a Cancel,
}

impl<R: Read> Read for CancelRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("cancelled"));
        }
        self.inner.read(buf)
    }
}

fn cancel_reader<'a>(
    path: &Path,
    cancel: &'a Cancel,
) -> Result<BufReader<CancelRead<'a, File>>, Error> {
    Ok(BufReader::new(CancelRead {
        inner: File::open(path)?,
        cancel,
    }))
}

/// A parse failure while `cancel` is set is a cancellation, not a malformed file.
fn or_cancelled(cancel: &Cancel, e: Error) -> Error {
    if cancel.load(Ordering::Relaxed) {
        Error::Cancelled
    } else {
        e
    }
}

fn malformed(e: impl std::fmt::Display) -> Error {
    Error::Malformed(e.to_string())
}

fn name_of(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn mm_mesh(objects: Vec<MeshObject>) -> Mesh {
    Mesh {
        objects,
        unit_mm: 1.0,
    }
}

// ---- STL ----

fn load_stl(path: &Path, limits: &Limits, cancel: &Cancel) -> Result<Mesh, Error> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut head = [0u8; 84];
    let n = file.read(&mut head)?;
    let mut binary_tris = None;
    if n == 84 {
        let claimed = u32::from_le_bytes([head[80], head[81], head[82], head[83]]) as u64;
        let exact_binary = len == 84 + 50 * claimed;
        if claimed > limits.triangles as u64 && (exact_binary || !head.starts_with(b"solid")) {
            return Err(Error::TooLarge);
        }
        if exact_binary {
            binary_tris = Some(claimed as usize);
        }
    }
    let mut reader = BufReader::new(File::open(path)?);
    guarded(|| {
        let iter = stl_io::create_stl_reader(&mut reader).map_err(malformed)?;
        // A binary STL states its triangle count: size the buffer once. Growing a 1M-triangle
        // mesh by doubling frees 1–24 MB blocks on the way, which macOS keeps dirty.
        let mut positions: Vec<[f32; 3]> = Vec::with_capacity(binary_tris.unwrap_or(0) * 3);
        for (i, tri) in iter.enumerate() {
            if i >= limits.triangles {
                return Err(Error::TooLarge);
            }
            if i % 4096 == 0 {
                check_cancel(cancel)?;
            }
            let tri = tri.map_err(malformed)?;
            positions.extend(tri.vertices.iter().map(|v| [v[0], v[1], v[2]]));
        }
        let indices = (0..positions.len() as u32).collect();
        Ok(mm_mesh(vec![MeshObject {
            name: name_of(path),
            positions,
            indices,
            color: None,
            transform: IDENTITY,
        }]))
    })
}

// ---- OBJ ----

/// Longest OBJ line the prescan will buffer; longer lines are rejected as malformed.
const OBJ_MAX_LINE: u64 = 1 << 20;

/// Cheap line scan that rejects over-limit files before tobj allocates anything.
fn obj_prescan(path: &Path, limits: &Limits, cancel: &Cancel) -> Result<(), Error> {
    obj_count(&mut cancel_reader(path, cancel)?, limits, cancel).map(|_| ())
}

/// Counts (triangles, vertices) the way tobj will see them, stopping with TooLarge at the limits.
/// tobj reads `BufRead::lines()` (strict UTF-8) and tokenises with `str::split_whitespace()`
/// (Unicode White_Space); the first token names the statement. This mirrors both.
fn obj_count(
    reader: &mut impl BufRead,
    limits: &Limits,
    cancel: &Cancel,
) -> Result<(usize, usize), Error> {
    let (mut tris, mut verts) = (0usize, 0usize);
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader
            .take(OBJ_MAX_LINE + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| or_cancelled(cancel, Error::Io(e)))?;
        if n == 0 {
            return Ok((tris, verts));
        }
        if n as u64 > OBJ_MAX_LINE && line.last() != Some(&b'\n') {
            return Err(Error::Malformed("OBJ line too long".into()));
        }
        let text = std::str::from_utf8(&line)
            .map_err(|_| Error::Malformed("OBJ is not valid UTF-8".into()))?;
        let mut tokens = text.split_whitespace();
        match tokens.next() {
            Some("f") => tris += tokens.count().saturating_sub(2),
            Some("v") => verts += 1,
            _ => {}
        }
        if tris > limits.triangles || verts > limits.triangles.saturating_mul(3) {
            return Err(Error::TooLarge);
        }
    }
}

fn load_obj(path: &Path, limits: &Limits, cancel: &Cancel) -> Result<Mesh, Error> {
    obj_prescan(path, limits, cancel)?;
    let mut reader = cancel_reader(path, cancel)?;
    let opts = tobj::LoadOptions {
        triangulate: true,
        single_index: true,
        ignore_points: true,
        ignore_lines: true,
    };
    // Materials are ignored: the viewer shades with a default colour.
    let (models, _) = guarded(|| {
        tobj::load_obj_buf(&mut reader, &opts, |_| Ok(Default::default())).map_err(malformed)
    })
    .map_err(|e| or_cancelled(cancel, e))?;
    let mut total = 0usize;
    let mut objects = Vec::with_capacity(models.len());
    for m in models {
        check_cancel(cancel)?;
        let mesh = m.mesh;
        total += mesh.indices.len() / 3;
        if total > limits.triangles {
            return Err(Error::TooLarge);
        }
        let positions: Vec<[f32; 3]> = mesh.positions.as_chunks::<3>().0.to_vec();
        if mesh.indices.iter().any(|&i| i as usize >= positions.len()) {
            return Err(Error::Malformed("index out of range".into()));
        }
        objects.push(MeshObject {
            name: m.name,
            positions,
            indices: mesh.indices,
            color: None,
            transform: IDENTITY,
        });
    }
    Ok(mm_mesh(objects))
}

// ---- PLY ----
//
// ply-rs parses the header only. Its payload reader builds one struct per declared element
// before anything can be checked (40 bytes each: a 16 MB file of narrow vertices or of a
// custom element became up to 1 GB in the pane). The payload is streamed here instead: values
// are read one at a time, only vertex positions and face indices are kept, and every other
// element and property is read through and dropped.

/// Most vertex indices one face may list.
const PLY_MAX_FACE: u64 = 1 << 16;
/// Longest ASCII payload line read.
const PLY_MAX_LINE: u64 = 1 << 20;

/// The fewest payload bytes one element of `def` can take: binary, the sum of its scalar sizes
/// (a list at least its count); ASCII, one digit and one separator per property.
fn ply_min_bytes(def: &ply_rs::ply::ElementDef, encoding: ply_rs::ply::Encoding) -> u64 {
    use ply_rs::ply::{Encoding, PropertyType, ScalarType};
    if encoding == Encoding::Ascii {
        return 2 * def.properties.len() as u64;
    }
    let size = |t: &ScalarType| match t {
        ScalarType::Char | ScalarType::UChar => 1,
        ScalarType::Short | ScalarType::UShort => 2,
        ScalarType::Int | ScalarType::UInt | ScalarType::Float => 4,
        ScalarType::Double => 8,
    };
    def.properties
        .values()
        .map(|p| match &p.data_type {
            PropertyType::Scalar(t) | PropertyType::List(t, _) => size(t),
        })
        .sum()
}

/// Streams numeric values from a PLY payload, binary or ASCII.
struct PlyValues<R> {
    r: R,
    encoding: ply_rs::ply::Encoding,
    /// ASCII: the current line and the read position in it.
    line: String,
    at: usize,
}

impl<R: BufRead> PlyValues<R> {
    fn next(&mut self, t: &ply_rs::ply::ScalarType) -> Result<f64, Error> {
        use ply_rs::ply::{Encoding, ScalarType as S};
        let eof = || Error::Malformed("PLY payload ends early".into());
        if self.encoding == Encoding::Ascii {
            let tok = self.token()?.ok_or_else(eof)?;
            return tok
                .parse::<f64>()
                .map_err(|_| Error::Malformed("bad PLY value".into()));
        }
        let mut b = [0u8; 8];
        let n = match t {
            S::Char | S::UChar => 1,
            S::Short | S::UShort => 2,
            S::Int | S::UInt | S::Float => 4,
            S::Double => 8,
        };
        self.r.read_exact(&mut b[..n]).map_err(|_| eof())?;
        let be = self.encoding == Encoding::BinaryBigEndian;
        let mut a = [0u8; 8];
        a[..n].copy_from_slice(&b[..n]);
        if be {
            a[..n].reverse();
        }
        let le2 = [a[0], a[1]];
        let le4 = [a[0], a[1], a[2], a[3]];
        Ok(match t {
            S::Char => f64::from(a[0] as i8),
            S::UChar => f64::from(a[0]),
            S::Short => f64::from(i16::from_le_bytes(le2)),
            S::UShort => f64::from(u16::from_le_bytes(le2)),
            S::Int => f64::from(i32::from_le_bytes(le4)),
            S::UInt => f64::from(u32::from_le_bytes(le4)),
            S::Float => f64::from(f32::from_le_bytes(le4)),
            S::Double => f64::from_le_bytes(a),
        })
    }

    /// The next whitespace-separated token, reading lines as needed (`None` at the end).
    fn token(&mut self) -> Result<Option<&str>, Error> {
        loop {
            let rest = &self.line[self.at..];
            let skip = rest.len() - rest.trim_start().len();
            self.at += skip;
            if self.at < self.line.len() {
                let rest = &self.line[self.at..];
                let len = rest.find(char::is_whitespace).unwrap_or(rest.len());
                let start = self.at;
                self.at += len;
                return Ok(Some(&self.line[start..start + len]));
            }
            self.line.clear();
            self.at = 0;
            let n = (&mut self.r)
                .take(PLY_MAX_LINE + 1)
                .read_line(&mut self.line)
                .map_err(|_| Error::Malformed("PLY line is not text".into()))?;
            if n == 0 {
                return Ok(None);
            }
            if n as u64 > PLY_MAX_LINE {
                return Err(Error::Malformed("PLY line too long".into()));
            }
        }
    }

    /// ASCII: one element per line, so drop what is left of this one.
    fn end_element(&mut self) {
        self.at = self.line.len();
    }
}

/// A list length: a whole, non-negative number.
fn ply_count(v: f64) -> Result<u64, Error> {
    if v >= 0.0 && v.fract() == 0.0 && v <= u32::MAX as f64 {
        Ok(v as u64)
    } else {
        Err(Error::Malformed("bad PLY list length".into()))
    }
}

fn load_ply(path: &Path, limits: &Limits, cancel: &Cancel) -> Result<Mesh, Error> {
    use ply_rs::ply::PropertyType;
    let file_len = std::fs::metadata(path)?.len();
    let mut reader = cancel_reader(path, cancel)?;
    let header = guarded(|| {
        ply_rs::parser::Parser::<ply_rs::ply::DefaultElement>::new()
            .read_header(&mut reader)
            .map_err(malformed)
    })?;
    // Everything is checked on the header, before a payload byte is read.
    let mut need = 0u64;
    for def in header.elements.values() {
        let min = ply_min_bytes(def, header.encoding);
        if min == 0 && def.count > 0 {
            return Err(Error::Malformed(format!(
                "element {} has no properties",
                def.name
            )));
        }
        need = need.saturating_add((def.count as u64).saturating_mul(min));
        if need > file_len {
            return Err(Error::Malformed(
                "element counts exceed the file size".into(),
            ));
        }
        let cap = match def.name.as_str() {
            "vertex" => {
                for axis in ["x", "y", "z"] {
                    if !matches!(
                        def.properties.get(axis).map(|p| &p.data_type),
                        Some(PropertyType::Scalar(_))
                    ) {
                        return Err(Error::Malformed("vertex without x, y, z".into()));
                    }
                }
                limits.triangles.saturating_mul(3)
            }
            // Every face yields at least one triangle.
            "face" => limits.triangles,
            _ => usize::MAX,
        };
        if def.count > cap {
            return Err(Error::TooLarge);
        }
    }
    let mut values = PlyValues {
        r: reader,
        encoding: header.encoding,
        line: String::new(),
        at: 0,
    };
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut face: Vec<i64> = Vec::new();
    let result = (|| {
        for def in header.elements.values() {
            check_cancel(cancel)?;
            let is_vertex = def.name == "vertex";
            let is_face = def.name == "face";
            for i in 0..def.count {
                if i % 4096 == 0 {
                    check_cancel(cancel)?;
                }
                let mut pos = [0f32; 3];
                face.clear();
                for (key, prop) in &def.properties {
                    match &prop.data_type {
                        PropertyType::Scalar(t) => {
                            let v = values.next(t)?;
                            if is_vertex {
                                match key.as_str() {
                                    "x" => pos[0] = v as f32,
                                    "y" => pos[1] = v as f32,
                                    "z" => pos[2] = v as f32,
                                    _ => {}
                                }
                            }
                        }
                        PropertyType::List(count_type, item_type) => {
                            let n = ply_count(values.next(count_type)?)?;
                            let keep =
                                is_face && (key == "vertex_indices" || key == "vertex_index");
                            if keep && n > PLY_MAX_FACE {
                                return Err(Error::Malformed("PLY face too large".into()));
                            }
                            for _ in 0..n {
                                let v = values.next(item_type)?;
                                if keep {
                                    face.push(v as i64);
                                }
                            }
                        }
                    }
                }
                values.end_element();
                if is_vertex {
                    positions.push(pos);
                } else if is_face && face.len() >= 3 {
                    if face.iter().any(|&v| v < 0 || v as usize >= positions.len()) {
                        return Err(Error::Malformed("index out of range".into()));
                    }
                    // Triangle fan around the first vertex.
                    for k in 1..face.len() - 1 {
                        indices.extend([face[0] as u32, face[k] as u32, face[k + 1] as u32]);
                    }
                    if indices.len() / 3 > limits.triangles {
                        return Err(Error::TooLarge);
                    }
                }
            }
        }
        Ok(())
    })();
    result.map_err(|e| or_cancelled(cancel, e))?;
    Ok(mm_mesh(vec![MeshObject {
        name: name_of(path),
        positions,
        indices,
        color: None,
        transform: IDENTITY,
    }]))
}

// ---- glTF / GLB ----

fn base64_decode(s: &str) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return Err(Error::Malformed("invalid base64".into())),
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

fn mat_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut r = [0.0; 16];
    for c in 0..4 {
        for row in 0..4 {
            r[c * 4 + row] = (0..4).map(|k| a[k * 4 + row] * b[c * 4 + k]).sum();
        }
    }
    r
}

/// Read at most `budget` bytes of `path`; more is `TooLarge` (checked before reading, and
/// again while reading in case the file grows).
fn read_capped(path: &Path, budget: u64) -> Result<Vec<u8>, Error> {
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    if len > budget {
        return Err(Error::TooLarge);
    }
    let mut out = Vec::with_capacity(len as usize);
    f.take(budget + 1).read_to_end(&mut out)?;
    if out.len() as u64 > budget {
        return Err(Error::TooLarge);
    }
    Ok(out)
}

fn load_buffer(
    src: gltf::buffer::Source,
    blob: &mut Option<Vec<u8>>,
    dir: &Path,
    limits: &Limits,
    budget: &mut u64,
) -> Result<Vec<u8>, Error> {
    match src {
        gltf::buffer::Source::Bin => blob
            .take()
            .ok_or_else(|| Error::Malformed("missing GLB binary chunk".into())),
        gltf::buffer::Source::Uri(uri) => {
            if let Some(rest) = uri.strip_prefix("data:") {
                let (meta, payload) = rest
                    .split_once(',')
                    .ok_or_else(|| Error::Malformed("bad data URI".into()))?;
                if !meta.ends_with(";base64") {
                    return Err(Error::Malformed("unsupported data URI".into()));
                }
                base64_decode(payload)
            } else if uri.contains("://") {
                Err(Error::Unsupported)
            } else {
                let name = uri.replace("%20", " ");
                let p = Path::new(&name);
                // Only plain sibling file names: no directories, no traversal.
                if p.file_name().map(Path::new) != Some(p) || name == ".." {
                    return Err(Error::Malformed("buffer path outside model folder".into()));
                }
                let path = dir.join(p);
                // Follows a symlink; stat never downloads a cloud-only file nor blocks on a FIFO.
                let meta = std::fs::metadata(&path)?;
                if !meta.is_file() {
                    return Err(Error::Malformed("buffer is not a regular file".into()));
                }
                if !limits.read_cloud && crate::is_dataless(&path, &meta) {
                    return Err(Error::Unsupported);
                }
                if meta.len() > *budget {
                    return Err(Error::TooLarge);
                }
                let data = read_capped(&path, *budget)?;
                *budget -= data.len() as u64;
                Ok(data)
            }
        }
    }
}

/// Graph nodes and mesh primitives visited at most: glTF does not require nodes to form a
/// tree, so a DAG can describe exponentially many paths.
const GLTF_MAX_VISITS: usize = 200_000;
/// Mesh instances kept at most.
const GLTF_MAX_OBJECTS: usize = 100_000;

/// Check an accessor against the vertex limit and the real buffer data before gltf reads it:
/// view-backed data must lie inside its view and buffer, and data without a view (zeros,
/// possibly patched by sparse values) may not exceed the bytes actually loaded.
fn check_accessor(
    acc: &gltf::Accessor,
    buffers: &[Vec<u8>],
    max_count: usize,
) -> Result<(), Error> {
    let bad = || Error::Malformed("accessor outside its buffer".into());
    let count = acc.count();
    if count > max_count {
        return Err(Error::TooLarge);
    }
    let size = acc.size();
    let view_fits =
        |view: &gltf::buffer::View, offset: usize, stride: usize, n: usize, elem: usize| {
            let buf = buffers.get(view.buffer().index()).ok_or_else(bad)?;
            let end = view.offset().checked_add(view.length()).ok_or_else(bad)?;
            if end > buf.len() {
                return Err(bad());
            }
            if n == 0 {
                return Ok(());
            }
            let need = stride
                .checked_mul(n - 1)
                .and_then(|v| v.checked_add(elem))
                .and_then(|v| v.checked_add(offset))
                .ok_or_else(bad)?;
            if need > view.length() {
                Err(bad())
            } else {
                Ok(())
            }
        };
    match acc.view() {
        Some(view) => {
            let stride = view.stride().unwrap_or(size).max(size);
            view_fits(&view, acc.offset(), stride, count, size)?;
        }
        None => {
            let real: usize = buffers.iter().map(Vec::len).sum();
            if count.checked_mul(size).is_none_or(|n| n > real) {
                return Err(bad());
            }
        }
    }
    if let Some(sp) = acc.sparse() {
        let n = sp.count();
        if n > count {
            return Err(bad());
        }
        let idx = sp.indices();
        let isz = idx.index_type().size();
        view_fits(&idx.view(), idx.offset(), isz, n, isz)?;
        let vals = sp.values();
        view_fits(&vals.view(), vals.offset(), size, n, size)?;
    }
    Ok(())
}

struct GltfCtx<'a> {
    buffers: &'a [Vec<u8>],
    limits: &'a Limits,
    cancel: &'a Cancel,
    total: usize,
    /// Vertices read so far, across all instances.
    verts: usize,
    visits: usize,
    objects: Vec<MeshObject>,
}

fn walk_node(
    node: gltf::Node,
    parent: &[f32; 16],
    depth: usize,
    cx: &mut GltfCtx,
) -> Result<(), Error> {
    check_cancel(cx.cancel)?;
    if depth > 64 {
        return Err(Error::Malformed("node hierarchy too deep".into()));
    }
    cx.visits += 1;
    if cx.visits > GLTF_MAX_VISITS {
        return Err(Error::TooLarge);
    }
    let local: [f32; 16] = {
        let m = node.transform().matrix();
        std::array::from_fn(|i| m[i / 4][i % 4])
    };
    let world = mat_mul(parent, &local);
    if let Some(mesh) = node.mesh() {
        for prim in mesh.primitives() {
            // Every primitive visit counts, skipped ones too: a DAG can reach a mesh of many
            // primitives very many times.
            cx.visits += 1;
            if cx.visits > GLTF_MAX_VISITS {
                return Err(Error::TooLarge);
            }
            if cx.visits.is_multiple_of(4096) {
                check_cancel(cx.cancel)?;
            }
            if prim.mode() != gltf::mesh::Mode::Triangles {
                continue;
            }
            let expected = prim
                .indices()
                .map(|a| a.count())
                .or_else(|| prim.get(&gltf::Semantic::Positions).map(|a| a.count()))
                .unwrap_or(0)
                / 3;
            if cx.total + expected > cx.limits.triangles {
                return Err(Error::TooLarge);
            }
            if cx.objects.len() >= GLTF_MAX_OBJECTS {
                return Err(Error::TooLarge);
            }
            let max_verts = cx.limits.triangles.saturating_mul(3);
            let Some(pos_acc) = prim.get(&gltf::Semantic::Positions) else {
                continue;
            };
            check_accessor(&pos_acc, cx.buffers, max_verts - cx.verts.min(max_verts))?;
            if let Some(idx) = prim.indices() {
                check_accessor(&idx, cx.buffers, max_verts)?;
            }
            cx.verts += pos_acc.count();
            let reader = prim.reader(|b| cx.buffers.get(b.index()).map(|v| v.as_slice()));
            let Some(pos) = reader.read_positions() else {
                continue;
            };
            let positions: Vec<[f32; 3]> = pos.collect();
            let indices: Vec<u32> = match reader.read_indices() {
                Some(i) => i.into_u32().collect(),
                None => (0..positions.len() as u32).collect(),
            };
            let indices = indices[..indices.len() / 3 * 3].to_vec();
            if indices.iter().any(|&i| i as usize >= positions.len()) {
                return Err(Error::Malformed("index out of range".into()));
            }
            cx.total += indices.len() / 3;
            let c = prim.material().pbr_metallic_roughness().base_color_factor();
            cx.objects.push(MeshObject {
                name: node
                    .name()
                    .or_else(|| mesh.name())
                    .unwrap_or("mesh")
                    .to_string(),
                positions,
                indices,
                color: Some(c),
                transform: world,
            });
        }
    }
    for child in node.children() {
        walk_node(child, &world, depth + 1, cx)?;
    }
    Ok(())
}

fn load_gltf(path: &Path, limits: &Limits, cancel: &Cancel) -> Result<Mesh, Error> {
    // The file and its external buffers share one byte budget.
    let bytes = read_capped(path, limits.gltf_bytes)?;
    let mut budget = limits.gltf_bytes - bytes.len() as u64;
    let dir = path.parent().unwrap_or(Path::new("."));
    guarded(|| {
        let gltf::Gltf { document, mut blob } =
            gltf::Gltf::from_slice(&bytes).map_err(malformed)?;
        let mut buffers = Vec::new();
        for b in document.buffers() {
            check_cancel(cancel)?;
            let data = load_buffer(b.source(), &mut blob, dir, limits, &mut budget)?;
            if data.len() < b.length() {
                return Err(Error::Malformed("buffer shorter than declared".into()));
            }
            buffers.push(data);
        }
        let mut cx = GltfCtx {
            buffers: &buffers,
            limits,
            cancel,
            total: 0,
            verts: 0,
            visits: 0,
            objects: Vec::new(),
        };
        let scene = document
            .default_scene()
            .or_else(|| document.scenes().next());
        match scene {
            Some(s) => {
                for n in s.nodes() {
                    walk_node(n, &IDENTITY, 0, &mut cx)?;
                }
            }
            None => {
                for n in document.nodes() {
                    walk_node(n, &IDENTITY, 0, &mut cx)?;
                }
            }
        }
        Ok(Mesh {
            objects: cx.objects,
            unit_mm: 1000.0,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::AtomicBool};

    fn count(src: &str) -> Result<(usize, usize), Error> {
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        let limits = Limits {
            triangles: 1000,
            ..Limits::VIEWER
        };
        obj_count(&mut src.as_bytes(), &limits, &cancel)
    }

    #[test]
    fn prescan_counts_like_tobj_tokenisation() {
        for prefix in [
            "", " ", "\t", "\u{00A0}", "\u{3000}", "\u{2003}", "\u{0085}",
        ] {
            let face = format!("{prefix}f 1 2 3 4\r\n");
            assert_eq!(count(&face).unwrap(), (2, 0), "prefix {prefix:?}");
            let vert = format!("{prefix}v\t0 0 0\n");
            assert_eq!(count(&vert).unwrap(), (0, 1), "prefix {prefix:?}");
        }
        assert_eq!(
            count("vt 0 0\nvn 0 0 1\n# f 1 2 3\nfoo 1 2 3\n").unwrap(),
            (0, 0)
        );
    }

    #[test]
    fn prescan_rejects_invalid_utf8_like_tobj() {
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        let r = obj_count(&mut &b"f 1 2 3\n\xff\n"[..], &Limits::VIEWER, &cancel);
        assert!(matches!(r, Err(Error::Malformed(_))));
    }
}
