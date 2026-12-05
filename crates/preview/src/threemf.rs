//! 3MF loader (core spec plus the production extension used by Bambu/Prusa) and thumbnails.

use crate::mesh::{Mesh, MeshObject};
use crate::{Cancel, Error, Limits};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::cell::Cell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Uncompressed cap for each model / rels part.
const MODEL_PART_CAP: u64 = 256 << 20;
const THUMBNAIL_CAP: u64 = 20 << 20;
const RELS_CAP: u64 = 1 << 20;
const MAX_DEPTH: usize = 16;
/// Objects, components, build items and base materials parsed at most, across all parts.
const MAX_ELEMENTS: usize = 200_000;
/// Distinct model parts parsed (and kept for instancing) at most.
const MAX_PARTS: usize = 1024;
const DEFAULT_ROOT: &str = "3D/3dmodel.model";

static LOAD_CALLS: AtomicUsize = AtomicUsize::new(0);

/// Test-only: how many times `load_3mf` has been entered in this process.
#[doc(hidden)]
pub fn load_3mf_calls() -> usize {
    LOAD_CALLS.load(Ordering::Relaxed)
}

type Zip = zip::ZipArchive<BufReader<File>>;
type Xf = [f32; 16];

// ---- bounded reading ----

#[derive(Clone, Copy, PartialEq)]
enum Stop {
    No,
    TooLarge,
    Cancelled,
}

/// Reader that stops after `remaining` bytes (recording why) and aborts on cancel.
struct Guard<'a, R> {
    inner: R,
    remaining: u64,
    cancel: Option<&'a Cancel>,
    stop: &'a Cell<Stop>,
}

impl<R: Read> Read for Guard<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            self.stop.set(Stop::Cancelled);
            return Err(std::io::Error::other("cancelled"));
        }
        let n = self.inner.read(buf)?;
        if n as u64 > self.remaining {
            self.stop.set(Stop::TooLarge);
            return Err(std::io::Error::other("part too large"));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

fn stop_error(stop: &Cell<Stop>) -> Option<Error> {
    match stop.get() {
        Stop::No => None,
        Stop::TooLarge => Some(Error::TooLarge),
        Stop::Cancelled => Some(Error::Cancelled),
    }
}

fn malformed(e: impl std::fmt::Display) -> Error {
    Error::Malformed(e.to_string())
}

fn norm(path: &str) -> &str {
    path.trim_start_matches('/')
}

/// Read a whole part, never more than `cap` bytes.
fn read_part(
    zip: &mut Zip,
    name: &str,
    cap: u64,
    cancel: Option<&Cancel>,
) -> Result<Vec<u8>, Error> {
    let f = zip
        .by_name(name)
        .map_err(|_| Error::Malformed(format!("missing part {name}")))?;
    if f.size() > cap {
        return Err(Error::TooLarge);
    }
    let stop = Cell::new(Stop::No);
    let mut g = Guard {
        inner: f,
        remaining: cap,
        cancel,
        stop: &stop,
    };
    let mut out = Vec::new();
    match g.read_to_end(&mut out) {
        Ok(_) => Ok(out),
        Err(e) => Err(stop_error(&stop).unwrap_or(Error::Io(e))),
    }
}

// ---- XML helpers ----

/// An attribute's value with XML references (`&amp;`, `&#38;`) resolved; the raw text when it
/// holds an unknown entity.
fn attr(e: &BytesStart, local: &str) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        (a.key.local_name().as_ref() == local).then(|| {
            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(|v| v.into_owned())
                .unwrap_or_else(|_| a.value.to_string())
        })
    })
}

fn num<T: std::str::FromStr>(e: &BytesStart, key: &str) -> Result<Option<T>, Error> {
    match attr(e, key) {
        None => Ok(None),
        Some(s) => s
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| Error::Malformed(format!("bad {key} value"))),
    }
}

fn coord(e: &BytesStart, key: &str) -> Result<f32, Error> {
    match num::<f32>(e, key)? {
        Some(v) if v.is_finite() => Ok(v),
        _ => Err(Error::Malformed(format!("bad vertex {key}"))),
    }
}

fn identity() -> Xf {
    crate::mesh::IDENTITY
}

