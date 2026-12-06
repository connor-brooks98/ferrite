//! Parallel ranked search over the index (base columns + live overlay).
//!
//! The base is walked in depth-first order, in parallel chunks. Excluded subtrees (~/Library,
//! /System, node_modules, bundle contents, hidden folders…) are skipped by jumping straight to
//! `subtree_end`, so they cost nothing. Each chunk keeps its own top-k; the chunks are merged.

use crate::parse::{Chip, DateField, Query};
use fs_core::{EntryFlags, Kind};
use index::{Columns, EntryId, Index, OvEntry, lookup, path_of, stamp_to_unix};
use memchr::memmem::Finder;
use rayon::prelude::*;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub struct Results {
    /// Best matches first, at most `limit`.
    pub rows: Vec<OvEntry>,
    /// Every match (for "1,234 results").
    pub total: usize,
    pub elapsed: Duration,
}

const DEV_DIRS: [&str; 6] = [
    "node_modules",
    "target",
    ".git",
    "DerivedData",
    "__pycache__",
    ".venv",
];
const SYSTEM_DIRS: [&str; 4] = ["/System", "/Library", "/private", "/usr"];
const CHUNK: u32 = 1 << 16;

/// One field-by-field view used for both base and overlay entries.
struct View<'a> {
    folded: &'a [u8],
    flags: EntryFlags,
    kind: Kind,
    size: u64,
    mtime: u32,
    ctime: u32,
    added: u32,
}

/// Rank classes: exact name > prefix > word start > substring (higher wins).
fn rank(folded: &[u8], terms: &[Finder<'_>], first: &[u8]) -> Option<u32> {
    for f in terms {
        f.find(folded)?;
    }
    if first.is_empty() {
        return Some(1);
    }
    let stem_end = folded
        .iter()
        .rposition(|&b| b == b'.')
        .filter(|&i| i > 0)
        .unwrap_or(folded.len());
    Some(if folded == first {
        5
    } else if &folded[..stem_end] == first {
        4
    } else if folded.starts_with(first) {
        3
    } else if memchr::memmem::find_iter(folded, first)
        .any(|i| i > 0 && !folded[i - 1].is_ascii_alphanumeric())
    {
        2
    } else {
        1
    })
}

struct Plan<'q> {
    q: &'q Query,
    terms: Vec<Finder<'q>>,
    first: &'q [u8],
    /// Base ids whose whole subtree is excluded by default (system folders, ~/Library).
    excluded_roots: HashSet<EntryId>,
    /// Restrict to these base subtrees (scope and Within chips), all must hold.
    ranges: Vec<std::ops::Range<u32>>,
    /// The scope/Within folders themselves aren't results (Finder doesn't list the folder
    /// you're searching in).
    range_roots: HashSet<EntryId>,
    /// Recents mode: files only, ranked by newest modified/added date.
    recency: bool,
}

impl Plan<'_> {
    fn chips_ok(&self, v: &View, path: &dyn Fn() -> PathBuf) -> bool {
        // Cheap column tests first; Source/Tag read an extended attribute from disk, so they
        // only run for items that already match everything else.
        let is_xattr = |c: &&Chip| matches!(c, Chip::Source(_) | Chip::Tag(_));
        let cheap = self.q.chips.iter().filter(|c| !is_xattr(c));
        let costly = self.q.chips.iter().filter(is_xattr);
        for c in cheap.chain(costly) {
            let ok = match c {
                Chip::Kind(k) => v.kind == *k,
                Chip::Ext(e) => {
                    v.folded.len() > e.len()
                        && v.folded.ends_with(e.as_bytes())
                        && v.folded[v.folded.len() - e.len() - 1] == b'.'
                }
                Chip::SizeOver(n) => !v.flags.is_dir() && v.size > *n,
                Chip::SizeUnder(n) => !v.flags.is_dir() && v.size < *n,
                Chip::SizeBetween(a, b) => !v.flags.is_dir() && v.size >= *a && v.size <= *b,
                Chip::Date { field, range } => {
                    let s = match field {
                        DateField::Modified => v.mtime,
                        DateField::Created => v.ctime,
                        DateField::Added => v.added,
                    };
                    stamp_to_unix(s).is_some_and(|t| t >= range.0 && t < range.1)
                }
                Chip::Within(_) => true, // applied as a range / prefix
                Chip::Source(s) => !v.flags.is_dataless() && where_from_matches(&path(), s),
                Chip::Tag(t) => fs_core::read_tags(&path())
                    .iter()
                    .any(|x| x.name.eq_ignore_ascii_case(t)),
            };
            if !ok {
                return false;
            }
        }
        true
    }
}

