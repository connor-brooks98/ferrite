//! The index file: a versioned header followed by column sections, all little-endian and 8-byte
//! aligned so they can be read in place from a memory map. Entries are in depth-first preorder,
//! so every folder's subtree is the contiguous id range `id..subtree_end[id]`.

use fs_core::{EntryFlags, Kind};
use memmap2::Mmap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type EntryId = u32;

pub const MAGIC: [u8; 8] = *b"FERRIDX1";
pub const VERSION: u32 = 1;
/// Seconds between 1970-01-01 and 2001-01-01 (Apple's reference date); times are stored as u32
/// seconds since 2001 (0 = unknown), good until 2137.
const APPLE_EPOCH: u64 = 978_307_200;
/// High bit of `folded_off`: the folded name is identical to the original, stored in `names`.
const SAME_AS_NAME: u32 = 1 << 31;

/// Number of column sections, in file order.
const SECTIONS: usize = 17;
const FIXED: usize = 8 + 4 + 4 + 16 + 8 + 8 + 4 + 4; // magic..root_len

/// "Café" → "cafe": Unicode-decomposed, accents dropped, lowercased. Used for matching.
pub fn fold(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    use unicode_normalization::char::is_combining_mark;
    name.nfd()
        .filter(|c| !is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase()
}

pub fn to_stamp(t: Option<SystemTime>) -> u32 {
    t.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs().saturating_sub(APPLE_EPOCH).min(u32::MAX as u64) as u32)
        .unwrap_or(0)
}

/// Unix seconds for a stored stamp (None if unknown).
pub fn stamp_to_unix(s: u32) -> Option<i64> {
    (s != 0).then(|| s as i64 + APPLE_EPOCH as i64)
}

pub fn stamp_to_time(s: u32) -> Option<SystemTime> {
    stamp_to_unix(s).map(|u| UNIX_EPOCH + Duration::from_secs(u as u64))
}

/// Read access shared by the in-memory builder output and the memory-mapped file.
pub trait Columns: Sync {
    fn len(&self) -> u32;
    fn root(&self) -> &Path;
    fn name(&self, id: EntryId) -> &str;
    fn folded(&self, id: EntryId) -> &[u8];
    fn parent(&self, id: EntryId) -> Option<EntryId>;
    fn subtree_end(&self, id: EntryId) -> u32;
    fn flags(&self, id: EntryId) -> EntryFlags;
    fn kind(&self, id: EntryId) -> Kind;
    fn size(&self, id: EntryId) -> u64;
    fn alloc(&self, id: EntryId) -> u64;
    fn rollup_size(&self, id: EntryId) -> u64;
    fn rollup_alloc(&self, id: EntryId) -> u64;
    fn mtime(&self, id: EntryId) -> u32;
    fn ctime(&self, id: EntryId) -> u32;
    fn added(&self, id: EntryId) -> u32;

