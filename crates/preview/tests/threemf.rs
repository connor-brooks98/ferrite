use preview::mesh::load_mesh;
use preview::threemf::{load_3mf, thumbnail_3mf};
use preview::{Cancel, Error, Limits, MeshFormat};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

fn cancel() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

fn package(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    for (name, data) in parts {
        w.start_file(*name, opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn write(dir: &Path, data: &[u8]) -> PathBuf {
    let p = dir.join("t.3mf");
    std::fs::write(&p, data).unwrap();
    p
}

const NS: &str = r#"xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06""#;

const TETRA: &str = r#"<mesh><vertices>
<vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/><vertex x="0" y="0" z="1"/>
</vertices><triangles>
<triangle v1="0" v2="2" v3="1"/><triangle v1="0" v2="1" v3="3"/><triangle v1="1" v2="2" v3="3"/><triangle v1="2" v3="3" v2="0"/>
</triangles></mesh>"#;

const CUBE: &str = r#"<mesh><vertices>
<vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="1" y="1" z="0"/><vertex x="0" y="1" z="0"/>
<vertex x="0" y="0" z="1"/><vertex x="1" y="0" z="1"/><vertex x="1" y="1" z="1"/><vertex x="0" y="1" z="1"/>
</vertices><triangles>
<triangle v1="0" v2="2" v3="1"/><triangle v1="0" v2="3" v3="2"/><triangle v1="4" v2="5" v3="6"/><triangle v1="4" v2="6" v3="7"/>
<triangle v1="0" v2="1" v3="5"/><triangle v1="0" v2="5" v3="4"/><triangle v1="1" v2="2" v3="6"/><triangle v1="1" v2="6" v3="5"/>
<triangle v1="2" v2="3" v3="7"/><triangle v1="2" v2="7" v3="6"/><triangle v1="3" v2="0" v3="4"/><triangle v1="3" v2="4" v3="7"/>
</triangles></mesh>"#;

fn model(attrs: &str, resources: &str, build: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><model {attrs} {NS}><resources>{resources}</resources><build>{build}</build></model>"#
    )
}

const RELS: &str = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#;

fn simple(m: &str) -> Vec<u8> {
    package(&[
        ("_rels/.rels", RELS.as_bytes()),
        ("3D/3dmodel.model", m.as_bytes()),
    ])
}

fn load(data: &[u8]) -> Result<preview::mesh::Mesh, Error> {
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), data);
    load_3mf(&p, &Limits::VIEWER, &cancel())
}

#[test]
fn single_mesh_package() {
    let m = model(
        "unit=\"millimeter\"",
        &format!(r#"<object id="1" type="model">{TETRA}</object>"#),
        r#"<item objectid="1"/>"#,
    );
    let mesh = load(&simple(&m)).unwrap();
    assert_eq!(mesh.objects.len(), 1);
    assert_eq!(mesh.triangle_count(), 4);
    assert_eq!(mesh.unit_mm, 1.0);
}

#[test]
fn load_mesh_dispatches_to_3mf() {
    let m = model(
        "",
        &format!(r#"<object id="1">{TETRA}</object>"#),
        r#"<item objectid="1"/>"#,
    );
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), &simple(&m));
    let mesh = load_mesh(&p, MeshFormat::ThreeMf, &Limits::VIEWER, &cancel()).unwrap();
    assert_eq!(mesh.triangle_count(), 4);
}

