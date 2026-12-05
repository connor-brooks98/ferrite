//! Crafted files that must be refused (or truncated) without a large allocation, a hang or a
//! deep recursion: each one used to take down or stall the process that parses it.

use preview::mesh::load_mesh;
use preview::{Cancel, Error, Limits, MeshFormat};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration;

/// Counts live and peak heap bytes per thread.
struct Tracking;

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let _ = LIVE.try_with(|c| {
            let n = c.get() + l.size();
            c.set(n);
            let _ = PEAK.try_with(|p| p.set(p.get().max(n)));
        });
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, l: Layout) {
        let _ = LIVE.try_with(|c| c.set(c.get().saturating_sub(l.size())));
        unsafe { System.dealloc(ptr, l) }
    }
}

#[global_allocator]
static ALLOC: Tracking = Tracking;

/// Runs `f` on a fresh thread with a 512 KB stack (a GCD worker's size) and a 20 s timeout;
/// returns its result and the peak bytes it allocated.
fn run<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> (T, usize) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .stack_size(512 << 10)
        .spawn(move || {
            let base = LIVE.with(Cell::get);
            PEAK.with(|p| p.set(base));
            let out = f();
            let _ = tx.send((out, PEAK.with(Cell::get) - base));
        })
        .unwrap();
    rx.recv_timeout(Duration::from_secs(20))
        .expect("parser hung or crashed")
}

fn cancel() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

const MB: usize = 1 << 20;

// ---- glTF ----

fn b64(data: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for ch in data.chunks(3) {
        let n = (ch[0] as u32) << 16
            | (*ch.get(1).unwrap_or(&0) as u32) << 8
            | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= ch.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// 36 bytes of one triangle's positions followed by indices 0 1 2 (u16) and 2 bytes padding.
fn tri_buffer() -> Vec<u8> {
    let mut buf = Vec::new();
    for c in [0f32, 0., 0., 1., 0., 0., 1., 1., 0.] {
        buf.extend_from_slice(&c.to_le_bytes());
    }
    for i in [0u16, 1, 2, 0] {
        buf.extend_from_slice(&i.to_le_bytes());
    }
    buf
}

fn data_uri(buf: &[u8]) -> String {
    format!("data:application/octet-stream;base64,{}", b64(buf))
}

fn load_gltf_str(json: &str, limits: Limits) -> (Result<preview::mesh::Mesh, Error>, usize) {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "t.gltf", json.as_bytes());
    run(move || {
        let r = load_mesh(&p, MeshFormat::Gltf, &limits, &cancel());
        drop(d);
        r
    })
}

#[test]
fn gltf_sparse_positions_without_view_count_checked() {
    // Indices say one triangle; positions are a sparse accessor with no buffer view whose
    // count is far beyond the vertex limit: gltf would yield `count` zero vectors.
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
"meshes":[{{"primitives":[{{"attributes":{{"POSITION":1}},"indices":0}}]}}],
"buffers":[{{"byteLength":44,"uri":"{}"}}],
"bufferViews":[{{"buffer":0,"byteOffset":36,"byteLength":6}},{{"buffer":0,"byteOffset":36,"byteLength":2}},{{"buffer":0,"byteLength":12}}],
"accessors":[{{"bufferView":0,"componentType":5123,"count":3,"type":"SCALAR"}},
{{"componentType":5126,"count":100000,"type":"VEC3","min":[0,0,0],"max":[1,1,0],"sparse":{{"count":1,"indices":{{"bufferView":1,"componentType":5123}},"values":{{"bufferView":2}}}}}}]}}"#,
        data_uri(&tri_buffer())
    );
    let limits = Limits {
        triangles: 10,
        ..Limits::VIEWER
    };
    let (r, peak) = load_gltf_str(&json, limits);
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
    assert!(peak < MB, "peak {peak}");
}

#[test]
fn gltf_sparse_without_view_bounded_by_real_buffers() {
    // Within the vertex limit, but 1,000 synthetic vertices from a 44-byte buffer.
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
"meshes":[{{"primitives":[{{"attributes":{{"POSITION":1}},"indices":0}}]}}],
"buffers":[{{"byteLength":44,"uri":"{}"}}],
"bufferViews":[{{"buffer":0,"byteOffset":36,"byteLength":6}},{{"buffer":0,"byteOffset":36,"byteLength":2}},{{"buffer":0,"byteLength":12}}],
"accessors":[{{"bufferView":0,"componentType":5123,"count":3,"type":"SCALAR"}},
{{"componentType":5126,"count":1000,"type":"VEC3","min":[0,0,0],"max":[1,1,0],"sparse":{{"count":1,"indices":{{"bufferView":1,"componentType":5123}},"values":{{"bufferView":2}}}}}}]}}"#,
        data_uri(&tri_buffer())
    );
    let (r, _) = load_gltf_str(&json, Limits::VIEWER);
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
}

#[test]
fn gltf_accessor_larger_than_its_view_is_malformed() {
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
"buffers":[{{"byteLength":44,"uri":"{}"}}],
"bufferViews":[{{"buffer":0,"byteLength":36}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":999,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}}]}}"#,
        data_uri(&tri_buffer())
    );
    let (r, _) = load_gltf_str(&json, Limits::VIEWER);
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
}

#[test]
fn gltf_node_dag_has_a_visit_budget() {
    // 24 levels, each node listing the next one twice: 2^24 paths through the graph.
    let levels = 24;
    let mut nodes: Vec<String> = (0..levels)
        .map(|i| format!(r#"{{"children":[{},{}]}}"#, i + 1, i + 1))
        .collect();
    nodes.push(r#"{"mesh":0}"#.into());
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],"nodes":[{}],
"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"mode":0}}]}}],
"buffers":[{{"byteLength":44,"uri":"{}"}}],
"bufferViews":[{{"buffer":0,"byteLength":36}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}}]}}"#,
        nodes.join(","),
        data_uri(&tri_buffer())
    );
    let (r, _) = load_gltf_str(&json, Limits::VIEWER);
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
}