    fn subtree(&self, id: EntryId) -> Range<u32> {
        id..self.subtree_end(id)
    }
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One entry as the scanner (or a test) hands it to the builder.
#[derive(Debug, Clone)]
pub struct Record {
    pub name: String,
    pub flags: EntryFlags,
    pub kind: Kind,
    pub size: u64,
    pub alloc_size: u64,
    pub mtime: Option<SystemTime>,
    pub ctime: Option<SystemTime>,
    pub added: Option<SystemTime>,
}

impl Record {
    pub fn from_entry(e: &fs_core::Entry) -> Self {
        Record {
            name: e.name.clone(),
            flags: e.flags,
            kind: e.kind,
            size: e.size,
            alloc_size: e.alloc_size,
            mtime: Some(e.modified),
            ctime: Some(e.created),
            added: e.added,
        }
    }
}

/// Owned columns (what the scanner produces and `write` stores).
#[derive(Debug, Default, Clone)]
pub struct IndexData {
    pub(crate) root: PathBuf,
    pub(crate) parent: Vec<u32>,
    pub(crate) subtree_end: Vec<u32>,
    pub(crate) flags: Vec<u8>,
    pub(crate) kind: Vec<u8>,
    pub(crate) size: Vec<u64>,
    pub(crate) alloc_kb: Vec<u32>,
    pub(crate) rollup_size: Vec<u64>,
    pub(crate) rollup_alloc_kb: Vec<u64>,
    pub(crate) mtime: Vec<u32>,
    pub(crate) ctime: Vec<u32>,
    pub(crate) added: Vec<u32>,
    pub(crate) name_off: Vec<u32>,
    pub(crate) name_len: Vec<u16>,
    pub(crate) folded_off: Vec<u32>,
    pub(crate) folded_len: Vec<u16>,
    pub(crate) names: Vec<u8>,
    pub(crate) folded: Vec<u8>,
}

/// Builds `IndexData` from entries pushed in depth-first preorder (children sorted by name).
/// Entry 0 is the root (the volume or folder being indexed).
pub struct IndexBuilder {
    d: IndexData,
}

impl IndexBuilder {
    pub fn new(root: PathBuf) -> Self {
        let mut b = IndexBuilder {
            d: IndexData {
                root,
                ..Default::default()
            },
        };
        b.push_raw(
            u32::MAX,
            &Record {
                name: String::new(),
                flags: EntryFlags::DIR,
                kind: Kind::Folder,
                size: 0,
                alloc_size: 0,
                mtime: None,
                ctime: None,
                added: None,
            },
        );
        b
    }

    /// Append `r` as the next entry in preorder, under `parent`. Returns its id.
    pub fn push(&mut self, parent: EntryId, r: Record) -> EntryId {
        self.push_raw(parent, &r)
    }

    pub fn push_raw(&mut self, parent: EntryId, r: &Record) -> EntryId {
        let d = &mut self.d;
        let id = d.parent.len() as u32;
        d.parent.push(parent);
        d.subtree_end.push(id + 1);
        d.flags.push(r.flags.bits() as u8);
        d.kind.push(r.kind.to_u8());
        d.size.push(r.size);
        d.alloc_kb
            .push(r.alloc_size.div_ceil(4096).min(u32::MAX as u64) as u32);
        d.rollup_size.push(r.size);
        d.rollup_alloc_kb.push(r.alloc_size.div_ceil(4096));
        d.mtime.push(to_stamp(r.mtime));
        d.ctime.push(to_stamp(r.ctime));
        d.added.push(to_stamp(r.added));
        let name = r.name.as_bytes();
        let len = name.len().min(u16::MAX as usize);
        let name_off = d.names.len() as u32;
        d.name_off.push(name_off);
        d.name_len.push(len as u16);
        d.names.extend_from_slice(&name[..len]);
        let f = fold(&r.name);
        if f.as_bytes() == &name[..len] {
            d.folded_off.push(SAME_AS_NAME | name_off);
            d.folded_len.push(len as u16);
        } else {
            let fb = &f.as_bytes()[..f.len().min(u16::MAX as usize)];
            d.folded_off.push(d.folded.len() as u32);
            d.folded_len.push(fb.len() as u16);
            d.folded.extend_from_slice(fb);
        }
        id
    }