/// 3MF transform: 12 numbers m00 m01 m02 m10 m11 m12 m20 m21 m22 tx ty tz (row vectors).
fn parse_transform(s: Option<String>) -> Result<Xf, Error> {
    let Some(s) = s else { return Ok(identity()) };
    let v: Vec<f32> = s
        .split_whitespace()
        .map(|t| t.parse::<f32>())
        .collect::<Result<_, _>>()
        .map_err(|_| Error::Malformed("bad transform".into()))?;
    if v.len() != 12 || v.iter().any(|x| !x.is_finite()) {
        return Err(Error::Malformed("bad transform".into()));
    }
    Ok([
        v[0], v[1], v[2], 0.0, v[3], v[4], v[5], 0.0, v[6], v[7], v[8], 0.0, v[9], v[10], v[11],
        1.0,
    ])
}

/// Column-major a * b (b applied first).
fn mul(a: &Xf, b: &Xf) -> Xf {
    let mut o = [0.0f32; 16];
    for c in 0..4 {
        for r in 0..4 {
            o[c * 4 + r] = (0..4).map(|k| a[k * 4 + r] * b[c * 4 + k]).sum();
        }
    }
    o
}

fn apply(m: &Xf, p: [f32; 3]) -> [f32; 3] {
    let f = |a: usize| m[a] * p[0] + m[4 + a] * p[1] + m[8 + a] * p[2] + m[12 + a];
    [f(0), f(1), f(2)]
}

fn parse_color(s: &str) -> Option<[f32; 4]> {
    let h = s.trim().strip_prefix('#')?;
    if !h.is_ascii() || (h.len() != 6 && h.len() != 8) {
        return None;
    }
    let b = |i: usize| {
        u8::from_str_radix(&h[i..i + 2], 16)
            .ok()
            .map(|v| v as f32 / 255.0)
    };
    Some([b(0)?, b(2)?, b(4)?, if h.len() == 8 { b(6)? } else { 1.0 }])
}

fn unit_scale(u: &str) -> f32 {
    match u {
        "micron" => 0.001,
        "centimeter" => 10.0,
        "inch" => 25.4,
        "foot" => 304.8,
        "meter" => 1000.0,
        _ => 1.0,
    }
}

// ---- model parsing ----

struct Component {
    path: Option<String>,
    id: u32,
    transform: Xf,
}

enum Geometry {
    Mesh {
        positions: Vec<[f32; 3]>,
        indices: Vec<u32>,
    },
    Components(Vec<Component>),
    Empty,
}

struct Object {
    name: String,
    color: Option<[f32; 4]>,
    geometry: Geometry,
}

struct Model {
    unit_mm: f32,
    objects: HashMap<u32, Object>,
    build: Vec<Component>,
}

/// Running totals shared by parsing and flattening so the limit covers instances too.
struct Budget<'a> {
    limits: &'a Limits,
    cancel: &'a Cancel,
    triangles: usize,
    vertices: usize,
    /// Objects, components, build items and base materials (parse budget only).
    elements: usize,
    /// Uncompressed model-part bytes read (parse budget only).
    bytes: u64,
}

impl Budget<'_> {
    fn element(&mut self) -> Result<(), Error> {
        self.elements += 1;
        if self.elements > MAX_ELEMENTS {
            return Err(Error::TooLarge);
        }
        Ok(())
    }

    fn add(&mut self, tris: usize, verts: usize) -> Result<(), Error> {
        self.triangles = self.triangles.saturating_add(tris);
        self.vertices = self.vertices.saturating_add(verts);
        if self.triangles > self.limits.triangles
            || self.vertices > self.limits.triangles.saturating_mul(3)
        {
            return Err(Error::TooLarge);
        }
        Ok(())
    }

    fn check_cancel(&self) -> Result<(), Error> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

fn parse_model(zip: &mut Zip, name: &str, parse_budget: &mut Budget) -> Result<Model, Error> {
    let cancel = parse_budget.cancel;
    let f = zip
        .by_name(name)
        .map_err(|_| Error::Malformed(format!("missing part {name}")))?;
    // Each part is capped, and all parts together share `Limits::model_bytes`.
    let cap = MODEL_PART_CAP.min(
        parse_budget
            .limits
            .model_bytes
            .saturating_sub(parse_budget.bytes),
    );
    if f.size() > cap {
        return Err(Error::TooLarge);
    }
    let stop = Cell::new(Stop::No);
    let guard = Guard {
        inner: f,
        remaining: cap,
        cancel: Some(cancel),
        stop: &stop,
    };
    let mut reader = Reader::from_reader(BufReader::new(guard));
    let r = parse_events(&mut reader, parse_budget);
    let left = reader.into_inner().into_inner().remaining;
    parse_budget.bytes += cap - left;
    match r {
        Ok(m) => Ok(m),
        Err(e) => Err(stop_error(&stop).unwrap_or(e)),
    }
}

