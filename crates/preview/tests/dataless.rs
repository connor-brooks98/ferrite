//! Cloud-only files a document refers to are not read in the pane. One test per process:
//! it sets the background-test environment that marks a path dataless.

use preview::mesh::load_mesh;
use preview::{Error, Limits, MeshFormat};
use std::sync::{Arc, atomic::AtomicBool};

#[test]
fn gltf_dataless_sibling_buffer_is_not_read_in_pane() {
    let d = tempfile::tempdir().unwrap();
    let mut buf = Vec::new();
    for c in [0f32, 0., 0., 1., 0., 0., 1., 1., 0.] {
        buf.extend_from_slice(&c.to_le_bytes());
    }
    let bin = d.path().join("t.bin");
    std::fs::write(&bin, &buf).unwrap();
    let json = r#"{"asset":{"version":"2.0"},"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],
"meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
"buffers":[{"byteLength":36,"uri":"t.bin"}],"bufferViews":[{"buffer":0,"byteLength":36}],
"accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}]}"#;
    let p = d.path().join("t.gltf");
    std::fs::write(&p, json).unwrap();
    // SAFETY: the only test in this binary; nothing else reads the environment concurrently.
    unsafe {
        std::env::set_var("FERRITE_BACKGROUND", "1");
        std::env::set_var("FERRITE_TEST_DATALESS", &bin);
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let r = load_mesh(&p, MeshFormat::Gltf, &Limits::PANE, &cancel);
    assert!(matches!(r, Err(Error::Unsupported)), "{r:?}");
    let m = load_mesh(&p, MeshFormat::Gltf, &Limits::VIEWER, &cancel).unwrap();
    assert_eq!(m.triangle_count(), 1);
}