    /// Compute subtree ends and size rollups (children always come after their parent).
    pub fn finish(mut self) -> IndexData {
        let d = &mut self.d;
        for i in (1..d.parent.len()).rev() {
            let p = d.parent[i] as usize;
            d.subtree_end[p] = d.subtree_end[p].max(d.subtree_end[i]);
            d.rollup_size[p] += d.rollup_size[i];
            d.rollup_alloc_kb[p] += d.rollup_alloc_kb[i];
        }
        self.d
    }
}

fn bytes_name(names: &[u8], off: u32, len: u16) -> &str {
    let b = &names[off as usize..off as usize + len as usize];
    // Names come from String; a name cut at 64 KiB might split a char — fall back.
    std::str::from_utf8(b).unwrap_or("\u{fffd}")
}

/// Column accessors with the same names for both storage kinds (used by `columns_body!`).
trait Raw {
    fn c_parent(&self) -> &[u32];
    fn c_subtree_end(&self) -> &[u32];
    fn c_flags(&self) -> &[u8];
    fn c_kind(&self) -> &[u8];
    fn c_size(&self) -> &[u64];
    fn c_alloc_kb(&self) -> &[u32];
    fn c_rollup_size(&self) -> &[u64];
    fn c_rollup_alloc_kb(&self) -> &[u64];
    fn c_mtime(&self) -> &[u32];
    fn c_ctime(&self) -> &[u32];
    fn c_added(&self) -> &[u32];
    fn c_name_off(&self) -> &[u32];
    fn c_name_len(&self) -> &[u16];
    fn c_folded_off(&self) -> &[u32];
    fn c_folded_len(&self) -> &[u16];
    fn c_names(&self) -> &[u8];
    fn c_folded(&self) -> &[u8];
}

macro_rules! columns_body {
    () => {
        fn len(&self) -> u32 {
            self.c_parent().len() as u32
        }
        fn name(&self, id: EntryId) -> &str {
            bytes_name(
                self.c_names(),
                self.c_name_off()[id as usize],
                self.c_name_len()[id as usize],
            )
        }
        fn folded(&self, id: EntryId) -> &[u8] {
            let off = self.c_folded_off()[id as usize];
            let len = self.c_folded_len()[id as usize] as usize;
            if off & SAME_AS_NAME != 0 {
                let o = (off & !SAME_AS_NAME) as usize;
                &self.c_names()[o..o + len]
            } else {
                &self.c_folded()[off as usize..off as usize + len]
            }
        }
        fn parent(&self, id: EntryId) -> Option<EntryId> {
            let p = self.c_parent()[id as usize];
            (p != u32::MAX).then_some(p)
        }
        fn subtree_end(&self, id: EntryId) -> u32 {
            self.c_subtree_end()[id as usize]
        }
        fn flags(&self, id: EntryId) -> EntryFlags {
            EntryFlags::from_bits(self.c_flags()[id as usize] as u32)
        }
        fn kind(&self, id: EntryId) -> Kind {
            Kind::from_u8(self.c_kind()[id as usize])
        }
        fn size(&self, id: EntryId) -> u64 {
            self.c_size()[id as usize]
        }
        fn alloc(&self, id: EntryId) -> u64 {
            self.c_alloc_kb()[id as usize] as u64 * 4096
        }
        fn rollup_size(&self, id: EntryId) -> u64 {
            self.c_rollup_size()[id as usize]
        }
        fn rollup_alloc(&self, id: EntryId) -> u64 {
            self.c_rollup_alloc_kb()[id as usize] * 4096
        }
        fn mtime(&self, id: EntryId) -> u32 {
            self.c_mtime()[id as usize]
        }
        fn ctime(&self, id: EntryId) -> u32 {
            self.c_ctime()[id as usize]
        }
        fn added(&self, id: EntryId) -> u32 {
            self.c_added()[id as usize]
        }
    };
}

impl Raw for IndexData {
    fn c_parent(&self) -> &[u32] {
        &self.parent
    }
    fn c_subtree_end(&self) -> &[u32] {
        &self.subtree_end
    }
    fn c_flags(&self) -> &[u8] {
        &self.flags
    }
    fn c_kind(&self) -> &[u8] {
        &self.kind
    }
    fn c_size(&self) -> &[u64] {
        &self.size
    }
    fn c_alloc_kb(&self) -> &[u32] {
        &self.alloc_kb
    }
    fn c_rollup_size(&self) -> &[u64] {
        &self.rollup_size
    }
    fn c_rollup_alloc_kb(&self) -> &[u64] {
        &self.rollup_alloc_kb
    }
    fn c_mtime(&self) -> &[u32] {
        &self.mtime
    }
    fn c_ctime(&self) -> &[u32] {
        &self.ctime
    }
    fn c_added(&self) -> &[u32] {
        &self.added
    }
    fn c_name_off(&self) -> &[u32] {
        &self.name_off
    }
    fn c_name_len(&self) -> &[u16] {
        &self.name_len
    }
    fn c_folded_off(&self) -> &[u32] {
        &self.folded_off
    }
    fn c_folded_len(&self) -> &[u16] {
        &self.folded_len
    }
    fn c_names(&self) -> &[u8] {
        &self.names
    }
    fn c_folded(&self) -> &[u8] {
        &self.folded
    }
}

impl Columns for IndexData {
    fn root(&self) -> &Path {
        &self.root
    }
    columns_body!();
}

// ---------- on disk ----------

/// File header (besides magic/version, which `write` adds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub volume_uuid: [u8; 16],
    /// FSEvents id the index is current up to (resume point).
    pub last_event_id: u64,
    pub created_unix: u64,
    pub root: PathBuf,
}