#[test]
fn gltf_skipped_primitives_count_against_the_visit_budget() {
    // 1,000 point primitives (skipped: not triangles) on a mesh reached through 2^10 paths.
    let levels = 10;
    let mut nodes: Vec<String> = (0..levels)
        .map(|i| format!(r#"{{"children":[{},{}]}}"#, i + 1, i + 1))
        .collect();
    nodes.push(r#"{"mesh":0}"#.into());
    let prims = vec![r#"{"attributes":{"POSITION":0},"mode":0}"#; 1000].join(",");
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],"nodes":[{}],
"meshes":[{{"primitives":[{prims}]}}],
"buffers":[{{"byteLength":44,"uri":"{}"}}],
"bufferViews":[{{"buffer":0,"byteLength":36}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}}]}}"#,
        nodes.join(","),
        data_uri(&tri_buffer())
    );
    let (r, _) = load_gltf_str(&json, Limits::VIEWER);
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
}

fn sibling_doc(uri: &str, len: usize) -> String {
    format!(
        r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
"buffers":[{{"byteLength":{len},"uri":"{uri}"}}],"bufferViews":[{{"buffer":0,"byteLength":36}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}}]}}"#
    )
}

#[test]
fn gltf_sibling_buffer_counts_against_byte_budget() {
    let d = tempfile::tempdir().unwrap();
    let mut big = tri_buffer();
    big.resize(4 * MB, 0);
    write(d.path(), "t.bin", &big);
    let p = write(
        d.path(),
        "t.gltf",
        sibling_doc("t.bin", big.len()).as_bytes(),
    );
    let limits = Limits {
        gltf_bytes: MB as u64,
        ..Limits::PANE
    };
    let (r, peak) = run(move || load_mesh(&p, MeshFormat::Gltf, &limits, &cancel()));
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
    assert!(peak < MB, "peak {peak}");
    // A buffer that fits loads.
    let p = write(
        d.path(),
        "s.gltf",
        sibling_doc("t.bin", big.len()).as_bytes(),
    );
    let (r, _) = run(move || load_mesh(&p, MeshFormat::Gltf, &Limits::VIEWER, &cancel()));
    assert_eq!(r.unwrap().triangle_count(), 1);
}

#[test]
fn gltf_file_itself_counts_against_byte_budget() {
    let mut json = sibling_doc(&data_uri(&tri_buffer()), 44);
    json.push_str(&" ".repeat(2 * MB));
    let limits = Limits {
        gltf_bytes: MB as u64,
        ..Limits::PANE
    };
    let (r, peak) = load_gltf_str(&json, limits);
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
    assert!(peak < MB, "peak {peak}");
}

#[test]
fn gltf_sibling_fifo_is_not_opened() {
    let d = tempfile::tempdir().unwrap();
    let fifo = d.path().join("t.bin");
    let ok = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(ok.success());
    let p = write(d.path(), "t.gltf", sibling_doc("t.bin", 44).as_bytes());
    let (r, _) = run(move || load_mesh(&p, MeshFormat::Gltf, &Limits::VIEWER, &cancel()));
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
}

// ---- 3MF ----