fn parse_events<R: std::io::BufRead>(
    reader: &mut Reader<R>,
    budget: &mut Budget,
) -> Result<Model, Error> {
    let mut model = Model {
        unit_mm: 1.0,
        objects: HashMap::new(),
        build: Vec::new(),
    };
    let mut buf = Vec::new();
    let mut events = 0usize;
    let mut base_group: Option<u32> = None;
    let mut groups: HashMap<u32, Vec<Option<[f32; 4]>>> = HashMap::new();
    let mut cur: Option<(u32, Object, Option<u32>, usize)> = None; // id, obj, pid, pindex
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut comps: Vec<Component> = Vec::new();
    let mut in_mesh = false;
    let mut in_components = false;

    loop {
        events += 1;
        if events.is_multiple_of(4096) {
            budget.check_cancel()?;
        }
        buf.clear();
        let ev = reader.read_event_into(&mut buf).map_err(malformed)?;
        let (e, is_start) = match &ev {
            Event::Start(e) => (e, true),
            Event::Empty(e) => (e, false),
            Event::End(e) => {
                match e.local_name().as_ref() {
                    "mesh" => in_mesh = false,
                    "components" => in_components = false,
                    "basematerials" => base_group = None,
                    "object" => {
                        if let Some((id, mut obj, pid, pindex)) = cur.take() {
                            obj.color = pid
                                .and_then(|p| groups.get(&p))
                                .and_then(|g| g.get(pindex).copied().flatten());
                            if !positions.is_empty() || !indices.is_empty() {
                                let n = positions.len() as u32;
                                if indices.iter().any(|&i| i >= n) {
                                    return Err(Error::Malformed(
                                        "triangle index out of range".into(),
                                    ));
                                }
                                obj.geometry = Geometry::Mesh {
                                    positions: std::mem::take(&mut positions),
                                    indices: std::mem::take(&mut indices),
                                };
                            } else if !comps.is_empty() {
                                obj.geometry = Geometry::Components(std::mem::take(&mut comps));
                            }
                            model.objects.insert(id, obj);
                        }
                    }
                    _ => {}
                }
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        match e.local_name().as_ref() {
            "model" => {
                if let Some(u) = attr(e, "unit") {
                    model.unit_mm = unit_scale(u.trim());
                }
            }
            "basematerials" => {
                budget.element()?;
                if let Some(id) = num::<u32>(e, "id")? {
                    groups.insert(id, Vec::new());
                    if is_start {
                        base_group = Some(id);
                    }
                }
            }
            "base" => {
                budget.element()?;
                if let Some(g) = base_group.and_then(|g| groups.get_mut(&g)) {
                    if g.len() >= 65_536 {
                        return Err(Error::TooLarge);
                    }
                    g.push(attr(e, "displaycolor").and_then(|c| parse_color(&c)));
                }
            }
            "object" => {
                budget.element()?;
                let id = num::<u32>(e, "id")?
                    .ok_or_else(|| Error::Malformed("object without id".into()))?;
                let name = attr(e, "name").unwrap_or_else(|| format!("Object {id}"));
                let pid = num::<u32>(e, "pid")?;
                let pindex = num::<usize>(e, "pindex")?.unwrap_or(0);
                let obj = Object {
                    name,
                    color: None,
                    geometry: Geometry::Empty,
                };
                if is_start {
                    cur = Some((id, obj, pid, pindex));
                } else {
                    model.objects.insert(id, obj);
                }
            }
            "mesh" if is_start => in_mesh = true,
            "components" if is_start => in_components = true,
            "vertex" if in_mesh => {
                budget.add(0, 1)?;
                positions.push([coord(e, "x")?, coord(e, "y")?, coord(e, "z")?]);
            }
            "triangle" if in_mesh => {
                budget.add(1, 0)?;
                for k in ["v1", "v2", "v3"] {
                    indices.push(
                        num::<u32>(e, k)?
                            .ok_or_else(|| Error::Malformed("triangle without vertex".into()))?,
                    );
                }
            }
            "component" if in_components => {
                budget.element()?;
                comps.push(component(e)?)
            }
            "item" => {
                budget.element()?;
                model.build.push(component(e)?)
            }
            _ => {}
        }
    }
    Ok(model)
}

fn component(e: &BytesStart) -> Result<Component, Error> {
    Ok(Component {
        path: attr(e, "path").map(|p| norm(&p).to_string()),
        id: num::<u32>(e, "objectid")?
            .ok_or_else(|| Error::Malformed("missing objectid".into()))?,
        transform: parse_transform(attr(e, "transform"))?,
    })
}

// ---- flattening ----

struct Flat {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    color: Option<[f32; 4]>,
}

struct Ctx<'a> {
    zip: Zip,
    models: HashMap<String, Model>,
    parse: Budget<'a>,
    emit: Budget<'a>,
    visits: usize,
}

impl Ctx<'_> {
    fn ensure(&mut self, part: &str) -> Result<(), Error> {
        if !self.models.contains_key(part) {
            if self.models.len() >= MAX_PARTS {
                return Err(Error::TooLarge);
            }
            let m = parse_model(&mut self.zip, part, &mut self.parse)?;
            self.models.insert(part.to_string(), m);
        }
        Ok(())
    }

    fn emit(
        &mut self,
        part: &str,
        id: u32,
        xf: &Xf,
        depth: usize,
        stack: &mut Vec<(String, u32)>,
        out: &mut Flat,
    ) -> Result<(), Error> {
        if depth > MAX_DEPTH {
            return Err(Error::Malformed("component nesting too deep".into()));
        }
        if stack.iter().any(|(p, i)| p == part && *i == id) {
            return Err(Error::Malformed("component cycle".into()));
        }
        self.visits += 1;
        if self.visits > self.emit.limits.triangles.max(1) {
            return Err(Error::TooLarge);
        }
        if self.visits.is_multiple_of(256) {
            self.emit.check_cancel()?;
        }
        self.ensure(part)?;
        // Borrow-split: take what we need out of the model before recursing.
        let model = &self.models[part];
        let obj = model
            .objects
            .get(&id)
            .ok_or_else(|| Error::Malformed(format!("missing object {id}")))?;
        if out.color.is_none() {
            out.color = obj.color;
        }
        match &obj.geometry {
            Geometry::Empty => Ok(()),
            Geometry::Mesh { positions, indices } => {
                self.emit.add(indices.len() / 3, positions.len())?;
                let base = out.positions.len() as u32;
                out.positions
                    .extend(positions.iter().map(|p| apply(xf, *p)));
                out.indices.extend(indices.iter().map(|i| i + base));
                Ok(())
            }
            Geometry::Components(cs) => {
                let todo: Vec<(String, u32, Xf)> = cs
                    .iter()
                    .map(|c| {
                        (
                            c.path.clone().unwrap_or_else(|| part.to_string()),
                            c.id,
                            mul(xf, &c.transform),
                        )
                    })
                    .collect();
                stack.push((part.to_string(), id));
                for (p, i, t) in todo {
                    self.emit(&p, i, &t, depth + 1, stack, out)?;
                }
                stack.pop();
                Ok(())
            }
        }
    }
}