#[derive(Debug)]
pub enum OpenError {
    Missing,
    BadMagic,
    Version(u32),
    UuidMismatch,
    Truncated,
    Io(io::Error),
}

fn pad8(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(8) {
        buf.push(0);
    }
}

fn le<T: Copy, const N: usize>(v: &[T], f: impl Fn(T) -> [u8; N]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * N);
    for x in v {
        out.extend_from_slice(&f(*x));
    }
    out
}

/// Write atomically: to `<path>.tmp`, fsync, then rename over `path`.
pub fn write(d: &IndexData, h: &Header, path: &Path) -> io::Result<()> {
    let sections: [Vec<u8>; SECTIONS] = [
        le(&d.parent, u32::to_le_bytes),
        le(&d.subtree_end, u32::to_le_bytes),
        d.flags.clone(),
        d.kind.clone(),
        le(&d.size, u64::to_le_bytes),
        le(&d.alloc_kb, u32::to_le_bytes),
        le(&d.rollup_size, u64::to_le_bytes),
        le(&d.rollup_alloc_kb, u64::to_le_bytes),
        le(&d.mtime, u32::to_le_bytes),
        le(&d.ctime, u32::to_le_bytes),
        le(&d.added, u32::to_le_bytes),
        le(&d.name_off, u32::to_le_bytes),
        le(&d.name_len, u16::to_le_bytes),
        le(&d.folded_off, u32::to_le_bytes),
        le(&d.folded_len, u16::to_le_bytes),
        d.names.clone(),
        d.folded.clone(),
    ];
    let root = h.root.as_os_str().as_encoded_bytes();
    let mut head = Vec::new();
    head.extend_from_slice(&MAGIC);
    head.extend_from_slice(&VERSION.to_le_bytes());
    head.extend_from_slice(&0u32.to_le_bytes());
    head.extend_from_slice(&h.volume_uuid);
    head.extend_from_slice(&h.last_event_id.to_le_bytes());
    head.extend_from_slice(&h.created_unix.to_le_bytes());
    head.extend_from_slice(&(d.parent.len() as u32).to_le_bytes());
    head.extend_from_slice(&(root.len() as u32).to_le_bytes());
    head.extend_from_slice(root);
    pad8(&mut head);
    let table_at = head.len();
    head.resize(table_at + SECTIONS * 16, 0);
    let mut off = head.len() as u64;
    for (i, s) in sections.iter().enumerate() {
        let at = table_at + i * 16;
        head[at..at + 8].copy_from_slice(&off.to_le_bytes());
        head[at + 8..at + 16].copy_from_slice(&(s.len() as u64).to_le_bytes());
        off += (s.len() as u64).div_ceil(8) * 8;
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Unique per writer, so two writers (e.g. a helper outliving its app) never interleave.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("fidx.{}.{n}.tmp", std::process::id()));
    let mut f = io::BufWriter::new(File::create(&tmp)?);
    f.write_all(&head)?;
    for s in &sections {
        f.write_all(s)?;
        let pad = s.len().div_ceil(8) * 8 - s.len();
        f.write_all(&[0u8; 8][..pad])?;
    }
    let f = f.into_inner().map_err(|e| e.into_error())?;
    f.sync_all()?;
    fs::rename(&tmp, path)
}

