//! The Ferrite Viewer's global allocator: blocks of `BIG` bytes or more get an anonymous
//! mapping of their own, unmapped when freed. The system allocator keeps freed multi-megabyte
//! blocks dirty in the process for a long time, so a viewer that opened and closed a 50 MB text
//! file kept its 48 MB text buffer in its footprint (and a 1M-triangle mesh its vertex arrays).
//! Smaller blocks, and every block in the main Ferrite process, go to the system allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Blocks at least this big are mapped (when enabled).
pub const BIG: usize = 1 << 20;

/// The VM page size (16 KiB on Apple silicon, 4 KiB on Intel), read once.
static PAGE: AtomicUsize = AtomicUsize::new(0);

/// Mappings are aligned to the page size and no more; larger alignments go to the system
/// allocator.
fn page_size() -> usize {
    match PAGE.load(Ordering::Relaxed) {
        0 => {
            // SAFETY: sysconf has no preconditions.
            let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            let p = if p > 0 { p as usize } else { 4096 };
            PAGE.store(p, Ordering::Relaxed);
            p
        }
        p => p,
    }
}

static ENABLED: AtomicBool = AtomicBool::new(false);
/// Bytes currently in mappings made by `map`.
static MAPPED: AtomicUsize = AtomicUsize::new(0);

/// Bytes held in live mapped blocks (not counted by malloc's statistics).
pub fn mapped_bytes() -> usize {
    MAPPED.load(Ordering::Relaxed)
}

/// Map big blocks from now on. Call first thing in `main`, before any big block is allocated.
/// A block's size and alignment decide whether it is mapped; on free, a block malloc owns
/// (`malloc_zone_from_ptr`) always goes back to malloc, so a big block allocated before this
/// call is still freed correctly.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

pub struct BigAlloc;

fn mapped(l: Layout) -> bool {
    l.size() >= BIG && ENABLED.load(Ordering::Relaxed) && l.align() <= page_size()
}

fn map(size: usize) -> *mut u8 {
    // SAFETY: a fresh private anonymous mapping (zero-filled); failure is checked.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        std::ptr::null_mut()
    } else {
        MAPPED.fetch_add(size, Ordering::Relaxed);
        p.cast()
    }
}