#[test]
fn production_extension_merge() {
    let root = model(
        "",
        r#"<object id="2"><components><component p:path="/3D/Objects/object_1.model" objectid="1" transform="1 0 0 0 1 0 0 0 1 10 0 0"/></components></object>"#,
        r#"<item objectid="2" transform="1 0 0 0 1 0 0 0 1 0 5 0"/>"#,
    );
    let part = model("", &format!(r#"<object id="1">{CUBE}</object>"#), "");
    let data = package(&[
        ("_rels/.rels", RELS.as_bytes()),
        ("3D/3dmodel.model", root.as_bytes()),
        ("3D/Objects/object_1.model", part.as_bytes()),
    ]);
    let mesh = load(&data).unwrap();
    assert_eq!(mesh.objects.len(), 1);
    assert_eq!(mesh.triangle_count(), 12);
    assert_eq!(mesh.bounds(), ([10.0, 5.0, 0.0], [11.0, 6.0, 1.0]));
}

#[test]
fn two_build_items_two_objects() {
    let m = model(
        "",
        &format!(r#"<object id="1">{TETRA}</object>"#),
        r#"<item objectid="1"/><item objectid="1" transform="1 0 0 0 1 0 0 0 1 5 0 0"/>"#,
    );
    let mesh = load(&simple(&m)).unwrap();
    assert_eq!(mesh.objects.len(), 2);
    assert_eq!(mesh.triangle_count(), 8);
    assert_eq!(mesh.bounds(), ([0.0, 0.0, 0.0], [6.0, 1.0, 1.0]));
}

#[test]
fn display_color() {
    let m = model(
        "",
        &format!(
            r##"<basematerials id="5"><base name="r" displaycolor="#FF0000FF"/></basematerials><object id="1" pid="5" pindex="0">{TETRA}</object>"##
        ),
        r#"<item objectid="1"/>"#,
    );
    let mesh = load(&simple(&m)).unwrap();
    assert_eq!(mesh.objects[0].color, Some([1.0, 0.0, 0.0, 1.0]));
}

#[test]
fn unit_inch() {
    let m = model(
        r#"unit="inch""#,
        &format!(r#"<object id="1">{TETRA}</object>"#),
        r#"<item objectid="1"/>"#,
    );
    assert_eq!(load(&simple(&m)).unwrap().unit_mm, 25.4);
}

#[test]
fn thumbnail_from_rels() {
    let rels = r#"<Relationships xmlns="x"><Relationship Target="/3D/3dmodel.model" Id="a" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/><Relationship Target="/Thumbs/t.png" Id="b" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail"/></Relationships>"#;
    let data = package(&[
        ("_rels/.rels", rels.as_bytes()),
        ("Thumbs/t.png", b"PNGDATA"),
        ("Metadata/plate_1.png", b"other"),
    ]);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), &data);
    assert_eq!(thumbnail_3mf(&p), Some(b"PNGDATA".to_vec()));
}

#[test]
fn thumbnail_fallback_plate() {
    let data = package(&[
        ("_rels/.rels", RELS.as_bytes()),
        ("Metadata/plate_1.png", b"PLATE"),
    ]);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), &data);
    assert_eq!(thumbnail_3mf(&p), Some(b"PLATE".to_vec()));
    let data = package(&[
        ("Metadata/thumbnail.png", b"T"),
        ("Metadata/plate_1.png", b"PLATE"),
    ]);
    let p = write(d.path(), &data);
    assert_eq!(thumbnail_3mf(&p), Some(b"T".to_vec()));
    let p = write(d.path(), &package(&[("a.txt", b"x")]));
    assert_eq!(thumbnail_3mf(&p), None);
}

#[test]
fn missing_part_is_malformed() {
    let root = model(
        "",
        r#"<object id="2"><components><component p:path="/3D/Objects/nope.model" objectid="1"/></components></object>"#,
        r#"<item objectid="2"/>"#,
    );
    assert!(matches!(load(&simple(&root)), Err(Error::Malformed(_))));
}

#[test]
fn component_cycle_is_malformed() {
    let root = model(
        "",
        r#"<object id="1"><components><component objectid="1"/></components></object>"#,
        r#"<item objectid="1"/>"#,
    );
    assert!(matches!(load(&simple(&root)), Err(Error::Malformed(_))));
    let root = model(
        "",
        r#"<object id="1"><components><component objectid="2"/></components></object><object id="2"><components><component objectid="1"/></components></object>"#,
        r#"<item objectid="1"/>"#,
    );
    assert!(matches!(load(&simple(&root)), Err(Error::Malformed(_))));
}