fn where_from_matches(p: &Path, needle: &str) -> bool {
    let Ok(Some(bytes)) = xattr_get(p, "com.apple.metadata:kMDItemWhereFroms") else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes).to_lowercase();
    text.contains(&needle.to_lowercase())
}

fn xattr_get(p: &Path, name: &str) -> std::io::Result<Option<Vec<u8>>> {
    use std::os::unix::ffi::OsStrExt;
    let cp = std::ffi::CString::new(p.as_os_str().as_bytes())
        .map_err(|_| std::io::ErrorKind::InvalidInput)?;
    let cn = std::ffi::CString::new(name).unwrap();
    let mut buf = vec![0u8; 4096];
    // SAFETY: valid C strings and buffer.
    let n = unsafe {
        libc_getxattr(
            cp.as_ptr(),
            cn.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            0,
            1,
        )
    };
    if n < 0 {
        return Ok(None);
    }
    buf.truncate(n as usize);
    Ok(Some(buf))
}

unsafe extern "C" {
    #[link_name = "getxattr"]
    fn libc_getxattr(
        path: *const std::ffi::c_char,
        name: *const std::ffi::c_char,
        value: *mut std::ffi::c_void,
        size: usize,
        position: u32,
        options: i32,
    ) -> isize;
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Scored {
    score: u64,
    id: u32,
}

fn score(class: u32, mtime: u32) -> u64 {
    ((class as u64) << 32) | mtime as u64
}

/// Search the index. Empty queries return nothing.
pub fn search<C: Columns>(idx: &Index<C>, q: &Query, limit: usize, cancel: &AtomicBool) -> Results {
    run(idx, q, limit, cancel, false)
}

/// Recents: the newest files (by modified or added date), with the default search exclusions.
pub fn recents<C: Columns>(
    idx: &Index<C>,
    home: &Path,
    limit: usize,
    cancel: &AtomicBool,
) -> Results {
    let q = Query {
        home: home.to_path_buf(),
        scope: Some(home.to_path_buf()), // Recents covers your Home folder
        ..Default::default()
    };
    run(idx, &q, limit, cancel, true)
}

/// Is `dir` (or a folder above it, below the scope) a package such as an app or a Photos
/// library? Uses the base's package flags; memoized per folder.
fn inside_package<C: Columns>(
    base: &C,
    dir: &Path,
    scopes: &[PathBuf],
    memo: &mut HashMap<PathBuf, bool>,
) -> bool {
    if let Some(&v) = memo.get(dir) {
        return v;
    }
    let stop = scopes.iter().any(|s| s == dir) || dir == base.root();
    let v = !stop
        && (lookup(base, dir).is_some_and(|id| base.flags(id).is_package())
            || dir
                .parent()
                .is_some_and(|p| inside_package(base, p, scopes, memo)));
    memo.insert(dir.to_path_buf(), v);
    v
}

/// The folders a query actually searches: its scope, or for a "from <site>" query without one,
/// Downloads and Desktop (where downloaded files land; reading the download source of every
/// file on the disk would take minutes). Empty means everywhere.
pub fn effective_scopes(q: &Query) -> Vec<PathBuf> {
    if let Some(s) = &q.scope {
        return vec![s.clone()];
    }
    let has_source = q.chips.iter().any(|c| matches!(c, Chip::Source(_)));
    let has_within = q.chips.iter().any(|c| matches!(c, Chip::Within(_)));
    if has_source && !has_within {
        return vec![q.home.join("Downloads"), q.home.join("Desktop")];
    }
    Vec::new()
}

/// A query that is only a tag ("tag:red"): answer it from Spotlight, which indexes tags,
/// instead of reading the tag attribute of every file.
pub fn spotlight_tag(q: &Query) -> Option<String> {
    match q.chips.as_slice() {
        [Chip::Tag(t)] if q.terms.iter().all(|t| t.trim().is_empty()) => Some(t.clone()),
        _ => None,
    }
}

fn recency_score(mtime: u32, added: u32) -> u64 {
    mtime.max(added) as u64
}

fn run<C: Columns>(
    idx: &Index<C>,
    q: &Query,
    limit: usize,
    cancel: &AtomicBool,
    recency: bool,
) -> Results {
    if q.scope.is_none() {
        let scopes = effective_scopes(q);
        if scopes.len() > 1 {
            // Several default folders: search each and merge.
            let start = Instant::now();
            let mut rows = Vec::new();
            let mut total = 0;
            for sc in scopes {
                let sub = Query {
                    scope: Some(sc),
                    ..q.clone()
                };
                let r = run(idx, &sub, limit, cancel, recency);
                total += r.total;
                rows.extend(r.rows);
            }
            rows.sort_by_key(|e| std::cmp::Reverse(e.mtime.max(e.added)));
            rows.truncate(limit);
            return Results {
                rows,
                total,
                elapsed: start.elapsed(),
            };
        }
    }
    let start = Instant::now();
    let empty = Results {
        rows: Vec::new(),
        total: 0,
        elapsed: Duration::ZERO,
    };
    let terms: Vec<&str> = q
        .terms
        .iter()
        .map(String::as_str)
        .filter(|t| !t.trim().is_empty())
        .collect();
    if (!recency && terms.is_empty() && q.chips.is_empty())
        || cancel.load(Ordering::Relaxed)
        || limit == 0
    {
        return empty;
    }
    let base = &idx.base;
    let mut excluded_roots = HashSet::new();
    if !q.include_system {
        for p in SYSTEM_DIRS
            .iter()
            .map(PathBuf::from)
            .chain([q.home.join("Library")])
        {
            if let Some(id) = lookup(base, &p) {
                excluded_roots.insert(id);
            }
        }
    }
    let user_excluded = user_exclusions(q);
    for p in &user_excluded {
        if let Some(id) = lookup(base, p) {
            excluded_roots.insert(id);
        }
    }
    let mut ranges = Vec::new();
    let mut range_roots = HashSet::new();
    let mut prefixes = Vec::new();
    for p in q.scope.iter().chain(q.chips.iter().filter_map(|c| {
        if let Chip::Within(p) = c {
            Some(p)
        } else {
            None
        }
    })) {
        prefixes.push(p.clone());
        match lookup(base, p) {
            Some(id) => {
                range_roots.insert(id);
                ranges.push(base.subtree(id))
            }
            None => ranges.push(0..0), // not in the base: only overlay entries can match
        }
    }
    let plan = Plan {
        q,
        terms: terms.iter().map(|t| Finder::new(t.as_bytes())).collect(),
        first: terms.first().map(|t| t.as_bytes()).unwrap_or(b""),
        excluded_roots,
        ranges,
        range_roots,
        recency,
    };
    // The walk covers the intersection of all ranges (or everything).
    let (lo, hi) = plan.ranges.iter().fold((0u32, base.len()), |(l, h), r| {
        (l.max(r.start), h.min(r.end))
    });
    let chunks: Vec<u32> = (lo..hi).step_by(CHUNK as usize).collect();
    let partial: Vec<(BinaryHeap<std::cmp::Reverse<Scored>>, usize)> = chunks
        .into_par_iter()
        .map(|c| walk_chunk(idx, &plan, c, (c + CHUNK).min(hi), lo, limit, cancel))
        .collect();
    if cancel.load(Ordering::Relaxed) {
        return empty;
    }
    let mut total = 0;
    let mut all: Vec<Scored> = Vec::new();
    for (heap, n) in partial {
        total += n;
        all.extend(heap.into_iter().map(|r| r.0));
    }
    // Overlay entries (changed since the base was written).
    let mut ov: Vec<(Scored, OvEntry)> = Vec::new();
    let mut in_package: HashMap<PathBuf, bool> = HashMap::new();
    for (i, e) in idx.overlay_entries().enumerate() {
        let in_scope = prefixes
            .iter()
            .all(|p| e.path.starts_with(p) && &e.path != p);
        let left_out = user_excluded.iter().any(|p| e.path.starts_with(p));
        if !in_scope || left_out || overlay_excluded(e, q, base.root()) {
            continue;
        }
        let v = View {
            folded: e.folded.as_bytes(),
            flags: e.flags,
            kind: e.kind,
            size: e.size,
            mtime: e.mtime,
            ctime: e.ctime,
            added: e.added,
        };
        let Some(class) = rank(v.folded, &plan.terms, plan.first) else {
            continue;
        };
        // After the name test: the package check walks folders up from the entry, so only
        // names that match pay for it (most overlay entries don't match).
        if !q.include_system
            && let Some(dir) = e.path.parent()
            && inside_package(base, dir, &prefixes, &mut in_package)
        {
            continue;
        }
        if !plan.chips_ok(&v, &|| e.path.clone()) || (recency && e.flags.is_dir()) {
            continue;
        }
        total += 1;
        ov.push((
            Scored {
                score: if recency {
                    recency_score(e.mtime, e.added)
                } else {
                    score(class, e.mtime)
                },
                id: i as u32,
            },
            e.clone(),
        ));
    }
    all.sort_unstable_by(|a, b| b.cmp(a));
    all.truncate(limit);
    let mut rows: Vec<(u64, OvEntry)> = all
        .into_iter()
        .map(|s| (s.score, base_row(base, s.id)))
        .chain(ov.into_iter().map(|(s, e)| (s.score, e)))
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    rows.truncate(limit);
    Results {
        rows: rows.into_iter().map(|(_, e)| e).collect(),
        total,
        elapsed: start.elapsed(),
    }
}

fn base_row(c: &impl Columns, id: EntryId) -> OvEntry {
    OvEntry {
        path: path_of(c, id),
        name: c.name(id).to_string(),
        folded: String::from_utf8_lossy(c.folded(id)).into_owned(),
        flags: c.flags(id),
        kind: c.kind(id),
        size: c.size(id),
        alloc: c.alloc(id),
        mtime: c.mtime(id),
        ctime: c.ctime(id),
        added: c.added(id),
    }
}

/// The user's left-out folders that apply to this query: not one the search is scoped inside
/// (searching within a left-out folder still finds its files).
fn user_exclusions(q: &Query) -> Vec<PathBuf> {
    let scopes: Vec<&PathBuf> = q
        .scope
        .iter()
        .chain(q.chips.iter().filter_map(|c| match c {
            Chip::Within(p) => Some(p),
            _ => None,
        }))
        .collect();
    q.excluded
        .iter()
        .filter(|x| !scopes.iter().any(|s| s.starts_with(x)))
        .cloned()
        .collect()
}

fn overlay_excluded(e: &OvEntry, q: &Query, root: &Path) -> bool {
    // Only the parts of the path inside the indexed volume count (the root itself may sit under
    // a dot-folder, e.g. a temp directory).
    let rel = e.path.strip_prefix(root).unwrap_or(&e.path);
    if !q.show_hidden
        && rel
            .components()
            .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
    {
        return true;
    }
    if q.include_system {
        return false;
    }
    // A system folder excludes only when the index root is outside it (as in the base walk,
    // where an index rooted inside /private has no "/private" entry to skip).
    let lib = q.home.join("Library");
    let excluded = |p: &Path| e.path.starts_with(p) && !root.starts_with(p);
    SYSTEM_DIRS.iter().any(|s| excluded(Path::new(s)))
        || excluded(&lib)
        || rel.components().any(|c| {
            let s = c.as_os_str().to_string_lossy();
            DEV_DIRS.contains(&s.as_ref())
        })
}

/// Walk ids [from, to) of the base. If `from` lies inside an excluded subtree, skip past it.
fn walk_chunk<C: Columns>(
    idx: &Index<C>,
    plan: &Plan,
    from: u32,
    to: u32,
    lo: u32,
    limit: usize,
    cancel: &AtomicBool,
) -> (BinaryHeap<std::cmp::Reverse<Scored>>, usize) {
    let c = &idx.base;
    let mut heap = BinaryHeap::new();
    let mut total = 0;
    let mut id = from;
    // Ancestors of the chunk start may exclude it (we only see them if they're before `from`).
    let mut a = c.parent(from);
    while let Some(p) = a {
        // Stop at the scope folder: searching inside it is what was asked for.
        if p < lo || (p == lo && lo > 0) {
            break;
        }
        let package = !plan.q.include_system && c.flags(p).is_package();
        if excluded_dir(c, plan, p) || package {
            id = id.max(c.subtree_end(p));
        }
        a = c.parent(p);
    }
    let mut checks = 0u32;
    while id < to {
        checks += 1;
        if checks.is_multiple_of(8192) && cancel.load(Ordering::Relaxed) {
            break;
        }
        if id != 0 && id != lo && excluded_dir(c, plan, id) {
            id = c.subtree_end(id);
            continue;
        }
        let v = View {
            folded: c.folded(id),
            flags: c.flags(id),
            kind: c.kind(id),
            size: c.size(id),
            mtime: c.mtime(id),
            ctime: c.ctime(id),
            added: c.added(id),
        };
        let hidden_file = !plan.q.show_hidden && v.flags.is_hidden();
        if id != 0
            && idx.is_live(id)
            && !hidden_file
            && !plan.range_roots.contains(&id)
            && !(plan.recency && v.flags.is_dir())
            && let Some(class) = rank(v.folded, &plan.terms, plan.first)
            && plan.chips_ok(&v, &|| path_of(c, id))
        {
            total += 1;
            heap.push(std::cmp::Reverse(Scored {
                score: if plan.recency {
                    recency_score(v.mtime, v.added)
                } else {
                    score(class, v.mtime)
                },
                id,
            }));
            if heap.len() > limit {
                heap.pop();
            }
        }
        // A package (e.g. .app) is a match itself, but its contents are skipped by default.
        if id != 0 && id != lo && !plan.q.include_system && v.flags.is_package() {
            id = c.subtree_end(id);
        } else {
            id += 1;
        }
    }
    (heap, total)
}

fn excluded_dir<C: Columns>(c: &C, plan: &Plan, id: EntryId) -> bool {
    if plan.excluded_roots.contains(&id) {
        return true;
    }
    let f = c.flags(id);
    f.is_dir()
        && ((!plan.q.show_hidden && f.is_hidden())
            || (!plan.q.include_system && DEV_DIRS.contains(&c.name(id))))
}
