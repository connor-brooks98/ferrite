//! SceneKit renderer for meshes, 3MF and USDZ. Like `tests/apple.rs`, this target has
//! `harness = false`: `main` creates an NSApplication that can never activate (Prohibited
//! policy), never orders a window front, and runs each check on the main thread. SceneKit renders
//! offscreen only (SCNViews are never put in a window).

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSButton, NSImageView, NSView};
use objc2_foundation::{MainThreadMarker, NSString, NSURL};
use objc2_scene_kit::{
    SCNDebugOptions, SCNGeometrySourceSemanticNormal, SCNGeometrySourceSemanticVertex, SCNNode,
    SCNScene, SCNSceneRenderer, SCNView,
};
use preview::mesh::{IDENTITY, Mesh, MeshObject};
use preview::{Cancel, Kind, MeshFormat};
use preview_ui::scene::scene_for;
use preview_ui::{Facts, Prepared, Purpose, Request, pick, prepare_guarded};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn live() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn request(path: &Path, kind: Kind, purpose: Purpose) -> Request {
    Request {
        path: path.to_path_buf(),
        kind,
        purpose,
        size: (600.0, 400.0),
        dark: false,
    }
}

fn prepare(req: &Request) -> Box<dyn Prepared> {
    assert_eq!(pick(&req.kind, req.purpose).name(), "scene");
    match prepare_guarded(pick(&req.kind, req.purpose), req, &live()) {
        Ok(p) => p,
        Err(e) => panic!("prepare failed for {}: {e:?}", req.path.display()),
    }
}

fn fact<'a>(facts: &'a Facts, label: &str) -> Option<&'a str> {
    facts
        .0
        .iter()
        .find(|(l, _)| l == label)
        .map(|(_, v)| v.as_str())
}

fn descendants(v: &Retained<NSView>) -> Vec<Retained<NSView>> {
    let mut out = vec![v.clone()];
    for s in v.subviews().iter() {
        out.extend(descendants(&s));
    }
    out
}

fn find_all<T: objc2::DowncastTarget>(v: &Retained<NSView>) -> Vec<Retained<T>> {
    descendants(v)
        .into_iter()
        .filter_map(|d| {
            let any: Retained<AnyObject> = d.into();
            any.downcast::<T>().ok()
        })
        .collect()
}

fn find<T: objc2::DowncastTarget>(v: &Retained<NSView>) -> Option<Retained<T>> {
    find_all(v).into_iter().next()
}

fn button(v: &Retained<NSView>, title: &str) -> Option<Retained<NSButton>> {
    find_all::<NSButton>(v)
        .into_iter()
        .find(|b| b.title().to_string() == title)
}

fn click(b: &NSButton) {
    // SAFETY: sends the button's action to its target; no window or event involved.
    unsafe { b.performClick(None) };
}

fn nodes(n: &SCNNode) -> Vec<Retained<SCNNode>> {
    let mut out = Vec::new();
    for c in unsafe { n.childNodes() }.iter() {
        out.extend(nodes(&c));
        out.push(c);
    }
    out
}

fn named(scene: &SCNScene, name: &str) -> Retained<SCNNode> {
    let root = unsafe { scene.rootNode() };
    nodes(&root)
        .into_iter()
        .find(|n| unsafe { n.name() }.is_some_and(|s| s.to_string() == name))
        .unwrap_or_else(|| panic!("no node named {name}"))
}

fn geometry_nodes(n: &SCNNode) -> Vec<Retained<SCNNode>> {
    nodes(n)
        .into_iter()
        .filter(|c| unsafe { c.geometry() }.is_some())
        .collect()
}

fn triangle(offset: f32) -> MeshObject {
    MeshObject {
        name: format!("t{offset}"),
        positions: vec![
            [offset, 0.0, 0.0],
            [offset + 10.0, 0.0, 0.0],
            [offset, 10.0, 0.0],
        ],
        indices: vec![0, 1, 2],
        color: None,
        transform: IDENTITY,
    }
}

struct Dir(tempfile::TempDir);
impl Dir {
    fn new() -> Self {
        Dir(tempfile::tempdir().unwrap())
    }
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
}

// ---- 3MF fixtures ----

const NS: &str = r#"xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02""#;