#[test]
fn bad_triangle_index_is_malformed() {
    let m = model(
        "",
        r#"<object id="1"><mesh><vertices><vertex x="0" y="0" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object>"#,
        r#"<item objectid="1"/>"#,
    );
    assert!(matches!(load(&simple(&m)), Err(Error::Malformed(_))));
}

#[test]
fn instances_count_against_triangle_limit() {
    let items = r#"<item objectid="1"/>"#.repeat(10);
    let m = model("", &format!(r#"<object id="1">{CUBE}</object>"#), &items);
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), &simple(&m));
    let limits = Limits {
        triangles: 100,
        ..Limits::VIEWER
    };
    assert!(matches!(
        load_3mf(&p, &limits, &cancel()),
        Err(Error::TooLarge)
    ));
    let limits = Limits {
        triangles: 120,
        ..Limits::VIEWER
    };
    assert_eq!(
        load_3mf(&p, &limits, &cancel()).unwrap().triangle_count(),
        120
    );
}

#[test]
fn cancelled_is_cancelled() {
    let m = model(
        "",
        &format!(r#"<object id="1">{TETRA}</object>"#),
        r#"<item objectid="1"/>"#,
    );
    let d = tempfile::tempdir().unwrap();
    let p = write(d.path(), &simple(&m));
    let c = cancel();
    c.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(
        load_3mf(&p, &Limits::VIEWER, &c),
        Err(Error::Cancelled)
    ));
}

#[test]
fn truncated_package_is_error_not_panic() {
    let root = model(
        "",
        r#"<object id="2"><components><component p:path="/3D/o.model" objectid="1"/></components></object>"#,
        r#"<item objectid="2"/>"#,
    );
    let part = model("", &format!(r#"<object id="1">{CUBE}</object>"#), "");
    let data = package(&[
        ("_rels/.rels", RELS.as_bytes()),
        ("3D/3dmodel.model", root.as_bytes()),
        ("3D/o.model", part.as_bytes()),
        ("Metadata/plate_1.png", b"PNG"),
    ]);
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("t.3mf");
    let mut n = 0;
    while n < data.len() {
        std::fs::write(&p, &data[..n]).unwrap();
        assert!(load_3mf(&p, &Limits::VIEWER, &cancel()).is_err(), "cut {n}");
        let _ = thumbnail_3mf(&p);
        n += 7;
    }
}

#[test]
fn garbage_xml_is_malformed() {
    let data = simple("<model><resources><object id=\"1\"><mesh><vertices><vertex x=\"a\"");
    assert!(matches!(load(&data), Err(Error::Malformed(_))));
    let data = simple("not xml at all");
    assert!(load(&data).is_err());
}

/// Read-only real-file check: FERRITE_3MF_SAMPLES=dir-of-copies cargo test -- --ignored --nocapture
#[test]
#[ignore]
fn real_samples() {
    let Ok(dir) = std::env::var("FERRITE_3MF_SAMPLES") else {
        return;
    };
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "3mf") {
            let r = load_3mf(&p, &Limits::VIEWER, &cancel());
            let th = thumbnail_3mf(&p).map(|t| t.len());
            match r {
                Ok(m) => println!(
                    "{}: objects={} triangles={} bounds={:?} unit_mm={} thumbnail={:?}",
                    p.display(),
                    m.objects.len(),
                    m.triangle_count(),
                    m.bounds(),
                    m.unit_mm,
                    th
                ),
                Err(err) => println!("{}: ERROR {err} thumbnail={th:?}", p.display()),
            }
        }
    }
}

#[test]
fn object_name_attribute_is_unescaped() {
    let m = model(
        "",
        &format!(r#"<object id="1" name="Bracket &amp; Nut">{TETRA}</object>"#),
        r#"<item objectid="1"/>"#,
    );
    let mesh = load(&simple(&m)).unwrap();
    assert_eq!(mesh.objects[0].name, "Bracket & Nut");
}
