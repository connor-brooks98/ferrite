use preview::mesh::load_mesh;
use preview::{Cancel, Error, Limits, MeshFormat};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

fn cancel() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

fn binary_stl(tris: &[[[f32; 3]; 3]], claimed: u32) -> Vec<u8> {
    let mut v = vec![0u8; 80];
    v.extend_from_slice(&claimed.to_le_bytes());
    for t in tris {
        v.extend_from_slice(&[0u8; 12]);
        for p in t {
            for c in p {
                v.extend_from_slice(&c.to_le_bytes());
            }
        }
        v.extend_from_slice(&[0u8; 2]);
    }
    v
}

const TRI: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]];

#[test]
fn stl_ascii_one_triangle() {
    let d = tempfile::tempdir().unwrap();
    let p = write(
        d.path(),
        "a.stl",
        b"solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 1 1 0\nendloop\nendfacet\nendsolid t\n",
    );
    let m = load_mesh(&p, MeshFormat::Stl, &Limits::VIEWER, &cancel()).unwrap();
    assert_eq!(m.objects.len(), 1);
    assert_eq!(m.objects[0].positions.len(), 3);
    assert_eq!(m.triangle_count(), 1);
    assert_eq!(m.bounds(), ([0.0, 0.0, 0.0], [1.0, 1.0, 0.0]));
    assert_eq!(m.unit_mm, 1.0);
}

#[test]
fn stl_binary_two_triangles() {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "b.stl", &binary_stl(&[TRI, TRI], 2));
    let m = load_mesh(&p, MeshFormat::Stl, &Limits::VIEWER, &cancel()).unwrap();
    assert_eq!(m.triangle_count(), 2);
}

#[test]
fn obj_two_objects() {
    let d = tempfile::tempdir().unwrap();
    let p = write(
        d.path(),
        "m.obj",
        b"o A\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\no B\nv 0 0 1\nv 1 0 1\nv 0 1 1\nf 4 5 6\n",
    );
    let m = load_mesh(&p, MeshFormat::Obj, &Limits::VIEWER, &cancel()).unwrap();
    let names: Vec<_> = m.objects.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(names, ["A", "B"]);
    assert_eq!(m.triangle_count(), 2);
}

#[test]
fn ply_ascii_quad() {
    let d = tempfile::tempdir().unwrap();
    let p = write(
        d.path(),
        "q.ply",
        b"ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n1 1 0\n0 1 0\n4 0 1 2 3\n",
    );
    let m = load_mesh(&p, MeshFormat::Ply, &Limits::VIEWER, &cancel()).unwrap();
    assert_eq!(m.triangle_count(), 2);
    assert_eq!(m.bounds(), ([0.0, 0.0, 0.0], [1.0, 1.0, 0.0]));
}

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

#[test]
fn gltf_minimal() {
    let mut buf = Vec::new();
    for p in TRI {
        for c in p {
            buf.extend_from_slice(&c.to_le_bytes());
        }
    }
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
"buffers":[{{"byteLength":36,"uri":"data:application/octet-stream;base64,{}"}}],
"bufferViews":[{{"buffer":0,"byteLength":36}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}}]}}"#,
        b64(&buf)
    );
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "t.gltf", json.as_bytes());
    let m = load_mesh(&p, MeshFormat::Gltf, &Limits::VIEWER, &cancel()).unwrap();
    assert_eq!(m.triangle_count(), 1);
    assert_eq!(m.unit_mm, 1000.0);
    assert_eq!(m.bounds(), ([0.0, 0.0, 0.0], [1000.0, 1000.0, 0.0]));
}

#[test]
fn triangle_limit() {
    let d = tempfile::tempdir().unwrap();
    // Header claims 6M triangles but only one is present: must fail before reading them.
    let p = write(d.path(), "big.stl", &binary_stl(&[TRI], 6_000_000));
    let limits = Limits {
        triangles: 5_000_000,
        ..Limits::VIEWER
    };
    let r = load_mesh(&p, MeshFormat::Stl, &limits, &cancel());
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
}