fn package(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    for (name, data) in parts {
        w.start_file(*name, opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

const NS: &str = r#"xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06""#;
const TRI_MESH: &str = r#"<mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh>"#;

fn model(resources: &str, build: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><model unit="millimeter" {NS}><resources>{resources}</resources><build>{build}</build></model>"#
    )
}

fn load_3mf_bytes(data: Vec<u8>, limits: Limits) -> (Result<preview::mesh::Mesh, Error>, usize) {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "t.3mf", &data);
    run(move || {
        let r = load_mesh(&p, MeshFormat::ThreeMf, &limits, &cancel());
        drop(d);
        r
    })
}

#[test]
fn threemf_object_count_has_a_budget() {
    let mut res = format!(r#"<object id="1">{TRI_MESH}</object>"#);
    for i in 2..300_002u32 {
        res.push_str(&format!(r#"<object id="{i}"/>"#));
    }
    let m = model(&res, r#"<item objectid="1"/>"#);
    let data = package(&[("3D/3dmodel.model", m.as_bytes())]);
    let (r, peak) = load_3mf_bytes(data, Limits::PANE);
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
    assert!(peak < 64 * MB, "peak {peak}");
}

#[test]
fn threemf_component_count_has_a_budget() {
    let comps = r#"<component objectid="1"/>"#.repeat(300_000);
    let res = format!(
        r#"<object id="1">{TRI_MESH}</object><object id="2"><components>{comps}</components></object>"#
    );
    let m = model(&res, r#"<item objectid="1"/>"#);
    let data = package(&[("3D/3dmodel.model", m.as_bytes())]);
    let (r, peak) = load_3mf_bytes(data, Limits::PANE);
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
    assert!(peak < 64 * MB, "peak {peak}");
}

#[test]
fn threemf_basematerials_groups_count_against_the_element_budget() {
    let mut res = format!(r#"<object id="1">{TRI_MESH}</object>"#);
    for i in 0..300_000u32 {
        res.push_str(&format!(r#"<basematerials id="{i}"/>"#));
    }
    let m = model(&res, r#"<item objectid="1"/>"#);
    let data = package(&[("3D/3dmodel.model", m.as_bytes())]);
    let (r, _) = load_3mf_bytes(data, Limits::PANE);
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
}

#[test]
fn threemf_total_part_bytes_have_a_budget() {
    // Two parts of 600 KB each against a 1 MB budget: each fits alone, not together.
    let pad = format!("<!--{}-->", " ".repeat(600_000));
    let other = format!(
        r#"<?xml version="1.0"?><model {NS}>{pad}<resources><object id="1">{TRI_MESH}</object></resources><build/></model>"#
    );
    let res = format!(
        r#"{pad}<object id="5"><components><component p:path="/3D/Objects/o.model" objectid="1"/></components></object>"#
    );
    let root = model(&res, r#"<item objectid="5"/>"#);
    let data = package(&[
        ("3D/3dmodel.model", root.as_bytes()),
        ("3D/Objects/o.model", other.as_bytes()),
    ]);
    let limits = Limits {
        model_bytes: MB as u64,
        ..Limits::PANE
    };
    let (r, _) = load_3mf_bytes(data.clone(), limits);
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
    let (r, _) = load_3mf_bytes(data, Limits::PANE);
    assert_eq!(r.unwrap().triangle_count(), 1);
}

// ---- PLY ----

#[test]
fn ply_element_without_properties_is_refused_before_allocating() {
    // ply-rs would build one (empty) element per declared count without reading a byte.
    let src = "ply\nformat binary_little_endian 1.0\nelement vertex 2000000\nelement face 0\nproperty list uchar int vertex_indices\nend_header\n";
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "t.ply", src.as_bytes());
    let (r, peak) = run(move || load_mesh(&p, MeshFormat::Ply, &Limits::PANE, &cancel()));
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
    assert!(peak < 4 * MB, "peak {peak}");
}

#[test]
fn ply_count_beyond_file_size_is_refused() {
    // 2,000,000 vertices of 3 floats need 24 MB; the file has 12 bytes of payload.
    let mut data = b"ply\nformat binary_little_endian 1.0\nelement vertex 2000000\nproperty float x\nproperty float y\nproperty float z\nend_header\n".to_vec();
    data.extend_from_slice(&[0u8; 12]);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "t.ply", &data);
    let (r, peak) = run(move || load_mesh(&p, MeshFormat::Ply, &Limits::PANE, &cancel()));
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
    assert!(peak < 4 * MB, "peak {peak}");
}

fn ply_run(data: Vec<u8>) -> (Result<preview::mesh::Mesh, Error>, usize) {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "t.ply", &data);
    run(move || {
        let r = load_mesh(&p, MeshFormat::Ply, &Limits::PANE, &cancel());
        drop(d);
        r
    })
}

const TRI_ASCII: &str = "0 0 0\n1 0 0\n0 1 0\n";

#[test]
fn ply_narrow_binary_vertices_do_not_allocate_per_element() {
    // 15M vertices of one uchar each (15 MB of real data): no x, y, z, refused before reading.
    let mut data = b"ply\nformat binary_little_endian 1.0\nelement vertex 15000000\nproperty uchar x\nend_header\n".to_vec();
    data.resize(data.len() + 15_000_000, 7);
    let (r, peak) = ply_run(data);
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
    assert!(peak < 4 * MB, "peak {peak}");
}

#[test]
fn ply_narrow_xyz_vertices_cost_only_their_positions() {
    // 1M vertices of three uchars (3 MB): what is kept is 12 bytes per vertex, nothing per element.
    let mut data = b"ply\nformat binary_little_endian 1.0\nelement vertex 1000000\nproperty uchar x\nproperty uchar y\nproperty uchar z\nend_header\n".to_vec();
    data.resize(data.len() + 3_000_000, 1);
    let (r, peak) = ply_run(data);
    assert_eq!(r.unwrap().objects[0].positions.len(), 1_000_000);
    assert!(peak < 32 * MB, "peak {peak}");
}

#[test]
fn ply_ascii_custom_element_is_streamed() {
    // 4M one-value lines of a custom element ("0\n"), then a real triangle.
    let mut s = String::from(
        "ply\nformat ascii 1.0\nelement junk 4000000\nproperty uchar v\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n",
    );
    s.push_str(&"0\n".repeat(4_000_000));
    s.push_str(TRI_ASCII);
    s.push_str("3 0 1 2\n");
    let (r, peak) = ply_run(s.into_bytes());
    assert_eq!(r.unwrap().triangle_count(), 1);
    assert!(peak < 4 * MB, "peak {peak}");
}

#[test]
fn ply_binary_custom_element_is_streamed() {
    let mut data = b"ply\nformat binary_little_endian 1.0\nelement junk 10000000\nproperty uchar v\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n".to_vec();
    data.resize(data.len() + 10_000_000, 0);
    for c in [0f32, 0., 0., 1., 0., 0., 0., 1., 0.] {
        data.extend_from_slice(&c.to_le_bytes());
    }
    data.push(3);
    for i in [0i32, 1, 2] {
        data.extend_from_slice(&i.to_le_bytes());
    }
    let (r, peak) = ply_run(data);
    assert_eq!(r.unwrap().triangle_count(), 1);
    assert!(peak < 4 * MB, "peak {peak}");
}

#[test]
fn ply_vertex_without_xyz_is_refused_before_reading() {
    let mut s = String::from(
        "ply\nformat ascii 1.0\nelement vertex 3000000\nproperty float x\nproperty float y\nend_header\n",
    );
    s.push_str(&"0 0\n".repeat(3_000_000));
    let (r, peak) = ply_run(s.into_bytes());
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
    assert!(peak < 4 * MB, "peak {peak}");
}

#[test]
fn ply_huge_face_list_is_refused() {
    // One face claiming 2^31 vertex indices.
    let mut data = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uint int vertex_indices\nend_header\n".to_vec();
    data.resize(data.len() + 36, 0);
    data.extend_from_slice(&(1u32 << 31).to_le_bytes());
    data.resize(data.len() + 4 * MB, 0);
    let (r, peak) = ply_run(data);
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
    assert!(peak < 4 * MB, "peak {peak}");
}

// ---- CSV ----

#[test]
fn csv_fields_per_record_are_capped_in_the_parser() {
    let mut s = ",".repeat(2_000_000);
    s.push('\n');
    s.push_str("1,2\n");
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "t.csv", s.as_bytes());
    let (t, peak) =
        run(move || preview::table::csv_preview(&p, b',', 200, 200, 8 << 20, &cancel()).unwrap());
    assert_eq!(t.header.len(), 200);
    assert_eq!(t.columns, 2_000_001);
    assert_eq!(t.rows, [["1", "2"]]);
    assert!(peak < 4 * MB, "peak {peak}");
}

// ---- Office paged views (Word pages, PowerPoint slides) ----

use preview::office::{deck, doc};

const WNS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main""#;

fn docx_parts(body: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
    let doc = format!(r#"<?xml version="1.0"?><w:document {WNS}><w:body>{body}</w:body></w:document>"#);
    let mut parts: Vec<(&str, &[u8])> = vec![("word/document.xml", doc.as_bytes())];
    parts.extend_from_slice(extra);
    package(&parts)
}

fn read_doc(data: Vec<u8>, opts: doc::Options) -> (Result<doc::Document, Error>, usize) {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "t.docx", &data);
    drop(data);
    run(move || {
        let r = doc::read(&p, &opts, &cancel());
        drop(d);
        r
    })
}

#[test]
fn docx_millions_of_runs_are_capped() {
    // 12,000 paragraphs of 150 runs alternating bold: 1.8 M runs (~55 MB of XML).
    let run_pair = r#"<w:r><w:rPr><w:b/></w:rPr><w:t>x</w:t></w:r><w:r><w:t>y</w:t></w:r>"#;
    let para = format!("<w:p>{}</w:p>", run_pair.repeat(75));
    let body = para.repeat(12_000);
    let xml_len = body.len();
    let (r, peak) = read_doc(docx_parts(&body, &[]), doc::Options::VIEWER);
    drop(body);
    let d = r.unwrap();
    assert!(d.truncated);
    let spans: usize = d
        .blocks
        .iter()
        .map(|b| match b {
            doc::Block::Para(p) => p.spans.len(),
            _ => 0,
        })
        .sum();
    assert!(spans <= 400_000, "{spans}");
    assert!(peak < xml_len + 64 * MB, "peak {peak} for {xml_len} bytes of XML");
}

#[test]
fn docx_one_paragraph_of_millions_of_runs_is_refused() {
    let body = format!("<w:p>{}</w:p>", "<w:r><w:t>x</w:t></w:r>".repeat(1_000_000));
    let xml_len = body.len();
    let (r, peak) = read_doc(docx_parts(&body, &[]), doc::Options::VIEWER);
    assert!(matches!(r, Err(Error::TooLarge)), "{:?}", r.map(|d| d.blocks.len()));
    assert!(peak < xml_len + 48 * MB, "peak {peak}");
}

#[test]
fn docx_numbering_and_style_loops_end() {
    // numStyleLink → style → numId → the same abstract numbering, for ever; basedOn A ↔ B.
    let styles = format!(
        r#"<?xml version="1.0"?><w:styles {WNS}>
<w:style w:type="paragraph" w:styleId="A"><w:basedOn w:val="B"/><w:rPr><w:b/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="B"><w:basedOn w:val="A"/></w:style>
<w:style w:type="numbering" w:styleId="L"><w:pPr><w:numPr><w:numId w:val="1"/></w:numPr></w:pPr></w:style></w:styles>"#
    );
    let numbering = format!(
        r#"<?xml version="1.0"?><w:numbering {WNS}><w:abstractNum w:abstractNumId="0"><w:numStyleLink w:val="L"/></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num></w:numbering>"#
    );
    let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="s" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="n" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/></Relationships>"#;
    let p = r#"<w:p><w:pPr><w:pStyle w:val="A"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>loop</w:t></w:r></w:p>"#;
    let data = docx_parts(
        &p.repeat(2_000),
        &[
            ("word/_rels/document.xml.rels", rels.as_bytes()),
            ("word/styles.xml", styles.as_bytes()),
            ("word/numbering.xml", numbering.as_bytes()),
        ],
    );
    let (r, peak) = read_doc(data, doc::Options::VIEWER);
    let d = r.unwrap();
    assert_eq!(d.blocks.len(), 2_000);
    assert!(matches!(&d.blocks[0], doc::Block::Para(p) if p.marker.is_none()));
    assert!(peak < 8 * MB, "peak {peak}");
}

#[test]
fn docx_deeply_nested_tables_are_flattened() {
    let depth = 5_000;
    let mut body = String::new();
    for _ in 0..depth {
        body.push_str("<w:tbl><w:tr><w:tc>");
    }
    body.push_str("<w:p><w:r><w:t>deep</w:t></w:r></w:p>");
    for _ in 0..depth {
        body.push_str("</w:tc></w:tr></w:tbl>");
    }
    let (r, peak) = read_doc(docx_parts(&body, &[]), doc::Options::VIEWER);
    let d = r.unwrap();
    fn depth_of(b: &[doc::Block]) -> usize {
        b.iter()
            .map(|b| match b {
                doc::Block::Table(t) => {
                    1 + t.rows.iter().flatten().map(|c| depth_of(&c.blocks)).max().unwrap_or(0)
                }
                _ => 0,
            })
            .max()
            .unwrap_or(0)
    }
    assert!(depth_of(&d.blocks) <= doc::MAX_TABLE_DEPTH);
    assert!(peak < 8 * MB, "peak {peak}");
}

#[test]
fn docx_giant_image_extent_and_page_are_clamped() {
    let body = r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="9223372036854775807" cy="-9223372036854775807"/><a:graphic><a:graphicData><a:blip r:embed="i"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>
<w:sectPr><w:pgSz w:w="99999999999999" w:h="NaN"/><w:pgMar w:top="-99999999999" w:left="1e300" w:right="0" w:bottom="0"/></w:sectPr>"#;
    let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="i" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/a.png"/></Relationships>"#;
    // A PNG header claiming 100,000 × 100,000 pixels: only its bytes are kept here (decoding,
    // bounded by pixel count, is the renderer's).
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&100_000u32.to_be_bytes());
    png.extend_from_slice(&100_000u32.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
    let data = docx_parts(
        body,
        &[("word/_rels/document.xml.rels", rels.as_bytes()), ("word/media/a.png", &png)],
    );
    let (r, peak) = read_doc(data, doc::Options::VIEWER);
    let d = r.unwrap();
    assert!(d.page.width <= 14_400.0 && d.page.height <= 14_400.0, "{:?}", d.page);
    assert!(d.page.left + d.page.right < d.page.width && d.page.top + d.page.bottom < d.page.height);
    let img = match &d.blocks[0] {
        doc::Block::Para(p) => p.spans[0].inline.clone(),
        b => panic!("{b:?}"),
    };
    match img {
        doc::Inline::Image { width, height, .. } => {
            assert!((0.0..=14_400.0).contains(&width) && (0.0..=14_400.0).contains(&height))
        }
        i => panic!("{i:?}"),
    }
    assert!(peak < 4 * MB, "peak {peak}");
}

const PNS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;

fn pptx_one_slide(size: &str, tree: &str) -> Vec<u8> {
    let pres = format!(
        r#"<?xml version="1.0"?><p:presentation {PNS}><p:sldIdLst><p:sldId id="256" r:id="s1"/></p:sldIdLst>{size}</p:presentation>"#
    );
    let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="s1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#;
    let slide = format!(
        r#"<?xml version="1.0"?><p:sld {PNS}><p:cSld><p:spTree>{tree}</p:spTree></p:cSld></p:sld>"#
    );
    package(&[
        ("ppt/presentation.xml", pres.as_bytes()),
        ("ppt/_rels/presentation.xml.rels", rels.as_bytes()),
        ("ppt/slides/slide1.xml", slide.as_bytes()),
    ])
}

fn read_slide(data: Vec<u8>) -> (Result<(f64, f64, deck::Slide), Error>, usize) {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "t.pptx", &data);
    run(move || {
        let r = deck::Deck::open(&p, &deck::Options::VIEWER, &cancel())
            .and_then(|mut k| Ok((k.width, k.height, k.slide(0)?)));
        drop(d);
        r
    })
}

const BOX: &str = r#"<p:sp><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="12700" cy="12700"/></a:xfrm><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></p:spPr></p:sp>"#;

#[test]
fn pptx_huge_slide_size_and_coordinates_are_clamped() {
    let tree = r#"<p:sp><p:spPr><a:xfrm rot="99999999999999"><a:off x="-99999999999999999999" y="1e308"/><a:ext cx="99999999999999999999" cy="99999999999999999999"/></a:xfrm><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></p:spPr></p:sp>"#;
    let (r, peak) = read_slide(pptx_one_slide(
        r#"<p:sldSz cx="99999999999999999999" cy="-5"/>"#,
        tree,
    ));
    let (w, h, s) = r.unwrap();
    assert!(w <= 14_400.0 && (36.0..=14_400.0).contains(&h), "{w} × {h}");
    let deck::ItemKind::Shape(sh) = &s.items[0].kind else { panic!() };
    for v in [sh.rect.x, sh.rect.y, sh.rect.w, sh.rect.h] {
        assert!(v.is_finite() && v.abs() <= 1.0e6, "{:?}", sh.rect);
    }
    assert!(sh.rotation.is_finite() && sh.rotation.abs() < 360.0);
    assert!(peak < 4 * MB, "peak {peak}");
}

#[test]
fn pptx_deeply_nested_groups_end() {
    let depth = 50_000;
    let g = r#"<p:grpSp><p:grpSpPr><a:xfrm><a:off x="10" y="10"/><a:ext cx="10" cy="10"/><a:chOff x="0" y="0"/><a:chExt cx="10" cy="10"/></a:xfrm></p:grpSpPr>"#;
    let tree = format!("{}{BOX}{}{BOX}", g.repeat(depth), "</p:grpSp>".repeat(depth));
    let (r, peak) = read_slide(pptx_one_slide("", &tree));
    let (_, _, s) = r.unwrap();
    // The box beyond the depth limit is dropped; the top-level one is drawn.
    assert_eq!(s.items.len(), 1);
    assert!(s.truncated);
    assert!(peak < 16 * MB, "peak {peak}");
}

#[test]
fn pptx_items_per_slide_are_capped() {
    let tree = BOX.repeat(20_000);
    let (r, peak) = read_slide(pptx_one_slide("", &tree));
    let (_, _, s) = r.unwrap();
    assert!(s.truncated && s.items.len() <= 5_000, "{}", s.items.len());
    assert!(peak < 64 * MB, "peak {peak}");
    // A slide part of more elements than a part may hold is refused (drawn blank).
    let (r, peak) = read_slide(pptx_one_slide("", &BOX.repeat(100_000)));
    assert!(matches!(r, Err(Error::TooLarge)), "{:?}", r.map(|s| s.2.items.len()));
    assert!(peak < 64 * MB, "peak {peak}");
}

#[test]
fn pptx_custom_geometry_commands_are_capped() {
    let pts = r#"<a:lnTo><a:pt x="1" y="1"/></a:lnTo><a:arcTo wR="5" hR="5" stAng="0" swAng="99999999999"/>"#.repeat(40_000);
    let tree = format!(
        r#"<p:sp><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="12700" cy="12700"/></a:xfrm><a:custGeom><a:pathLst><a:path w="10" h="10"><a:moveTo><a:pt x="0" y="0"/></a:moveTo>{pts}</a:path></a:pathLst></a:custGeom><a:solidFill><a:srgbClr val="00FF00"/></a:solidFill></p:spPr></p:sp>"#
    );
    let (r, peak) = read_slide(pptx_one_slide("", &tree));
    let (_, _, s) = r.unwrap();
    let deck::ItemKind::Shape(sh) = &s.items[0].kind else { panic!() };
    let deck::Geom::Path(cmds) = &sh.geom else { panic!("{:?}", sh.geom) };
    assert!(cmds.len() <= 20_000);
    assert!(peak < 64 * MB, "peak {peak}");
}

// ---- Office paged views: time bounds and cancellation ----
//
// Each crafted file must finish (or come back Cancelled) within `TIME_LIMIT`, and a cancel set
// part-way must be honoured within `CANCEL_LATENCY` — these used to spin for minutes in the
// pane's thread, ignoring cancel (super-linear loops between cancel checks).

const TIME_LIMIT: Duration = Duration::from_secs(2);
const CANCEL_LATENCY: Duration = Duration::from_millis(100);

/// Runs `f` like `run`, with a cancel flag that is set after `cancel_after` (if given); returns
/// its result, the peak bytes it allocated, and how long it took.
fn timed<T: Send + 'static>(
    cancel_after: Option<Duration>,
    f: impl FnOnce(&Cancel) -> T + Send + 'static,
) -> (T, usize, Duration) {
    let c = cancel();
    if let Some(after) = cancel_after {
        let c2 = c.clone();
        std::thread::spawn(move || {
            std::thread::sleep(after);
            c2.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }
    let ((out, took), peak) = run(move || {
        let t = std::time::Instant::now();
        let out = f(&c);
        (out, t.elapsed())
    });
    (out, peak, took)
}

fn file_of(data: Vec<u8>, name: &str) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), name, &data);
    (d, p)
}

const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const R_TYPE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/";

#[test]
fn docx_section_search_is_linear() {
    // The reviewer's C1 case: a megabyte of "sectPr" text (2 KB zipped).
    let body = format!("<w:p><w:r><w:t>{}</w:t></w:r></w:p>", "sectPr".repeat((1 << 20) / 6));
    let (_d, p) = file_of(docx_parts(&body, &[]), "s.docx");
    let (r, peak, took) = timed(None, move |c| doc::read(&p, &doc::Options::PANE, c).map(|d| d.blocks.len()));
    assert!(took < TIME_LIMIT, "{took:?}");
    assert_eq!(r.unwrap(), 1);
    assert!(peak < 16 * MB, "peak {peak}");
}

#[test]
fn docx_cancel_is_honoured_mid_parse() {
    // 24 MB of paragraphs (and "sectPr" text the section search must wade through).
    let p1 = "<w:p><w:r><w:t>x sectPr y</w:t></w:r></w:p>".repeat(600_000);
    let (_d, p) = file_of(docx_parts(&p1, &[]), "c.docx");
    let after = Duration::from_millis(60);
    let (r, _, took) = timed(Some(after), move |c| doc::read(&p, &doc::Options::VIEWER, c).map(|d| d.blocks.len()));
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?} after {took:?}");
    assert!(took < after + CANCEL_LATENCY, "{took:?}");
}

#[test]
fn docx_many_lists_number_in_linear_time() {
    // 20,000 abstract numberings, each used by one paragraph.
    let mut numbering = format!(r#"<?xml version="1.0"?><w:numbering {WNS}>"#);
    for i in 0..40_000 {
        numbering.push_str(&format!(r#"<w:abstractNum w:abstractNumId="{i}"><w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl></w:abstractNum>"#));
    }
    for i in 0..40_000 {
        numbering.push_str(&format!(r#"<w:num w:numId="{i}"><w:abstractNumId w:val="{i}"/></w:num>"#));
    }
    numbering.push_str("</w:numbering>");
    let body: String = (0..40_000)
        .map(|i| format!(r#"<w:p><w:pPr><w:numPr><w:numId w:val="{i}"/></w:numPr></w:pPr><w:r><w:t>i</w:t></w:r></w:p>"#))
        .collect();
    let rels = format!(r#"<Relationships xmlns="{RELS_NS}"><Relationship Id="n" Type="{R_TYPE}numbering" Target="numbering.xml"/></Relationships>"#);
    let data = docx_parts(
        &body,
        &[("word/_rels/document.xml.rels", rels.as_bytes()), ("word/numbering.xml", numbering.as_bytes())],
    );
    let (_d, p) = file_of(data, "n.docx");
    let (r, _, took) = timed(None, move |c| doc::read(&p, &doc::Options::VIEWER, c).map(|d| d.blocks.len()));
    assert_eq!(r.unwrap(), 40_000);
    assert!(took < TIME_LIMIT, "{took:?}");
}

/// The reviewer's C2 case: `n` placeholders on slide 1, and `n` non-matching ones on its layout
/// and master.
fn many_placeholders(n: usize, with_xfrm: bool) -> Vec<u8> {
    let pres = format!(r#"<p:presentation {PNS}><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#);
    let pres_rels = format!(r#"<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{R_TYPE}slide" Target="slides/slide1.xml"/></Relationships>"#);
    let xfrm = if with_xfrm { r#"<p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="12700" cy="12700"/></a:xfrm></p:spPr>"# } else { "" };
    let sp: String = (0..n).map(|i| format!(r#"<p:sp><p:nvSpPr><p:nvPr><p:ph idx="{i}"/></p:nvPr></p:nvSpPr>{xfrm}</p:sp>"#)).collect();
    let slide = format!(r#"<p:sld {PNS}><p:cSld><p:spTree>{sp}</p:spTree></p:cSld></p:sld>"#);
    let slide_rels = format!(r#"<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{R_TYPE}slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#);
    let lsp: String = (0..n).map(|i| format!(r#"<p:sp><p:nvSpPr><p:nvPr><p:ph idx="x{i}" type="t{i}"/></p:nvPr></p:nvSpPr></p:sp>"#)).collect();
    let layout = format!(r#"<p:sldLayout {PNS}><p:cSld><p:spTree>{lsp}</p:spTree></p:cSld></p:sldLayout>"#);
    let layout_rels = format!(r#"<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{R_TYPE}slideMaster" Target="../slideMasters/slideMaster1.xml"/></Relationships>"#);
    let master = format!(r#"<p:sldMaster {PNS}><p:cSld><p:spTree>{lsp}</p:spTree></p:cSld></p:sldMaster>"#);
    package(&[
        ("ppt/presentation.xml", pres.as_bytes()),
        ("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes()),
        ("ppt/slides/slide1.xml", slide.as_bytes()),
        ("ppt/slides/_rels/slide1.xml.rels", slide_rels.as_bytes()),
        ("ppt/slideLayouts/slideLayout1.xml", layout.as_bytes()),
        ("ppt/slideLayouts/_rels/slideLayout1.xml.rels", layout_rels.as_bytes()),
        ("ppt/slideMasters/slideMaster1.xml", master.as_bytes()),
    ])
}

#[test]
fn pptx_placeholder_inheritance_is_linear() {
    for with_xfrm in [false, true] {
        let (_d, p) = file_of(many_placeholders(10_000, with_xfrm), "ph.pptx");
        let (r, _, took) = timed(None, move |c| {
            let mut d = deck::Deck::open(&p, &deck::Options::PANE, c)?;
            d.slide(0).map(|s| s.items.len())
        });
        assert!(r.is_ok(), "{r:?}");
        assert!(took < TIME_LIMIT, "xfrm {with_xfrm}: {took:?}");
    }
}

#[test]
fn pptx_cancel_is_honoured_mid_slide() {
    let (_d, p) = file_of(many_placeholders(100_000, true), "phc.pptx");
    let after = Duration::from_millis(60);
    let (r, _, took) = timed(Some(after), move |c| {
        let mut d = deck::Deck::open(&p, &deck::Options::VIEWER, c)?;
        d.slide(0).map(|s| s.items.len())
    });
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?} after {took:?}");
    assert!(took < after + CANCEL_LATENCY, "{took:?}");
}

#[test]
fn pptx_many_slide_ids_and_relationships_are_linear() {
    // The reviewer's I1 case: 40,000 slide ids, 40,000 relationships matching none of them.
    let n = 40_000;
    let ids: String = (0..n).map(|i| format!(r#"<p:sldId id="{}" r:id="x{i}"/>"#, 256 + i)).collect();
    let pres = format!(r#"<p:presentation {PNS}><p:sldIdLst>{ids}</p:sldIdLst></p:presentation>"#);
    let rels: String = (0..n).map(|i| format!(r#"<Relationship Id="rId{i}" Type="{R_TYPE}slide" Target="slides/slide{i}.xml"/>"#)).collect();
    let rels = format!(r#"<Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#);
    let data = package(&[("ppt/presentation.xml", pres.as_bytes()), ("ppt/_rels/presentation.xml.rels", rels.as_bytes())]);
    let (_d, p) = file_of(data, "ids.pptx");
    let p2 = p.clone();
    let (r, _, took) = timed(None, move |c| deck::Deck::open(&p, &deck::Options::PANE, c).map(|d| d.slide_count()));
    assert_eq!(r.unwrap(), 0);
    assert!(took < TIME_LIMIT, "Deck::open {took:?}");
    // The Reading view walks the same relationships.
    let (r, _, took) = timed(None, move |c| preview::office::office_reading_markdown(&p2, 1 << 20, c).map(|s| s.len()));
    assert!(r.is_ok(), "{r:?}");
    assert!(took < TIME_LIMIT, "reading {took:?}");
}

#[test]
fn xlsx_many_sheets_and_relationships_are_linear() {
    let n = 40_000;
    let sheets: String = (0..n).map(|i| format!(r#"<sheet name="S{i}" sheetId="{i}" r:id="x{i}"/>"#)).collect();
    let wb = format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>{sheets}</sheets></workbook>"#);
    let rels: String = (0..n).map(|i| format!(r#"<Relationship Id="rId{i}" Type="{R_TYPE}worksheet" Target="worksheets/sheet{i}.xml"/>"#)).collect();
    let rels = format!(r#"<Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#);
    let data = package(&[("xl/workbook.xml", wb.as_bytes()), ("xl/_rels/workbook.xml.rels", rels.as_bytes())]);
    let (_d, p) = file_of(data, "s.xlsx");
    let (r, _, took) = timed(None, move |c| preview::office::office_reading_markdown(&p, 1 << 20, c).map(|s| s.len()));
    assert!(r.is_ok(), "{r:?}");
    assert!(took < TIME_LIMIT, "{took:?}");
}

#[test]
fn docx_huge_styles_and_list_definitions_are_resolved_once() {
    // A character style and a paragraph style of 100,000 properties each, and a list of 100,000
    // level definitions, each used by 20,000 paragraphs: resolving them per run or paragraph
    // would be 10⁹ steps.
    let big_r = "<w:b/>".repeat(100_000);
    let big_p = r#"<w:jc w:val="center"/>"#.repeat(100_000);
    let styles = format!(
        r#"<?xml version="1.0"?><w:styles {WNS}><w:style w:type="character" w:styleId="C"><w:rPr>{big_r}</w:rPr></w:style><w:style w:type="paragraph" w:styleId="P"><w:pPr>{big_p}</w:pPr></w:style></w:styles>"#
    );
    let lvls = r#"<w:lvl w:ilvl="9"/>"#.repeat(100_000);
    let numbering = format!(
        r#"<?xml version="1.0"?><w:numbering {WNS}><w:abstractNum w:abstractNumId="0">{lvls}<w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num></w:numbering>"#
    );
    let rels = format!(r#"<Relationships xmlns="{RELS_NS}"><Relationship Id="s" Type="{R_TYPE}styles" Target="styles.xml"/><Relationship Id="n" Type="{R_TYPE}numbering" Target="numbering.xml"/></Relationships>"#);
    let p = r#"<w:p><w:pPr><w:pStyle w:val="P"/><w:numPr><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:rPr><w:rStyle w:val="C"/></w:rPr><w:t>x</w:t></w:r></w:p>"#;
    let data = docx_parts(
        &p.repeat(20_000),
        &[
            ("word/_rels/document.xml.rels", rels.as_bytes()),
            ("word/styles.xml", styles.as_bytes()),
            ("word/numbering.xml", numbering.as_bytes()),
        ],
    );
    let (_d, path) = file_of(data, "st.docx");
    let p2 = path.clone();
    let (r, _, took) = timed(None, move |c| doc::read(&path, &doc::Options::VIEWER, c).map(|d| d.blocks.len()));
    assert_eq!(r.unwrap(), 20_000);
    assert!(took < TIME_LIMIT, "{took:?}");
    let after = Duration::from_millis(60);
    let (r, _, took) = timed(Some(after), move |c| doc::read(&p2, &doc::Options::VIEWER, c).map(|d| d.blocks.len()));
    assert!(took < TIME_LIMIT.max(after + CANCEL_LATENCY), "{took:?}");
    if took > after + CANCEL_LATENCY {
        panic!("cancel not honoured: {r:?} after {took:?}");
    }
}

// ---- Office paged views: strings from attributes are capped and shared ----
//
// A long attribute value (a font face, a list's level text) used by many styles, levels or
// runs used to be copied once per use: a few-KB file reached gigabytes in the pane.

/// A 1 MB attribute value (deflates to a few hundred bytes).
fn long_value() -> String {
    "F".repeat(1 << 20)
}

#[test]
fn docx_long_list_text_is_not_copied_per_level() {
    // One abstract numbering with a 1 MB level text, 250 lists using it, one paragraph each.
    let text = long_value();
    let mut numbering = format!(
        r#"<?xml version="1.0"?><w:numbering {WNS}><w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:lvlText w:val="{text}"/></w:lvl></w:abstractNum>"#
    );
    for i in 1..=250 {
        numbering.push_str(&format!(r#"<w:num w:numId="{i}"><w:abstractNumId w:val="0"/></w:num>"#));
    }
    numbering.push_str("</w:numbering>");
    let body: String = (1..=250)
        .map(|i| format!(r#"<w:p><w:pPr><w:numPr><w:numId w:val="{i}"/></w:numPr></w:pPr><w:r><w:t>i</w:t></w:r></w:p>"#))
        .collect();
    let rels = format!(r#"<Relationships xmlns="{RELS_NS}"><Relationship Id="n" Type="{R_TYPE}numbering" Target="numbering.xml"/></Relationships>"#);
    let data = docx_parts(&body, &[("word/_rels/document.xml.rels", rels.as_bytes()), ("word/numbering.xml", numbering.as_bytes())]);
    let (_d, p) = file_of(data, "lt.docx");
    let (r, peak, took) = timed(None, move |c| doc::read(&p, &doc::Options::PANE, c).map(|d| d.blocks.len()));
    assert_eq!(r.unwrap(), 250);
    assert!(took < TIME_LIMIT, "{took:?}");
    assert!(peak < 8 * MB, "peak {peak}");
}

#[test]
fn docx_long_font_is_not_copied_per_run_style() {
    // A 1 MB font face in docDefaults, and 250 runs of distinct sizes (250 run styles).
    let face = long_value();
    let styles = format!(
        r#"<?xml version="1.0"?><w:styles {WNS}><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="{face}"/></w:rPr></w:rPrDefault></w:docDefaults></w:styles>"#
    );
    let runs: String = (0..250).map(|i| format!(r#"<w:r><w:rPr><w:sz w:val="{}"/></w:rPr><w:t>x</w:t></w:r>"#, 10 + i)).collect();
    let body = format!("<w:p>{runs}</w:p>");
    let rels = format!(r#"<Relationships xmlns="{RELS_NS}"><Relationship Id="s" Type="{R_TYPE}styles" Target="styles.xml"/></Relationships>"#);
    let data = docx_parts(&body, &[("word/_rels/document.xml.rels", rels.as_bytes()), ("word/styles.xml", styles.as_bytes())]);
    let (_d, p) = file_of(data, "lf.docx");
    let (r, peak, took) = timed(None, move |c| doc::read(&p, &doc::Options::PANE, c).map(|d| d.styles.len()));
    assert!(r.unwrap() >= 250);
    assert!(took < TIME_LIMIT, "{took:?}");
    assert!(peak < 8 * MB, "peak {peak}");
}

#[test]
fn pptx_long_font_is_not_copied_per_run() {
    // A 1 MB typeface in a text box's list style, inherited by 250 one-character runs.
    let face = long_value();
    let runs: String = (0..250).map(|_| "<a:r><a:t>x</a:t></a:r>").collect();
    let tree = format!(
        r#"<p:sp><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="12700" cy="12700"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle><a:lvl1pPr><a:defRPr><a:latin typeface="{face}"/></a:defRPr></a:lvl1pPr></a:lstStyle><a:p>{runs}</a:p></p:txBody></p:sp>"#
    );
    let (_d, p) = file_of(pptx_one_slide("", &tree), "lf.pptx");
    let (r, peak, took) = timed(None, move |c| {
        let mut d = deck::Deck::open(&p, &deck::Options::PANE, c)?;
        d.slide(0).map(|s| s.items.len())
    });
    assert_eq!(r.unwrap(), 1);
    assert!(took < TIME_LIMIT, "{took:?}");
    assert!(peak < 8 * MB, "peak {peak}");
}

#[test]
fn relationships_past_the_cap_mark_the_result_truncated() {
    let rels: String = (0..70_000)
        .map(|i| format!(r#"<Relationship Id="r{i}" Type="{R_TYPE}image" Target="media/i{i}.png"/>"#))
        .collect();
    let rels = format!(r#"<Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#);
    let data = docx_parts("<w:p><w:r><w:t>x</w:t></w:r></w:p>", &[("word/_rels/document.xml.rels", rels.as_bytes())]);
    let (_d, p) = file_of(data, "r.docx");
    let (r, _, took) = timed(None, move |c| doc::read(&p, &doc::Options::VIEWER, c).map(|d| d.truncated));
    assert!(r.unwrap(), "70,000 relationships: some were dropped");
    assert!(took < TIME_LIMIT, "{took:?}");
    let pres = format!(r#"<p:presentation {PNS}><p:sldIdLst><p:sldId id="256" r:id="r69999"/></p:sldIdLst></p:presentation>"#);
    let data = package(&[("ppt/presentation.xml", pres.as_bytes()), ("ppt/_rels/presentation.xml.rels", rels.as_bytes())]);
    let (_d, p) = file_of(data, "r.pptx");
    let (r, _, took) = timed(None, move |c| deck::Deck::open(&p, &deck::Options::VIEWER, c).map(|d| d.truncated));
    assert!(r.unwrap());
    assert!(took < TIME_LIMIT, "{took:?}");
}

#[test]
fn pptx_long_bullet_font_is_capped() {
    // A 1 MB bullet font inherited by 2,000 bulleted paragraphs.
    let face = long_value();
    let paras: String = (0..2_000).map(|_| "<a:p><a:r><a:t>x</a:t></a:r></a:p>").collect();
    let tree = format!(
        r#"<p:sp><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="12700" cy="12700"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle><a:lvl1pPr><a:buFont typeface="{face}"/><a:buChar char="o"/></a:lvl1pPr></a:lstStyle>{paras}</p:txBody></p:sp>"#
    );
    let (_d, p) = file_of(pptx_one_slide("", &tree), "bf.pptx");
    let (r, peak, took) = timed(None, move |c| {
        let mut d = deck::Deck::open(&p, &deck::Options::PANE, c)?;
        d.slide(0).map(|s| s.items.len())
    });
    assert_eq!(r.unwrap(), 1);
    assert!(took < Duration::from_millis(500), "{took:?}");
    assert!(peak < 8 * MB, "peak {peak}");
}

#[test]
fn docx_header_text_is_capped_and_its_relationships_reported() {
    // A header of 200 KB of text, whose relationships run past the cap.
    let hdr = format!(
        r#"<?xml version="1.0"?><w:hdr {WNS}><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:hdr>"#,
        "h".repeat(200_000)
    );
    let hrels: String = (0..70_000).map(|i| format!(r#"<Relationship Id="r{i}" Type="{R_TYPE}image" Target="media/i{i}.png"/>"#)).collect();
    let hrels = format!(r#"<Relationships xmlns="{RELS_NS}">{hrels}</Relationships>"#);
    let rels = format!(r#"<Relationships xmlns="{RELS_NS}"><Relationship Id="h" Type="{R_TYPE}header" Target="header1.xml"/></Relationships>"#);
    let body = r#"<w:p><w:r><w:t>x</w:t></w:r></w:p><w:sectPr><w:headerReference w:type="default" r:id="h"/></w:sectPr>"#;
    let data = docx_parts(
        body,
        &[
            ("word/_rels/document.xml.rels", rels.as_bytes()),
            ("word/header1.xml", hdr.as_bytes()),
            ("word/_rels/header1.xml.rels", hrels.as_bytes()),
        ],
    );
    let (_d, p) = file_of(data, "h.docx");
    let (r, _, took) = timed(None, move |c| doc::read(&p, &doc::Options::VIEWER, c));
    let d = r.unwrap();
    let text: usize = d
        .header
        .iter()
        .flat_map(|p| &p.spans)
        .map(|s| match &s.inline {
            doc::Inline::Text(t) => t.len(),
            _ => 0,
        })
        .sum();
    assert!(text > 0 && text <= 64 << 10, "{text}");
    assert!(d.truncated);
    assert!(took < TIME_LIMIT, "{took:?}");
}