/// A memory-mapped, validated index file.
pub struct MappedIndex {
    map: Mmap,
    header: Header,
    /// (byte offset, byte length) of each section.
    sec: [(usize, usize); SECTIONS],
}

fn rd_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn rd_u64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// Open and validate an index file for the volume with `expected_uuid`. Never panics on bad
/// input: anything malformed is an `OpenError` (the caller then rescans).
pub fn open(path: &Path, expected_uuid: [u8; 16]) -> Result<MappedIndex, OpenError> {
    let f = File::open(path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            OpenError::Missing
        } else {
            OpenError::Io(e)
        }
    })?;
    // SAFETY: index files are only ever replaced by rename (never written in place), so the
    // mapping stays valid; every offset is validated below before use.
    let map = unsafe { Mmap::map(&f) }.map_err(OpenError::Io)?;
    let b = &map[..];
    if b.len() < 8 {
        return Err(OpenError::Truncated);
    }
    if b[..8] != MAGIC {
        return Err(OpenError::BadMagic);
    }
    if b.len() < FIXED {
        return Err(OpenError::Truncated);
    }
    let version = rd_u32(b, 8);
    if version != VERSION {
        return Err(OpenError::Version(version));
    }
    let uuid: [u8; 16] = b[16..32].try_into().unwrap();
    if uuid != expected_uuid {
        return Err(OpenError::UuidMismatch);
    }
    let last_event_id = rd_u64(b, 32);
    let created_unix = rd_u64(b, 40);
    let count = rd_u32(b, 48) as usize;
    let root_len = rd_u32(b, 52) as usize;
    let mut at = FIXED;
    if b.len() < at + root_len {
        return Err(OpenError::Truncated);
    }
    let root = PathBuf::from(String::from_utf8_lossy(&b[at..at + root_len]).into_owned());
    at = (at + root_len).div_ceil(8) * 8;
    if b.len() < at + SECTIONS * 16 {
        return Err(OpenError::Truncated);
    }
    // Element sizes of the fixed-width columns (names/folded are free-form bytes).
    let elem = [4usize, 4, 1, 1, 8, 4, 8, 8, 4, 4, 4, 4, 2, 4, 2];
    let mut sec = [(0usize, 0usize); SECTIONS];
    for (i, s) in sec.iter_mut().enumerate() {
        let off = rd_u64(b, at + i * 16) as usize;
        let len = rd_u64(b, at + i * 16 + 8) as usize;
        if !off.is_multiple_of(8) || off.checked_add(len).is_none_or(|end| end > b.len()) {
            return Err(OpenError::Truncated);
        }
        if i < elem.len() && len != elem[i] * count {
            return Err(OpenError::Truncated);
        }
        *s = (off, len);
    }
    let m = MappedIndex {
        map,
        header: Header {
            volume_uuid: uuid,
            last_event_id,
            created_unix,
            root,
        },
        sec,
    };
    // Name offsets must stay inside the name arenas.
    let (names, folded) = (m.c_names().len(), m.c_folded().len());
    for i in 0..count {
        let (no, nl) = (m.c_name_off()[i] as usize, m.c_name_len()[i] as usize);
        let fo = m.c_folded_off()[i];
        let fl = m.c_folded_len()[i] as usize;
        let folded_ok = if fo & SAME_AS_NAME != 0 {
            ((fo & !SAME_AS_NAME) as usize) + fl <= names
        } else {
            fo as usize + fl <= folded
        };
        if no + nl > names || !folded_ok {
            return Err(OpenError::Truncated);
        }
        // Tree structure (depth-first order): every walk relies on these, so a damaged body
        // must be rejected here rather than send a lookup out of bounds or into a loop.
        let end = m.c_subtree_end()[i] as usize;
        let parent = m.c_parent()[i];
        let shape_ok = if i == 0 {
            parent == u32::MAX && end == count
        } else {
            (parent as usize) < i && end > i && end <= m.c_subtree_end()[parent as usize] as usize
        };
        if !shape_ok {
            return Err(OpenError::Truncated);
        }
    }
    Ok(m)
}