#[test]
fn truncated_stl_no_panic() {
    let d = tempfile::tempdir().unwrap();
    let full = binary_stl(&[TRI, TRI], 2);
    for n in 0..full.len() {
        let p = write(d.path(), "t.stl", &full[..n]);
        let _ = load_mesh(&p, MeshFormat::Stl, &Limits::VIEWER, &cancel());
    }
}

#[test]
fn garbage_inputs_no_panic() {
    let d = tempfile::tempdir().unwrap();
    let junk: &[&[u8]] = &[
        b"",
        b"\xff\xfe\x00garbage",
        b"v 1 2\nf 1 2 3\nf 9 9 9\n",
        b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nend_header\n1\n",
        b"{\"asset\":",
    ];
    for (i, j) in junk.iter().enumerate() {
        let p = write(d.path(), &format!("j{i}"), j);
        for f in [
            MeshFormat::Stl,
            MeshFormat::Obj,
            MeshFormat::Ply,
            MeshFormat::Gltf,
        ] {
            let _ = load_mesh(&p, f, &Limits::VIEWER, &cancel());
        }
    }
}

#[test]
fn three_mf_garbage_is_malformed() {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "a.3mf", b"x");
    let r = load_mesh(&p, MeshFormat::ThreeMf, &Limits::VIEWER, &cancel());
    assert!(matches!(r, Err(Error::Malformed(_))));
}

#[test]
fn cancelled_returns_error() {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "b.stl", &binary_stl(&[TRI; 5000], 5000));
    let c = cancel();
    c.store(true, std::sync::atomic::Ordering::Relaxed);
    let r = load_mesh(&p, MeshFormat::Stl, &Limits::VIEWER, &c);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
}

#[test]
fn gltf_sibling_bin_and_traversal_rejected() {
    let mut buf = Vec::new();
    for p in TRI {
        for c in p {
            buf.extend_from_slice(&c.to_le_bytes());
        }
    }
    let doc = |uri: &str| {
        format!(
            r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0,"translation":[1,0,0]}}],
"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
"buffers":[{{"byteLength":36,"uri":"{uri}"}}],"bufferViews":[{{"buffer":0,"byteLength":36}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}}]}}"#
        )
    };
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "t.bin", &buf);
    let p = write(d.path(), "t.gltf", doc("t.bin").as_bytes());
    let m = load_mesh(&p, MeshFormat::Gltf, &Limits::VIEWER, &cancel()).unwrap();
    assert_eq!(m.bounds().0, [1000.0, 0.0, 0.0]);
    let p = write(d.path(), "evil.gltf", doc("../t.bin").as_bytes());
    let r = load_mesh(&p, MeshFormat::Gltf, &Limits::VIEWER, &cancel());
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
}

fn small_limits() -> Limits {
    Limits {
        triangles: 10,
        ..Limits::VIEWER
    }
}

#[test]
fn obj_over_limit_too_large() {
    let d = tempfile::tempdir().unwrap();
    let mut s = String::from("v 0 0 0\nv 1 0 0\nv 0 1 0\n");
    for _ in 0..11 {
        s.push_str("f 1 2 3\n");
    }
    let p = write(d.path(), "big.obj", s.as_bytes());
    let r = load_mesh(&p, MeshFormat::Obj, &small_limits(), &cancel());
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
    // A single quad-heavy face count is measured in triangles, not faces.
    let p = write(
        d.path(),
        "poly.obj",
        b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3 1 2 3 1 2 3 1 2 3 1 2 3\n",
    );
    let r = load_mesh(&p, MeshFormat::Obj, &small_limits(), &cancel());
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
}