fn root_model_name(zip: &mut Zip) -> String {
    rels(zip)
        .into_iter()
        .find(|(t, _)| t.ends_with("/3dmodel"))
        .map(|(_, target)| norm(&target).to_string())
        .unwrap_or_else(|| DEFAULT_ROOT.to_string())
}

/// (Type, Target) of every relationship in `_rels/.rels`; empty when absent or unreadable.
fn rels(zip: &mut Zip) -> Vec<(String, String)> {
    let Ok(data) = read_part(zip, "_rels/.rels", RELS_CAP, None) else {
        return Vec::new();
    };
    let mut reader = Reader::from_reader(&data[..]);
    let mut out = Vec::new();
    let mut buf = Vec::new();
    while let Ok(ev) = reader.read_event_into(&mut buf) {
        match &ev {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "Relationship" => {
                if let (Some(t), Some(g)) = (attr(e, "Type"), attr(e, "Target")) {
                    out.push((t, g));
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

pub fn load_3mf(path: &Path, limits: &Limits, cancel: &Cancel) -> Result<Mesh, Error> {
    LOAD_CALLS.fetch_add(1, Ordering::Relaxed);
    let mut zip = open(path)?;
    if zip.len() > limits.archive_entries {
        return Err(Error::TooLarge);
    }
    let root = root_model_name(&mut zip);
    let mut ctx = Ctx {
        zip,
        models: HashMap::new(),
        parse: Budget {
            limits,
            cancel,
            triangles: 0,
            vertices: 0,
            elements: 0,
            bytes: 0,
        },
        emit: Budget {
            limits,
            cancel,
            triangles: 0,
            vertices: 0,
            elements: 0,
            bytes: 0,
        },
        visits: 0,
    };
    ctx.ensure(&root)?;
    let (unit_mm, build): (f32, Vec<(String, u32, Xf)>) = {
        let m = &ctx.models[&root];
        (
            m.unit_mm,
            m.build
                .iter()
                .map(|c| {
                    (
                        c.path.clone().unwrap_or_else(|| root.clone()),
                        c.id,
                        c.transform,
                    )
                })
                .collect(),
        )
    };
    if build.is_empty() {
        return Err(Error::Malformed("no build items".into()));
    }
    let mut objects = Vec::new();
    for (part, id, transform) in build {
        ctx.emit.check_cancel()?;
        let mut flat = Flat {
            positions: Vec::new(),
            indices: Vec::new(),
            color: None,
        };
        ctx.emit(&part, id, &identity(), 0, &mut Vec::new(), &mut flat)?;
        if flat.indices.is_empty() {
            continue;
        }
        let name = ctx.models[&part]
            .objects
            .get(&id)
            .map(|o| o.name.clone())
            .unwrap_or_default();
        objects.push(MeshObject {
            name,
            positions: flat.positions,
            indices: flat.indices,
            color: flat.color,
            transform,
        });
    }
    Ok(Mesh { objects, unit_mm })
}

fn open(path: &Path) -> Result<Zip, Error> {
    let f = File::open(path)?;
    zip::ZipArchive::new(BufReader::new(f)).map_err(|e| match e {
        zip::result::ZipError::Io(e) => Error::Io(e),
        e => malformed(e),
    })
}

/// PNG bytes of the package thumbnail, if any.
pub fn thumbnail_3mf(path: &Path) -> Option<Vec<u8>> {
    let mut zip = open(path).ok()?;
    let mut candidates: Vec<String> = rels(&mut zip)
        .into_iter()
        .filter(|(t, _)| t.ends_with("/thumbnail"))
        .map(|(_, g)| norm(&g).to_string())
        .collect();
    candidates.push("Metadata/thumbnail.png".into());
    candidates.push("Metadata/plate_1.png".into());
    candidates.iter().find_map(|n| {
        read_part(&mut zip, n, THUMBNAIL_CAP, None)
            .ok()
            .filter(|d| !d.is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_stops_oversized_stream() {
        let stop = Cell::new(Stop::No);
        let data = vec![0u8; 10_000];
        let mut g = Guard {
            inner: &data[..],
            remaining: 100,
            cancel: None,
            stop: &stop,
        };
        let mut out = Vec::new();
        assert!(g.read_to_end(&mut out).is_err());
        assert!(stop.get() == Stop::TooLarge);
        assert!(out.len() <= 100 + 8192);
    }

    #[test]
    fn transform_composition_order() {
        // child translate x=10, parent translate y=5
        let child = parse_transform(Some("1 0 0 0 1 0 0 0 1 10 0 0".into())).unwrap();
        let parent = parse_transform(Some("1 0 0 0 1 0 0 0 1 0 5 0".into())).unwrap();
        assert_eq!(apply(&mul(&parent, &child), [0.0; 3]), [10.0, 5.0, 0.0]);
        // scale-then-translate: row-vector p*S*T
        let s = parse_transform(Some("2 0 0 0 2 0 0 0 2 0 0 0".into())).unwrap();
        let t = parse_transform(Some("1 0 0 0 1 0 0 0 1 1 0 0".into())).unwrap();
        assert_eq!(apply(&mul(&t, &s), [1.0, 0.0, 0.0]), [3.0, 0.0, 0.0]);
    }
}