impl MappedIndex {
    pub fn header(&self) -> &Header {
        &self.header
    }

    fn slice<T>(&self, i: usize) -> &[T] {
        let (off, len) = self.sec[i];
        let ptr = self.map[off..off + len].as_ptr();
        debug_assert_eq!(ptr as usize % std::mem::align_of::<T>(), 0);
        // SAFETY: bounds were validated in `open`; the map is page-aligned and every section
        // starts on an 8-byte boundary; T is a plain integer and the host is little-endian.
        unsafe { std::slice::from_raw_parts(ptr as *const T, len / std::mem::size_of::<T>()) }
    }

    /// Size of the mapped file in bytes.
    pub fn file_len(&self) -> usize {
        self.map.len()
    }
}

impl Raw for MappedIndex {
    fn c_parent(&self) -> &[u32] {
        self.slice(0)
    }
    fn c_subtree_end(&self) -> &[u32] {
        self.slice(1)
    }
    fn c_flags(&self) -> &[u8] {
        self.slice(2)
    }
    fn c_kind(&self) -> &[u8] {
        self.slice(3)
    }
    fn c_size(&self) -> &[u64] {
        self.slice(4)
    }
    fn c_alloc_kb(&self) -> &[u32] {
        self.slice(5)
    }
    fn c_rollup_size(&self) -> &[u64] {
        self.slice(6)
    }
    fn c_rollup_alloc_kb(&self) -> &[u64] {
        self.slice(7)
    }
    fn c_mtime(&self) -> &[u32] {
        self.slice(8)
    }
    fn c_ctime(&self) -> &[u32] {
        self.slice(9)
    }
    fn c_added(&self) -> &[u32] {
        self.slice(10)
    }
    fn c_name_off(&self) -> &[u32] {
        self.slice(11)
    }
    fn c_name_len(&self) -> &[u16] {
        self.slice(12)
    }
    fn c_folded_off(&self) -> &[u32] {
        self.slice(13)
    }
    fn c_folded_len(&self) -> &[u16] {
        self.slice(14)
    }
    fn c_names(&self) -> &[u8] {
        self.slice(15)
    }
    fn c_folded(&self) -> &[u8] {
        self.slice(16)
    }
}

impl Columns for MappedIndex {
    fn root(&self) -> &Path {
        &self.header.root
    }
    columns_body!();
}

/// Full path of an entry: the root plus each ancestor's name.
pub fn path_of(c: &impl Columns, id: EntryId) -> PathBuf {
    let mut parts = Vec::new();
    let mut cur = id;
    while let Some(p) = c.parent(cur) {
        parts.push(c.name(cur));
        cur = p;
    }
    let mut out = c.root().to_path_buf();
    for p in parts.iter().rev() {
        out.push(p);
    }
    out
}

/// Find the entry for `path`, descending one component at a time (each folder's children are
/// walked by jumping over the previous child's subtree).
pub fn lookup(c: &impl Columns, path: &Path) -> Option<EntryId> {
    let rel = path.strip_prefix(c.root()).ok()?;
    let mut cur: EntryId = 0;
    for comp in rel.components() {
        let want = comp.as_os_str().to_str()?;
        let end = c.subtree_end(cur);
        let mut child = cur + 1;
        let mut found = None;
        while child < end {
            if c.name(child) == want {
                found = Some(child);
                break;
            }
            child = c.subtree_end(child);
        }
        cur = found?;
    }
    Some(cur)
}