#[test]
fn obj_cancelled_mid_read() {
    let d = tempfile::tempdir().unwrap();
    let mut s = String::from("v 0 0 0\nv 1 0 0\nv 0 1 0\n");
    for _ in 0..1000 {
        s.push_str("f 1 2 3\n");
    }
    let p = write(d.path(), "c.obj", s.as_bytes());
    let c = cancel();
    c.store(true, std::sync::atomic::Ordering::Relaxed);
    let r = load_mesh(&p, MeshFormat::Obj, &Limits::VIEWER, &c);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
}

#[test]
fn ply_over_limit_too_large() {
    let d = tempfile::tempdir().unwrap();
    let mut s = String::from(
        "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 11\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n",
    );
    for _ in 0..11 {
        s.push_str("3 0 1 2\n");
    }
    let p = write(d.path(), "big.ply", s.as_bytes());
    let r = load_mesh(&p, MeshFormat::Ply, &small_limits(), &cancel());
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
}

#[test]
fn ply_cancelled() {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "q.ply", b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\nproperty float z\nend_header\n0 0 0\n");
    let c = cancel();
    c.store(true, std::sync::atomic::Ordering::Relaxed);
    let r = load_mesh(&p, MeshFormat::Ply, &Limits::VIEWER, &c);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
}

#[test]
fn obj_prescan_counts_whitespace_variants() {
    let d = tempfile::tempdir().unwrap();
    let mut s = String::from("v 0 0 0\nv 1 0 0\nv 0 1 0\n");
    for i in 0..11 {
        s.push_str(if i % 2 == 0 {
            "  f 1 2 3\n"
        } else {
            "f\t1\t2\t3\r\n"
        });
    }
    let p = write(d.path(), "ws.obj", s.as_bytes());
    let r = load_mesh(&p, MeshFormat::Obj, &small_limits(), &cancel());
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
    let mut v = String::new();
    for _ in 0..31 {
        v.push_str("v\t0 0 0\n");
    }
    let p = write(d.path(), "v.obj", v.as_bytes());
    let r = load_mesh(&p, MeshFormat::Obj, &small_limits(), &cancel());
    assert!(matches!(r, Err(Error::TooLarge)), "{r:?}");
}

#[test]
fn obj_newline_free_file_is_rejected_without_buffering() {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), "long.obj", &vec![b'v'; 4 << 20]);
    let r = load_mesh(&p, MeshFormat::Obj, &Limits::VIEWER, &cancel());
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
}

#[test]
fn ply_binary_both_endians_and_mixed_types() {
    let d = tempfile::tempdir().unwrap();
    for (enc, be) in [("binary_little_endian", false), ("binary_big_endian", true)] {
        let mut data = format!("ply\nformat {enc} 1.0\nelement vertex 3\nproperty double x\nproperty short y\nproperty float z\nproperty uchar red\nelement face 1\nproperty list uchar uint vertex_indices\nend_header\n").into_bytes();
        for (x, y, z) in [(0.0f64, 0i16, 0.0f32), (2.5, 0, 0.0), (0.0, -3, 1.5)] {
            let (xb, yb, zb) = if be {
                (x.to_be_bytes().to_vec(), y.to_be_bytes().to_vec(), z.to_be_bytes().to_vec())
            } else {
                (x.to_le_bytes().to_vec(), y.to_le_bytes().to_vec(), z.to_le_bytes().to_vec())
            };
            data.extend(xb);
            data.extend(yb);
            data.extend(zb);
            data.push(255);
        }
        data.push(3);
        for i in [0u32, 1, 2] {
            data.extend(if be { i.to_be_bytes() } else { i.to_le_bytes() });
        }
        let p = write(d.path(), &format!("{enc}.ply"), &data);
        let m = load_mesh(&p, MeshFormat::Ply, &Limits::VIEWER, &cancel()).unwrap();
        assert_eq!(m.triangle_count(), 1, "{enc}");
        assert_eq!(m.bounds(), ([0.0, -3.0, 0.0], [2.5, 0.0, 1.5]), "{enc}");
    }
}
