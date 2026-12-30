//! Explicit C heap ownership. Headers live inside the backing block. Only
//! registered blocks participate in the index, never ordinary TLS allocations.
use crate::tls::{tls_alloc, tls_dealloc};
use core::{
    mem::{align_of, size_of},
    ptr::{null_mut, NonNull},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
use mi_sys::{NativeOsMemory, OsMemory};
use std::sync::{Mutex, MutexGuard};

pub struct Handle {
    arena: usize,
    tag: i32,
    allow_destroy: bool,
    is_backing: bool,
    first: *mut Block,
    guarded_sample_rate: usize,
    guarded_sample_seed: usize,
    guarded_min: usize,
    guarded_max: usize,
}
impl Handle {
    #[must_use]
    pub const fn backing() -> Self {
        Self {
            arena: 0,
            tag: 0,
            allow_destroy: false,
            is_backing: true,
            first: null_mut(),
            guarded_sample_rate: 0,
            guarded_sample_seed: 0,
            guarded_min: 0,
            guarded_max: 0,
        }
    }
}
struct Block {
    data: *mut u8,
    size: usize,
    heap: *mut Handle,
    prev: *mut Block,
    next: *mut Block,
    hash: *mut Block,
    arena: usize,
    before: *mut Block,
    after: *mut Block,
    tag: i32,
    subproc: usize,
}
#[derive(Clone, Copy)]
struct Region {
    base: *mut u8,
    end: usize,
    exclusive: bool,
    first: *mut Block,
}
const EMPTY: Region = Region {
    base: null_mut(),
    end: 0,
    exclusive: true,
    first: null_mut(),
};
const N: usize = 4096;
struct Index {
    regions: [Region; 64],
    heads: [*mut Block; N],
    handles: [*mut Handle; 64],
}
// SAFETY: arena_gap bounds each header. Mutex serializes all index mutations and pins linked storage.
unsafe impl Send for Index {}
static INDEX: Mutex<Index> = Mutex::new(Index {
    regions: [EMPTY; 64],
    heads: [null_mut(); N],
    handles: [null_mut(); 64],
});
static ACTIVE: [AtomicBool; N] = [const { AtomicBool::new(false) }; N];
static SHARED: AtomicBool = AtomicBool::new(false);
static REGION_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static HANDLE_COUNT: AtomicUsize = AtomicUsize::new(0);
fn index() -> MutexGuard<'static, Index> {
    INDEX.lock().unwrap_or_else(|e| e.into_inner())
}
fn slot(p: *mut u8) -> usize {
    (p.addr() >> 4 ^ p.addr() >> 16) % N
}
#[inline(always)]
pub fn shared() -> bool {
    SHARED.load(Ordering::Relaxed)
}
#[inline(always)]
pub fn has_regions() -> bool {
    REGION_COUNT.load(Ordering::Relaxed) > 0
}
#[inline(always)]
pub fn has_allocations() -> bool {
    ALLOC_COUNT.load(Ordering::Relaxed) > 0
}
pub fn is_tiny_handle(h: *mut Handle) -> bool {
    if h.is_null() || HANDLE_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    index().handles.contains(&h)
}
pub fn region(id: usize) -> Option<(*mut u8, usize)> {
    let r = *index().regions.get(id)?;
    (!r.base.is_null()).then(|| (r.base, r.end - r.base.addr()))
}
pub fn contains_address(addr: usize) -> bool {
    index()
        .regions
        .iter()
        .any(|r| addr >= r.base.addr() && addr < r.end)
}
pub fn arena_snapshot() -> [Option<(usize, usize, usize, bool)>; 64] {
    let ix = index();
    let mut out = [None; 64];
    for (i, r) in ix.regions.iter().enumerate() {
        if !r.base.is_null() {
            out[i] = Some((i, r.base.addr(), r.end - r.base.addr(), r.exclusive));
        }
    }
    out
}
/// # Safety
/// The complete mapping must be exclusively donated for the process lifetime.
pub unsafe fn register(
    base: *mut u8,
    size: usize,
    committed: bool,
    exclusive: bool,
) -> Option<usize> {
    let os = NativeOsMemory::new();
    let p = NonNull::new(base)?;
    let end = base.addr().checked_add(size)?;
    if size > isize::MAX as usize
        || size <= size_of::<Block>()
        || !base.addr().is_multiple_of(align_of::<Block>())
    {
        return None;
    }
    let mut ix = index();
    if ix
        .regions
        .iter()
        .any(|r| base.addr() < r.end && r.base.addr() < end)
    {
        return None;
    }
    let id = (1..ix.regions.len()).find(|&i| ix.regions[i].base.is_null())?;
    if !committed {
        if !base.addr().is_multiple_of(os.page_size()) || !size.is_multiple_of(os.page_size()) {
            return None;
        }
        // SAFETY: caller donated the reserved mapping and both endpoints are page aligned per align_up.
        unsafe { os.recommit(p, size) }.ok()?;
    }
    ix.regions[id] = Region {
        base,
        end,
        exclusive,
        first: null_mut(),
    };
    REGION_COUNT.fetch_add(1, Ordering::Release);
    if !exclusive {
        SHARED.store(true, Ordering::Release)
    }
    Some(id)
}
pub fn reserve_os_arena(
    size: usize,
    commit: bool,
    allow_large: bool,
    exclusive: bool,
) -> Option<usize> {
    if size == 0 {
        return None;
    }
    let os = NativeOsMemory::new();
    let page = os.page_size();
    let aligned = mi_core::align_up(size, page)?;
    let info = if commit && allow_large {
        // SAFETY: `size > 0`; falls back to ordinary aligned reservation if large pages are unavailable.
        unsafe { os.reserve_huge_os_pages(size, -1) }
            .or_else(|_| unsafe { os.reserve_aligned(aligned, page, commit) })
            .ok()?
    } else {
        // SAFETY: `aligned > 0` and `page` is a power of two OS page size.
        unsafe { os.reserve_aligned(aligned, page, commit) }.ok()?
    };
    // SAFETY: newly reserved OS mapping is donated exclusively for the process lifetime.
    if let Some(id) = unsafe { register(info.ptr.as_ptr(), info.size, commit, exclusive) } {
        Some(id)
    } else {
        // SAFETY: registration failed; return the exact mapping to the OS.
        unsafe { os.free(info.ptr, info.size, page) };
        None
    }
}
pub fn reserve_huge_os_pages_arena(
    pages: usize,
    numa_node: i32,
    timeout_msecs: usize,
    exclusive: bool,
) -> (Option<usize>, usize) {
    if pages == 0 {
        return (Some(0), 0);
    }
    const ONE_GIB: usize = 1usize << 30;
    let os = NativeOsMemory::new();
    let page = os.page_size();
    if let Some(total) = pages.checked_mul(ONE_GIB) {
        // SAFETY: `total > 0`; attempts contiguous huge-page reservation first.
        if let Ok(info) = unsafe { os.reserve_huge_os_pages(total, numa_node) } {
            // SAFETY: newly reserved OS mapping is donated exclusively for the process lifetime.
            if let Some(id) = unsafe { register(info.ptr.as_ptr(), info.size, true, exclusive) } {
                return (Some(id), pages);
            }
            // SAFETY: registration failed; return the exact mapping to the OS.
            unsafe { os.free(info.ptr, info.size, page) };
        }
    }
    let start_ms = os.clock_now_ms();
    let mut first_id: Option<usize> = None;
    let mut reserved = 0usize;
    for _ in 0..pages {
        if timeout_msecs > 0 && os.clock_now_ms().saturating_sub(start_ms) >= timeout_msecs as u64 {
            break;
        }
        // SAFETY: `ONE_GIB > 0`; requests one huge-page arena per iteration.
        let Ok(info) = (unsafe { os.reserve_huge_os_pages(ONE_GIB, numa_node) }) else {
            break;
        };
        // SAFETY: newly reserved OS mapping is donated exclusively for the process lifetime.
        if let Some(id) = unsafe { register(info.ptr.as_ptr(), info.size, true, exclusive) } {
            if first_id.is_none() {
                first_id = Some(id);
            }
            reserved += 1;
        } else {
            // SAFETY: registration failed; return the exact mapping to the OS.
            unsafe { os.free(info.ptr, info.size, page) };
            break;
        }
    }
    (first_id, reserved)
}
pub fn create_ex(arena: usize, tag: i32, allow_destroy: bool) -> *mut Handle {
    if arena != 0 && region(arena).is_none() {
        return null_mut();
    }
    let h = tls_alloc(size_of::<Handle>()).cast::<Handle>();
    if !h.is_null() {
        // SAFETY: bin_from_size covers Handle, whose alignment is WORD_SIZE.
        unsafe {
            h.write(Handle {
                arena,
                tag,
                allow_destroy,
                is_backing: false,
                first: null_mut(),
                guarded_sample_rate: 0,
                guarded_sample_seed: 0,
                guarded_min: 0,
                guarded_max: 0,
            })
        }
        let mut ix = index();
        if let Some(slot) = ix.handles.iter_mut().find(|s| s.is_null()) {
            *slot = h;
            HANDLE_COUNT.fetch_add(1, Ordering::Release);
        }
    }
    h
}
pub fn create(arena: usize) -> *mut Handle {
    create_ex(arena, 0, true)
}
/// # Safety
/// Caller must pass null or a live Handle.
pub unsafe fn is_backing(h: *mut Handle) -> bool {
    // SAFETY: caller pins the live Handle.
    !h.is_null() && unsafe { (*h).is_backing }
}
/// # Safety
/// Caller must pass null or a live Handle.
pub unsafe fn heap_tag(h: *mut Handle) -> i32 {
    if h.is_null() {
        0
    } else {
        // SAFETY: caller pins the live Handle.
        unsafe { (*h).tag }
    }
}
/// # Safety
/// Caller must pass null or a live Handle.
pub unsafe fn set_guarded_sample_rate(h: *mut Handle, rate: usize, seed: usize) {
    if !h.is_null() {
        // SAFETY: caller pins the live Handle for exclusive mutation.
        unsafe {
            (*h).guarded_sample_rate = rate;
            (*h).guarded_sample_seed = seed;
        }
    }
}
/// # Safety
/// Caller must pass null or a live Handle.
pub unsafe fn set_guarded_size_bound(h: *mut Handle, min: usize, max: usize) {
    if !h.is_null() {
        // SAFETY: caller pins the live Handle for exclusive mutation.
        unsafe {
            (*h).guarded_min = min;
            (*h).guarded_max = max;
        }
    }
}
impl Region {
    fn claim_at(&mut self, size: usize, a: usize, offset: usize) -> Option<(*mut Block, *mut u8)> {
        let mut pos = self.base.addr();
        let mut prev: *mut Block = null_mut();
        let mut next = self.first;
        loop {
            let limit = if next.is_null() {
                self.end
            } else {
                next.addr()
            };
            let start = mi_core::align_up(pos, align_of::<Block>())?;
            // SAFETY: arena_gap_at bounds header and payload in this free interval. The index guard pins neighbors.
            unsafe {
                if let Some(addr) =
                    mi_core::arena_gap_at(start, limit, size_of::<Block>(), size, a, offset)
                {
                    let b = self.base.with_addr(start).cast::<Block>();
                    if prev.is_null() {
                        self.first = b
                    } else {
                        (*prev).after = b
                    }
                    if !next.is_null() {
                        (*next).before = b
                    }
                    (&raw mut (*b).before).write(prev);
                    (&raw mut (*b).after).write(next);
                    return Some((b, self.base.with_addr(addr)));
                }
                if next.is_null() {
                    return None;
                }
                pos = (*next).data.addr() + (*next).size;
                prev = next;
                next = (*next).after;
            }
        }
    }
}
/// # Safety
/// Pass a live handle or null for shared arenas only. Serialize handle deletion.
pub unsafe fn allocate_at(
    h: *mut Handle,
    n: usize,
    a: usize,
    offset: usize,
    zero: bool,
    subproc: usize,
) -> *mut u8 {
    if !a.is_power_of_two() {
        return null_mut();
    }
    let n = n.max(1);
    // SAFETY: caller pins the Handle whose bin_from_size allocation covers both fields.
    let (id, tag) = unsafe {
        if h.is_null() {
            (0, 0)
        } else {
            ((*h).arena, (*h).tag)
        }
    };
    let mut ix = index();
    let found = ix.regions.iter_mut().enumerate().find_map(|(i, r)| {
        if (id == 0 && !r.exclusive) || (id != 0 && id == i) {
            r.claim_at(n, a, offset).map(|(b, p)| (i, b, p))
        } else {
            None
        }
    });
    let (arena, b, p) = if let Some(t) = found {
        t
    } else {
        if id != 0 || h.is_null() {
            return null_mut();
        }
        drop(ix);
        let Some(total) = n
            .checked_add(size_of::<Block>())
            .and_then(|s| s.checked_add(a - 1))
            .filter(|&s| s <= isize::MAX as usize)
        else {
            return null_mut();
        };
        let base = tls_alloc(total);
        if base.is_null() {
            return null_mut();
        }
        let Some(addr) = mi_core::arena_gap_at(
            base.addr(),
            base.addr() + total,
            size_of::<Block>(),
            n,
            a,
            offset,
        ) else {
            // SAFETY: fresh bin_from_size backing was never published.
            unsafe { tls_dealloc(base) }
            return null_mut();
        };
        ix = index();
        (0, base.cast::<Block>(), base.with_addr(addr))
    };
    let k = slot(p);
    // SAFETY: arena_gap_at established disjoint aligned header and data. Only claim_at initializes arena links.
    unsafe {
        let (before, after) = if arena == 0 {
            (null_mut(), null_mut())
        } else {
            ((*b).before, (*b).after)
        };
        let next = if h.is_null() { null_mut() } else { (*h).first };
        b.write(Block {
            data: p,
            size: n,
            heap: h,
            prev: null_mut(),
            next,
            hash: ix.heads[k],
            arena,
            before,
            after,
            tag,
            subproc,
        });
        if !next.is_null() {
            (*next).prev = b
        }
        if !h.is_null() {
            (*h).first = b
        }
        ix.heads[k] = b;
        ACTIVE[k].store(true, Ordering::Release);
        ALLOC_COUNT.fetch_add(1, Ordering::Release);
        drop(ix);
        if zero {
            p.write_bytes(0, n)
        }
    }
    p
}
/// # Safety
/// Pass a live handle or null for shared arenas only. Serialize handle deletion.
pub unsafe fn allocate(h: *mut Handle, n: usize, a: usize, zero: bool) -> *mut u8 {
    // SAFETY: forwarded to allocate_at with offset 0 and subproc 0.
    unsafe { allocate_at(h, n, a, 0, zero, 0) }
}
/// Query, or detach an exclusively owned live block.
/// # Safety
/// Removal requires ownership and no active traversal of the associated heap.
pub unsafe fn lookup(p: *mut u8, remove: bool) -> Option<(usize, *mut Handle)> {
    let k = slot(p);
    if !ACTIVE[k].load(Ordering::Acquire) {
        return None;
    }
    let mut ix = index();
    let mut link = &raw mut ix.heads[k];
    // SAFETY: the guard pins arena_gap headers. Unlink from all lists before recycling storage.
    unsafe {
        while !(*link).is_null() {
            let b = *link;
            if (*b).data != p {
                link = &raw mut (*b).hash;
                continue;
            }
            let h = (*b).heap;
            let result = Some(((*b).size, h));
            if !remove {
                return result;
            }
            *link = (*b).hash;
            if ix.heads[k].is_null() {
                ACTIVE[k].store(false, Ordering::Release)
            }
            if !h.is_null() {
                if (*b).prev.is_null() {
                    (*h).first = (*b).next
                } else {
                    (*(*b).prev).next = (*b).next
                }
                if !(*b).next.is_null() {
                    (*(*b).next).prev = (*b).prev
                }
            }
            if (*b).arena == 0 {
                drop(ix);
                tls_dealloc(b.cast())
            } else {
                if (*b).before.is_null() {
                    ix.regions[(*b).arena].first = (*b).after
                } else {
                    (*(*b).before).after = (*b).after
                }
                if !(*b).after.is_null() {
                    (*(*b).after).before = (*b).before
                }
            }
            ALLOC_COUNT.fetch_sub(1, Ordering::Release);
            return result;
        }
    }
    None
}
/// # Safety
/// The caller must keep the heap and all its blocks stable throughout the callbacks.
pub unsafe fn visit(h: *mut Handle, mut f: impl FnMut(*mut u8, usize, usize) -> bool) -> bool {
    if h.is_null() {
        return false;
    }
    // SAFETY: caller pins the arena_gap headers. Read only fields stable during unrelated hash mutations.
    unsafe {
        let mut b = (*h).first;
        while !b.is_null() {
            let p = (*b).data;
            let n = (*b).size;
            if !f(p, n, p.addr() - b.addr() + n) {
                return false;
            }
            b = (*b).next;
        }
    }
    true
}
/// # Safety
/// The caller must keep abandoned blocks stable throughout the callbacks (no concurrent `mi_free` or `allocate`).
pub unsafe fn visit_abandoned(
    subproc: usize,
    heap_tag: i32,
    mut f: impl FnMut(*mut u8, usize, usize, i32) -> bool,
) -> bool {
    let ix = index();
    for head in ix.heads {
        let mut b = head;
        // SAFETY: index guard pins arena_gap headers while no concurrent heap mutations occur.
        unsafe {
            while !b.is_null() {
                if (*b).heap.is_null()
                    && (*b).subproc == subproc
                    && (heap_tag == -1 || (*b).tag == heap_tag)
                {
                    let p = (*b).data;
                    let n = (*b).size;
                    if !f(p, n, p.addr() - b.addr() + n, (*b).tag) {
                        return false;
                    }
                }
                b = (*b).hash;
            }
        }
    }
    true
}
/// # Safety
/// Consume a live handle once. Destroy requires exclusive access to all blocks.
pub unsafe fn close(h: *mut Handle, destroy: bool) {
    if h.is_null() {
        return;
    }
    // SAFETY: the index pins arena_gap headers during detachment. No other handle operation is permitted.
    unsafe {
        if (*h).is_backing {
            return;
        }
        let destroy = destroy && (*h).allow_destroy;
        loop {
            let guard = index();
            let b = (*h).first;
            if b.is_null() {
                break;
            }
            if destroy {
                let p = (*b).data;
                drop(guard);
                lookup(p, true);
            } else {
                (*h).first = (*b).next;
                (*b).heap = null_mut();
                (*b).prev = null_mut();
                (*b).next = null_mut();
                if !(*h).first.is_null() {
                    (*(*h).first).prev = null_mut()
                }
            }
        }
        {
            let mut ix = index();
            if let Some(slot) = ix.handles.iter_mut().find(|s| **s == h) {
                *slot = null_mut();
                HANDLE_COUNT.fetch_sub(1, Ordering::Release);
            }
        }
        tls_dealloc(h.cast())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_reuse_and_visit() {
        static mut STORAGE: [u64; 1024] = [0; 1024];
        let start = (&raw mut STORAGE).cast::<u8>();
        // SAFETY: test donates static exclusive storage to arena_gap and unlinks all blocks before the handle expires.
        unsafe {
            let id = register(start, 8192, true, true).unwrap();
            let mut handle = Handle {
                arena: id,
                tag: 7,
                allow_destroy: false,
                is_backing: false,
                first: null_mut(),
                guarded_sample_rate: 0,
                guarded_sample_seed: 0,
                guarded_min: 0,
                guarded_max: 0,
            };
            let h = &raw mut handle;
            let p = allocate_at(h, 65, 64, 16, false, 42);
            let q = allocate(h, 32, 16, true);
            assert!(!p.is_null() && !q.is_null());
            assert_eq!((p.addr() + 16) % 64, 0);
            p.write_bytes(42, 65);
            assert_eq!(lookup(p, true), Some((65, h)));
            let r = allocate_at(h, 65, 64, 16, true, 42);
            assert_eq!(r, p);
            assert_eq!(r.add(64).read(), 0);
            let mut count = 0;
            assert!(visit(h, |b, n, _| {
                count += 1;
                lookup(b, false) == Some((n, h))
            }));
            assert_eq!(count, 2);
            assert!(lookup(q, true).is_some());
            assert!(lookup(r, true).is_some());
            assert!(lookup(r, false).is_none());
            assert!(handle.first.is_null());
        }
    }

    #[test]
    fn backing_and_abandoned_visit_behavior() {
        static mut STORAGE2: [u64; 512] = [0; 512];
        let start = (&raw mut STORAGE2).cast::<u8>();
        // SAFETY: test donates static exclusive storage and stack-pinned handles.
        unsafe {
            let mut b = Handle::backing();
            let bh = &raw mut b;
            assert!(is_backing(bh));
            close(bh, true);
            assert!(is_backing(bh));

            let id = register(start, 4096, true, true).unwrap();
            let mut custom = Handle {
                arena: id,
                tag: 11,
                allow_destroy: false,
                is_backing: false,
                first: null_mut(),
                guarded_sample_rate: 0,
                guarded_sample_seed: 0,
                guarded_min: 0,
                guarded_max: 0,
            };
            let h = &raw mut custom;
            assert_eq!(heap_tag(h), 11);
            let p = allocate_at(h, 48, 32, 8, true, 99);
            assert!(!p.is_null());
            assert_eq!((p.addr() + 8) % 32, 0);
            // Detach p from custom handle via close-style unlink without freeing stack Handle.
            let blk = (*h).first;
            assert!(!blk.is_null());
            (*h).first = null_mut();
            (*blk).heap = null_mut();
            (*blk).prev = null_mut();
            (*blk).next = null_mut();

            assert!(lookup(p, false).is_some());
            let mut found = 0usize;
            assert!(visit_abandoned(99, 11, |ptr, sz, _, tag| {
                if ptr == p {
                    assert_eq!(sz, 48);
                    assert_eq!(tag, 11);
                    found += 1;
                }
                true
            }));
            assert_eq!(found, 1);
            assert!(lookup(p, true).is_some());
        }
    }
}