const RELS: &str = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/><Relationship Target="/Metadata/thumbnail.png" Id="rel1" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail"/></Relationships>"#;

const CUBE: &str = r#"<mesh><vertices>
<vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="1" y="1" z="0"/><vertex x="0" y="1" z="0"/>
<vertex x="0" y="0" z="1"/><vertex x="1" y="0" z="1"/><vertex x="1" y="1" z="1"/><vertex x="0" y="1" z="1"/>
</vertices><triangles>
<triangle v1="0" v2="2" v3="1"/><triangle v1="0" v2="3" v3="2"/><triangle v1="4" v2="5" v3="6"/><triangle v1="4" v2="6" v3="7"/>
<triangle v1="0" v2="1" v3="5"/><triangle v1="0" v2="5" v3="4"/><triangle v1="1" v2="2" v3="6"/><triangle v1="1" v2="6" v3="5"/>
<triangle v1="2" v2="3" v3="7"/><triangle v1="2" v2="7" v3="6"/><triangle v1="3" v2="0" v3="4"/><triangle v1="3" v2="4" v3="7"/>
</triangles></mesh>"#;

/// A 1×1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0xd, 0xa, 0x1a, 0xa, 0x0, 0x0, 0x0, 0xd, 0x49, 0x48, 0x44, 0x52, 0x0,
    0x0, 0x0, 0x1, 0x0, 0x0, 0x0, 0x1, 0x8, 0x4, 0x0, 0x0, 0x0, 0xb5, 0x1c, 0xc, 0x2, 0x0, 0x0,
    0x0, 0xb, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64, 0x60, 0x0, 0x0, 0x0, 0x6, 0x0, 0x2,
    0x30, 0x81, 0xd0, 0x2f, 0x0, 0x0, 0x0, 0x0, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn three_mf(unit: &str, resources: &str, build: &str, thumbnail: bool) -> Vec<u8> {
    let model = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><model unit="{unit}" {NS}><resources>{resources}</resources><build>{build}</build></model>"#
    );
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    let mut parts: Vec<(&str, &[u8])> = vec![
        ("_rels/.rels", RELS.as_bytes()),
        ("3D/3dmodel.model", model.as_bytes()),
    ];
    if thumbnail {
        parts.push(("Metadata/thumbnail.png", PNG));
    }
    for (name, data) in parts {
        w.start_file(name, opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn cube_3mf(unit: &str, thumbnail: bool) -> Vec<u8> {
    three_mf(
        unit,
        &format!(r#"<object id="1" type="model">{CUBE}</object>"#),
        r#"<item objectid="1"/>"#,
        thumbnail,
    )
}

fn two_cubes_3mf() -> Vec<u8> {
    three_mf(
        "millimeter",
        &format!(
            r#"<object id="1" name="Left" type="model">{CUBE}</object><object id="2" name="Right" type="model">{CUBE}</object>"#
        ),
        r#"<item objectid="1"/><item objectid="2" transform="1 0 0 0 1 0 0 0 1 3 0 0"/>"#,
        false,
    )
}

/// Binary STL with `n` small triangles spread over a 100 mm square.
fn binary_stl(n: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(84 + 50 * n as usize);
    out.extend_from_slice(&[0u8; 80]);
    out.extend_from_slice(&n.to_le_bytes());
    let side = (n as f32).sqrt().ceil().max(1.0);
    for i in 0..n {
        let (x, y) = (
            (i as f32 % side) / side * 100.0,
            (i as f32 / side).floor() / side * 100.0,
        );
        let z = (x * 0.05).sin() * 5.0;
        out.extend_from_slice(&[0u8; 12]);
        for p in [[x, y, z], [x + 0.1, y, z], [x, y + 0.1, z + 0.1]] {
            for c in p {
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
        out.extend_from_slice(&[0u8; 2]);
    }
    out
}

/// This process's physical footprint (what Activity Monitor shows as Memory), in MB.
fn footprint_mb() -> f64 {
    /// `struct rusage_info_v0` from <sys/resource.h>.
    #[repr(C)]
    #[derive(Default)]
    struct RusageInfoV0 {
        uuid: [u8; 16],
        user_time: u64,
        system_time: u64,
        pkg_idle_wkups: u64,
        interrupt_wkups: u64,
        pageins: u64,
        wired_size: u64,
        resident_size: u64,
        phys_footprint: u64,
        proc_start_abstime: u64,
        proc_exit_abstime: u64,
    }
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut RusageInfoV0) -> i32;
    }
    let mut info = RusageInfoV0::default();
    // SAFETY: RUSAGE_INFO_V0 (0) fills exactly a rusage_info_v0.
    let rc = unsafe { proc_pid_rusage(std::process::id() as i32, 0, &mut info) };
    assert_eq!(rc, 0);
    info.phys_footprint as f64 / (1024.0 * 1024.0)
}

// ---- checks ----

fn scene_has_node_per_object(mtm: MainThreadMarker) {
    let mesh = Mesh {
        objects: vec![triangle(0.0), triangle(20.0)],
        unit_mm: 1.0,
    };
    let scene = scene_for(&mesh, mtm);
    let model = named(&scene, "model");
    assert_eq!(geometry_nodes(&model).len(), 2);
    // Camera and grid exist outside the model.
    named(&scene, "camera");
    named(&scene, "grid");
}

fn normals_count_matches(mtm: MainThreadMarker) {
    let mesh = Mesh {
        objects: vec![triangle(0.0)],
        unit_mm: 1.0,
    };
    let scene = scene_for(&mesh, mtm);
    let nodes = geometry_nodes(&named(&scene, "model"));
    let geometry = unsafe { nodes[0].geometry() }.unwrap();
    for semantic in [unsafe { SCNGeometrySourceSemanticNormal }, unsafe {
        SCNGeometrySourceSemanticVertex
    }] {
        let sources = unsafe { geometry.geometrySourcesForSemantic(semantic) };
        assert_eq!(sources.count(), 1);
        assert_eq!(unsafe { sources.objectAtIndex(0).vectorCount() }, 3);
    }
}

fn facts_size_mm(_: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("cube.3mf", &cube_3mf("inch", false));
    let facts = prepare(&request(
        &p,
        Kind::Mesh(MeshFormat::ThreeMf),
        Purpose::Viewer,
    ))
    .facts();
    assert_eq!(fact(&facts, "Size (mm)"), Some("25.4 × 25.4 × 25.4"));
    assert_eq!(fact(&facts, "Triangles"), Some("12"));
    assert_eq!(fact(&facts, "Objects"), Some("1"));
    assert_eq!(fact(&facts, "Units"), Some("inch"));
}

fn pane_uses_3mf_thumbnail(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("thumb.3mf", &cube_3mf("millimeter", true));
    let before = preview::threemf::load_3mf_calls();
    let prepared = prepare(&request(&p, Kind::Mesh(MeshFormat::ThreeMf), Purpose::Pane));
    // The package thumbnail is shown, and the (small) model is parsed for its facts.
    assert_eq!(preview::threemf::load_3mf_calls(), before + 1);
    let facts = prepared.facts();
    assert_eq!(
        fact(&facts, "Size (mm)"),
        Some("1.0 × 1.0 × 1.0"),
        "{facts:?}"
    );
    assert_eq!(fact(&facts, "Triangles"), Some("12"));
    assert_eq!(prepared.renderer(), None);
    let view = prepared.into_view(mtm);
    let any: Retained<AnyObject> = view.into();
    assert!(any.downcast::<NSImageView>().is_ok());
    // Without a thumbnail the (small) mesh is parsed for facts; the view is Quick Look's.
    let p = d.write("plain.3mf", &cube_3mf("millimeter", false));
    let view = prepare(&request(&p, Kind::Mesh(MeshFormat::ThreeMf), Purpose::Pane)).into_view(mtm);
    assert_eq!(preview::threemf::load_3mf_calls(), before + 2);
    assert!(find::<NSImageView>(&view).is_some());
}

/// A 3MF over the pane's parse limit (or one whose model can't be read) still shows its
/// thumbnail, without facts.
fn pane_3mf_thumbnail_without_facts_over_limits(mtm: MainThreadMarker) {
    let d = Dir::new();
    // 17 MB of incompressible bytes, stored: the file is over the pane's 16 MB parse limit.
    let mut junk = vec![0u8; 17 << 20];
    let mut x: u32 = 0x1234_5678;
    for b in junk.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = x as u8;
    }
    let base = cube_3mf("millimeter", true);
    let mut w = zip::ZipWriter::new_append(std::io::Cursor::new(base)).unwrap();
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    w.start_file("Metadata/junk.bin", stored).unwrap();
    w.write_all(&junk).unwrap();
    let big = w.finish().unwrap().into_inner();
    let p = d.write("big.3mf", &big);
    let before = preview::threemf::load_3mf_calls();
    let prepared = prepare(&request(&p, Kind::Mesh(MeshFormat::ThreeMf), Purpose::Pane));
    assert_eq!(
        preview::threemf::load_3mf_calls(),
        before,
        "parsed over the limit"
    );
    assert_eq!(fact(&prepared.facts(), "Triangles"), None);
    let any: Retained<AnyObject> = prepared.into_view(mtm).into();
    assert!(any.downcast::<NSImageView>().is_ok());
    // A thumbnail with an unreadable model: thumbnail, no facts, no failure.
    let p = d.write("bad.3mf", &three_mf("millimeter", "", "", true));
    let prepared = prepare(&request(&p, Kind::Mesh(MeshFormat::ThreeMf), Purpose::Pane));
    assert_eq!(fact(&prepared.facts(), "Triangles"), None);
    let any: Retained<AnyObject> = prepared.into_view(mtm).into();
    assert!(any.downcast::<NSImageView>().is_ok());
}

fn empty_mesh_is_handled(mtm: MainThreadMarker) {
    let d = Dir::new();
    // Every build item is empty: the loader returns a mesh with no objects.
    let data = three_mf(
        "millimeter",
        r#"<object id="1" type="model"><mesh><vertices/><triangles/></mesh></object>"#,
        r#"<item objectid="1"/>"#,
        false,
    );
    let p = d.write("empty.3mf", &data);
    for purpose in [Purpose::Pane, Purpose::Viewer] {
        let prepared = prepare(&request(&p, Kind::Mesh(MeshFormat::ThreeMf), purpose));
        let facts = prepared.facts();
        assert_eq!(fact(&facts, "Triangles"), Some("0"));
        assert_eq!(fact(&facts, "Size (mm)"), Some("0.0 × 0.0 × 0.0"));
        let view = prepared.into_view(mtm);
        if purpose == Purpose::Viewer {
            let scn = find::<SCNView>(&view).expect("SCNView");
            let pov = unsafe { scn.pointOfView() }.expect("camera");
            let pos = unsafe { pov.position() };
            assert!(pos.x.is_finite() && pos.y.is_finite() && pos.z.is_finite());
            // Fit and Reset must not misbehave with nothing to frame.
            click(&button(&view, "Fit").unwrap());
            click(&button(&view, "Reset View").unwrap());
            let pos = unsafe { scn.pointOfView().unwrap().position() };
            assert!(pos.x.is_finite() && pos.y.is_finite() && pos.z.is_finite());
        }
    }
    // A binary STL with no triangles: one object, zero vertices.
    let p = d.write("empty.stl", &binary_stl(0));
    for purpose in [Purpose::Pane, Purpose::Viewer] {
        let prepared = prepare(&request(&p, Kind::Mesh(MeshFormat::Stl), purpose));
        assert_eq!(fact(&prepared.facts(), "Triangles"), Some("0"));
        let view = prepared.into_view(mtm);
        if purpose == Purpose::Viewer {
            click(&button(&view, "Fit").unwrap());
        }
    }
    // An empty Mesh straight into scene_for.
    let scene = scene_for(
        &Mesh {
            objects: vec![],
            unit_mm: 1.0,
        },
        mtm,
    );
    let cam = named(&scene, "camera");
    assert!(unsafe { cam.position() }.z.is_finite());
}

fn viewer_has_controls(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("two.3mf", &two_cubes_3mf());
    let prepared = prepare(&request(
        &p,
        Kind::Mesh(MeshFormat::ThreeMf),
        Purpose::Viewer,
    ));
    assert_eq!(fact(&prepared.facts(), "Objects"), Some("2"));
    let view = prepared.into_view(mtm);
    let scn = find::<SCNView>(&view).expect("SCNView");
    assert!(unsafe { scn.allowsCameraControl() });
    let scene = unsafe { scn.scene() }.unwrap();
    assert_eq!(geometry_nodes(&named(&scene, "model")).len(), 2);
    for title in ["Reset View", "Fit", "Wireframe", "Objects"] {
        assert!(button(&view, title).is_some(), "no {title} button");
    }
    let wire = button(&view, "Wireframe").unwrap();
    click(&wire);
    assert!(unsafe { scn.debugOptions() }.contains(SCNDebugOptions::RenderAsWireframe));
    click(&wire);
    assert!(!unsafe { scn.debugOptions() }.contains(SCNDebugOptions::RenderAsWireframe));
    click(&button(&view, "Fit").unwrap());
    click(&button(&view, "Reset View").unwrap());
    // A single-object file has no object list.
    let p = d.write("one.3mf", &cube_3mf("millimeter", false));
    let view = prepare(&request(
        &p,
        Kind::Mesh(MeshFormat::ThreeMf),
        Purpose::Viewer,
    ))
    .into_view(mtm);
    assert!(button(&view, "Objects").is_none());
}

fn stl_facts_and_viewer(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("a.stl", &binary_stl(1000));
    let prepared = prepare(&request(&p, Kind::Mesh(MeshFormat::Stl), Purpose::Viewer));
    let facts = prepared.facts();
    assert_eq!(fact(&facts, "Triangles"), Some("1,000"));
    assert_eq!(fact(&facts, "Units"), Some("mm (assumed)"));
    let view = prepared.into_view(mtm);
    assert!(find::<SCNView>(&view).is_some());
}

fn usdz_viewer_and_pane(mtm: MainThreadMarker) {
    let d = Dir::new();
    let path = d.0.path().join("model.usdz");
    let scene = scene_for(
        &Mesh {
            objects: vec![triangle(0.0)],
            unit_mm: 1.0,
        },
        mtm,
    );
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    assert!(unsafe {
        scene.writeToURL_options_delegate_progressHandler(&url, None, None, std::ptr::null_mut())
    });
    let view = prepare(&request(&path, Kind::Usdz, Purpose::Viewer)).into_view(mtm);
    let scn = find::<SCNView>(&view).expect("SCNView");
    let loaded = unsafe { scn.scene() }.unwrap();
    let root = unsafe { loaded.rootNode() };
    assert!(!geometry_nodes(&root).is_empty());
    assert!(unsafe { scn.pointOfView() }.is_some());
    // The pane hands USDZ to Quick Look.
    let req = request(&path, Kind::Usdz, Purpose::Pane);
    let pane = prepare_guarded(pick(&req.kind, req.purpose), &req, &live()).unwrap();
    assert_eq!(pane.renderer(), Some("quicklook"));
}

/// Let SceneKit finish its deferred clean-up (it releases GPU buffers and the vertex data on a
/// later turn of the main run loop), as the app's run loop would.
fn spin(secs: f64) {
    objc2_foundation::NSRunLoop::currentRunLoop().runUntilDate(
        &objc2_foundation::NSDate::dateWithTimeIntervalSinceNow(secs),
    );
}

fn pane_request(p: &Path) -> Request {
    request(p, Kind::Mesh(MeshFormat::Stl), Purpose::Pane)
}

/// A pane render as the app does it: prepare, view, drop the view.
fn pane_render(p: &Path, mtm: MainThreadMarker) -> (Facts, std::time::Duration) {
    let prepared = prepare(&pane_request(p));
    let facts = prepared.facts();
    let t = Instant::now();
    let view = objc2::rc::autoreleasepool(|_| prepared.into_view(mtm));
    let took = t.elapsed();
    objc2::rc::autoreleasepool(|_| drop(view));
    (facts, took)
}

/// 1M-triangle binary STL in the pane: facts come from streaming the file, so no Mesh (≥ 48 MB
/// of positions and indices, which would stay in the footprint) is ever built.
fn pane_streams_binary_stl_facts(_: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("big.stl", &binary_stl(1_000_000));
    spin(0.5);
    let base = footprint_mb();
    let t = Instant::now();
    let prepared = prepare(&pane_request(&p));
    let took = t.elapsed();
    let grew = footprint_mb() - base;
    let facts = prepared.facts();
    println!("  1M binary STL pane prepare {took:?}, footprint {grew:+.1} MB");
    assert_eq!(fact(&facts, "Triangles"), Some("1,000,000"));
    assert_eq!(fact(&facts, "Objects"), Some("1"));
    let size = fact(&facts, "Size (mm)").unwrap();
    assert!(size.starts_with("100.0 × 100.0 × "), "{size}");
    assert_eq!(prepared.renderer(), Some("quicklook"));
    assert!(grew < 30.0, "prepare grew the footprint by {grew:.0} MB");
}

/// The pane stays within +30 MB once settled, for a small and a 1M-triangle binary STL.
fn pane_memory_settles(mtm: MainThreadMarker) {
    let d = Dir::new();
    let tiny = d.write("tiny.stl", &binary_stl(10));
    let small = d.write("small.stl", &binary_stl(2_000));
    let big = d.write("big.stl", &binary_stl(1_000_000));
    // One-time framework set-up (Quick Look) is not the pane's per-file cost.
    pane_render(&tiny, mtm);
    spin(2.0);
    let base = footprint_mb();
    for (name, p) in [("2k", &small), ("1M", &big), ("1M again", &big)] {
        let (facts, took) = pane_render(p, mtm);
        assert!(fact(&facts, "Triangles").is_some());
        spin(1.5);
        let grew = footprint_mb() - base;
        println!("  pane {name}: into_view {took:?}, footprint {grew:+.1} MB after 1.5 s");
        assert!(grew <= 30.0, "pane {name} kept {grew:.0} MB");
    }
}

/// Viewer timing for a 1M-triangle STL (the viewer builds the full scene).
fn viewer_million_triangles_timing(mtm: MainThreadMarker) {
    let d = Dir::new();
    let p = d.write("big.stl", &binary_stl(1_000_000));
    let t = Instant::now();
    let prepared = prepare(&request(&p, Kind::Mesh(MeshFormat::Stl), Purpose::Viewer));
    let prep = t.elapsed();
    assert_eq!(fact(&prepared.facts(), "Triangles"), Some("1,000,000"));
    let t = Instant::now();
    let view = objc2::rc::autoreleasepool(|_| prepared.into_view(mtm));
    let build = t.elapsed();
    assert!(find::<SCNView>(&view).is_some());
    println!("  1M viewer: prepare {prep:?}, into_view {build:?}");
    // Debug builds; the release numbers are in the task report.
    assert!(build.as_millis() < 3000, "viewer into_view {build:?}");
}

fn main() {
    let mtm = MainThreadMarker::new().expect("harness = false: main runs on the main thread");
    // Never activates, never shows a Dock icon, never orders a window front.
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    type Check = fn(MainThreadMarker);
    let tests: &[(&str, Check)] = &[
        ("scene_has_node_per_object", scene_has_node_per_object),
        ("normals_count_matches", normals_count_matches),
        ("facts_size_mm", facts_size_mm),
        ("pane_uses_3mf_thumbnail", pane_uses_3mf_thumbnail),
        (
            "pane_3mf_thumbnail_without_facts_over_limits",
            pane_3mf_thumbnail_without_facts_over_limits,
        ),
        ("empty_mesh_is_handled", empty_mesh_is_handled),
        ("viewer_has_controls", viewer_has_controls),
        ("stl_facts_and_viewer", stl_facts_and_viewer),
        ("usdz_viewer_and_pane", usdz_viewer_and_pane),
        (
            "pane_streams_binary_stl_facts",
            pane_streams_binary_stl_facts,
        ),
        ("pane_memory_settles", pane_memory_settles),
        (
            "viewer_million_triangles_timing",
            viewer_million_triangles_timing,
        ),
    ];
    let filters: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let mut failed = Vec::new();
    let mut ran = 0;
    for (name, f) in tests {
        if !filters.is_empty() && !filters.iter().any(|fl| name.contains(fl.as_str())) {
            continue;
        }
        ran += 1;
        let ok = std::panic::catch_unwind(|| objc2::rc::autoreleasepool(|_| f(mtm))).is_ok();
        println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
        if !ok {
            failed.push(*name);
        }
    }
    println!(
        "\ntest result: {}. {} passed; {} failed",
        if failed.is_empty() { "ok" } else { "FAILED" },
        ran - failed.len(),
        failed.len()
    );
    if !failed.is_empty() {
        std::process::exit(1);
    }
}