// SAFETY: every block is either a whole mapping (unmapped exactly once, with the size it was
// mapped with: the layout's) or comes from `System`, chosen by `mapped(layout)`, which gives the
// same answer for a block's allocation and its free because `ENABLED` only changes before any
// big block exists.
unsafe impl GlobalAlloc for BigAlloc {
    // Not inlined: every allocation in the program would otherwise carry a copy (+270 KB).
    #[inline(never)]
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if mapped(l) {
            map(l.size())
        } else {
            // SAFETY: forwarded unchanged.
            unsafe { System.alloc(l) }
        }
    }

    #[inline(never)]
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        if mapped(l) {
            map(l.size()) // anonymous mappings are zero-filled
        } else {
            // SAFETY: forwarded unchanged.
            unsafe { System.alloc_zeroed(l) }
        }
    }

    #[inline(never)]
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // A malloc block is never unmapped, even if the size rule says "mapped" (a big block
        // allocated before `enable`, say): malloc knows its own blocks.
        // SAFETY: malloc_zone_from_ptr accepts any pointer.
        if mapped(l) && unsafe { libc::malloc_zone_from_ptr(p.cast()) }.is_null() {
            // SAFETY: `p` is the start of a mapping of `l.size()` bytes made by `map`.
            unsafe { libc::munmap(p.cast(), l.size()) };
            MAPPED.fetch_sub(l.size(), Ordering::Relaxed);
        } else {
            // SAFETY: forwarded unchanged.
            unsafe { System.dealloc(p, l) }
        }
    }

    #[inline(never)]
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller guarantees `new_size` with `l.align()` is a valid layout.
        let nl = unsafe { Layout::from_size_align_unchecked(new_size, l.align()) };
        if !mapped(l) && !mapped(nl) {
            // SAFETY: forwarded unchanged.
            return unsafe { System.realloc(p, l, new_size) };
        }
        // SAFETY: `nl` is a valid non-zero layout (new_size ≥ 1 is the caller's contract).
        let q = unsafe { self.alloc(nl) };
        if !q.is_null() {
            // SAFETY: both blocks are valid for the smaller size and do not overlap.
            unsafe { std::ptr::copy_nonoverlapping(p, q, l.size().min(new_size)) };
            // SAFETY: `p` was allocated by this allocator with `l`.
            unsafe { self.dealloc(p, l) };
        }
        q
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The tests measure the process footprint: run them one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn fill_check(a: &BigAlloc, size: usize, align: usize) {
        let l = Layout::from_size_align(size, align).unwrap();
        unsafe {
            let p = a.alloc_zeroed(l);
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0);
            assert!((0..size).step_by(4093).all(|i| *p.add(i) == 0));
            p.write_bytes(0xAB, size);
            // Grow across the threshold and back, keeping the contents.
            let q = a.realloc(p, l, size * 3);
            assert!(!q.is_null());
            assert!((0..size).step_by(4093).all(|i| *q.add(i) == 0xAB));
            let l3 = Layout::from_size_align(size * 3, align).unwrap();
            let r = a.realloc(q, l3, size / 2 + 1);
            assert!((0..size / 2 + 1).step_by(4093).all(|i| *r.add(i) == 0xAB));
            a.dealloc(r, Layout::from_size_align(size / 2 + 1, align).unwrap());
        }
    }

    #[test]
    fn small_and_big_blocks_round_trip() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        enable();
        let a = BigAlloc;
        for size in [16, 4096, BIG / 2, BIG - 1, BIG, BIG + 1, 3 * BIG, 50 << 20] {
            // 8 and 16 KiB: above the page size on Intel (system allocator), at or below it on
            // Apple silicon (mapped); either way the block must come back aligned.
            for align in [1, 8, 64, 4096, 8 << 10, 16 << 10] {
                fill_check(&a, size, align);
            }
        }
        // An alignment above a page goes to the system allocator.
        fill_check(&a, BIG * 2, 64 << 10);
    }

    #[test]
    fn a_malloc_block_is_never_unmapped() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        enable();
        // A big block from malloc (as one allocated before `enable` would be), freed through
        // the mapping rule: it must go back to malloc, not to munmap.
        let l = Layout::from_size_align(4 * BIG, 8).unwrap();
        unsafe {
            let p = System.alloc(l);
            assert!(!libc::malloc_zone_from_ptr(p.cast()).is_null());
            p.write_bytes(7, l.size());
            BigAlloc.dealloc(p, l);
            // And a mapped block is not malloc's.
            let q = BigAlloc.alloc(l);
            assert!(libc::malloc_zone_from_ptr(q.cast()).is_null());
            BigAlloc.dealloc(q, l);
        }
    }

    #[test]
    fn freed_big_blocks_leave_the_footprint() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        enable();
        // What the viewer does per file: a worker thread grows buffers by doubling to tens of
        // megabytes, touches them, and frees them all. The system allocator kept such blocks
        // (+64 MB per round in the viewer); mapped blocks are gone once freed.
        let before = footprint();
        for _ in 0..4 {
            std::thread::spawn(|| {
                let a = BigAlloc;
                let mut blocks = Vec::new();
                let mut size = 1 << 20;
                while size <= 32 << 20 {
                    let l = Layout::from_size_align(size, 8).unwrap();
                    unsafe {
                        let p = a.alloc(l);
                        p.write_bytes(1, size); // touch every page
                        blocks.push((p, l));
                    }
                    size *= 2;
                }
                for (p, l) in blocks {
                    unsafe { a.dealloc(p, l) };
                }
            })
            .join()
            .unwrap();
        }
        let grown = footprint() - before;
        assert!(grown < 8 << 20, "footprint grew {} MB", grown >> 20);
    }

    fn footprint() -> i64 {
        // SAFETY: zeroed is a valid rusage_info_v2; proc_pid_rusage fills it.
        let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        let r = unsafe {
            libc::proc_pid_rusage(
                libc::getpid(),
                libc::RUSAGE_INFO_V2,
                (&mut info as *mut libc::rusage_info_v2).cast(),
            )
        };
        assert_eq!(r, 0);
        info.ri_phys_footprint as i64
    }
}
