//! Direct radix directory. Directory blocks remain stable until exclusive teardown.
use crate::{
    page::Page,
    qsbr::{Node, QsbrDomain, Retired},
};
use core::{
    ptr::{self, NonNull},
    sync::atomic::{AtomicPtr, Ordering::*},
};
use mi_core::{ARENA_SLICE_SIZE, PAGE_MAP_SUB_COUNT};
use mi_sys::OsMemory;

type Table = [AtomicPtr<Page>; PAGE_MAP_SUB_COUNT];
type Slot = AtomicPtr<Node<Table>>;
type Directory = [Slot; 512];

pub struct PageMap {
    roots: [AtomicPtr<Directory>; 1024],
    pub(crate) domain: QsbrDomain,
    retired: Retired<Table>,
}
impl PageMap {
    pub const fn new() -> Self {
        Self {
            roots: [const { AtomicPtr::new(ptr::null_mut()) }; 1024],
            domain: QsbrDomain::new(),
            retired: Retired::new(),
        }
    }
    #[inline(always)]
    fn slot(&self, l1: usize, allocate: impl FnOnce() -> Option<*mut Directory>) -> Option<&Slot> {
        let (a, b) = mi_core::page_map_directory(l1)?;
        let root = &self.roots[a];
        let mut dir = root.load(Acquire);
        if dir.is_null() {
            dir = allocate()?;
        }
        // SAFETY: page_map_directory bounds b and published directories live until exclusive release_all.
        Some(unsafe { &(*dir)[b] })
    }
    #[inline(always)]
    pub fn lookup(&self, addr: u64) -> *mut Page {
        let _reader = self.domain.read_for(mi_core::page_map_l2_index(addr));
        // SAFETY: qsbr_can_reclaim excludes table destruction during this traversal.
        unsafe { self.lookup_ordered(addr, SeqCst) }
    }
    /// # Safety
    /// An outstanding allocation must pin this mapping until the lookup completes.
    #[inline(always)]
    pub(crate) unsafe fn lookup_live(&self, addr: u64) -> *mut Page {
        // SAFETY: a live page_map_l1_index mapping prevents Node::close.
        unsafe { self.lookup_ordered(addr, Acquire) }
    }
    #[inline(always)]
    unsafe fn lookup_ordered(&self, addr: u64, order: core::sync::atomic::Ordering) -> *mut Page {
        let Some(slot) = mi_core::page_map_l1_index(addr).and_then(|i| self.slot(i, || None))
        else {
            return ptr::null_mut();
        };
        let p = slot.load(order);
        if p.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: page_map_l2_index bounds the offset in the pinned table.
        unsafe { (*p).value[mi_core::page_map_l2_index(addr)].load(Acquire) }
    }
    fn directory(&self, os: &impl OsMemory, l1: usize) -> Option<*mut Directory> {
        let (a, _) = mi_core::page_map_directory(l1)?;
        let bytes = mi_core::align_up(size_of::<Directory>(), os.page_size())?;
        // SAFETY: align_up covers a zeroed directory of null atomic pointers.
        let p = unsafe { os.alloc_aligned(bytes, os.page_size()) }.ok()?.ptr;
        match self.roots[a].compare_exchange(ptr::null_mut(), p.cast().as_ptr(), AcqRel, Acquire) {
            Ok(_) => Some(p.cast().as_ptr()),
            Err(other) => {
                // SAFETY: unpublished directory retains the original align_up layout.
                unsafe { os.free(p, bytes, os.page_size()) };
                Some(other)
            }
        }
    }
    fn update(&self, os: &impl OsMemory, addr: u64, page: *mut Page) -> Option<()> {
        let l1 = mi_core::page_map_l1_index(addr)?;
        let slot = self.slot(l1, || {
            if page.is_null() {
                None
            } else {
                self.directory(os, l1)
            }
        })?;
        loop {
            let mut p = slot.load(SeqCst);
            let creating = p.is_null();
            if creating {
                if page.is_null() {
                    return None;
                }
                let fresh = Node::<Table>::allocate(os)?;
                p = fresh.as_ptr();
                if slot
                    .compare_exchange(ptr::null_mut(), p, SeqCst, SeqCst)
                    .is_err()
                {
                    // SAFETY: failed publication leaves this align_up allocation private.
                    unsafe { Node::free(fresh, os) };
                    continue;
                }
            }
            // SAFETY: set_range pins detached nodes through qsbr_can_reclaim.
            let node = unsafe { &*p };
            if !creating && !node.acquire() {
                self.retired.unlink(slot, p);
                continue;
            }
            let old = node.value[mi_core::page_map_l2_index(addr)].swap(page, AcqRel);
            if !old.is_null() {
                node.release()
            }
            if page.is_null() {
                node.release()
            }
            return Some(());
        }
    }
    /// # Safety
    /// The caller owns this range exclusively, uses the same OS and maps only vacant slices.
    #[cold]
    #[inline(never)]
    pub unsafe fn set_range(
        &self,
        os: &impl OsMemory,
        base: u64,
        count: usize,
        page: *mut Page,
    ) -> bool {
        let _reader = self.domain.read_for(mi_core::page_map_l2_index(base));
        let step = ARENA_SLICE_SIZE as u64;
        if count as u64 > mi_core::PAGE_MAP_MAX_ADDR.saturating_sub(base) / step {
            return false;
        }
        for i in 0..count {
            if self.update(os, base + i as u64 * step, page).is_none() {
                if !page.is_null() {
                    for j in 0..i {
                        self.update(os, base + j as u64 * step, ptr::null_mut());
                    }
                }
                return false;
            }
        }
        true
    }
    pub(crate) fn trim(&self, os: &impl OsMemory) {
        {
            let _reader = self.domain.read();
            for root in &self.roots {
                // SAFETY: page_map_directory blocks remain allocated until exclusive release_all.
                let Some(dir) = (unsafe { root.load(Acquire).as_ref() }) else {
                    continue;
                };
                for slot in dir {
                    let p = slot.load(SeqCst);
                    // SAFETY: qsbr_can_reclaim prevents recycling p while testing its live mapping count.
                    if !p.is_null() && unsafe { (*p).close() } {
                        self.retired.unlink(slot, p)
                    }
                }
            }
        }
        self.drain(os);
    }
    pub(crate) fn drain(&self, os: &impl OsMemory) {
        self.retired.drain(&self.domain, |p| {
            // SAFETY: qsbr_can_reclaim passed and no mappings remain.
            unsafe { Node::free(p, os) }
        });
    }
    /// # Safety
    /// Use the original backing OS after all users have left.
    pub unsafe fn release_all(&mut self, os: &impl OsMemory) {
        for root in &mut self.roots {
            let Some(dir) = NonNull::new(root.swap(ptr::null_mut(), Relaxed)) else {
                continue;
            };
            // SAFETY: exclusive teardown of the directory bounded by page_map_directory.
            unsafe {
                for slot in dir.as_ref() {
                    if let Some(p) = NonNull::new(slot.load(Relaxed)) {
                        Node::free(p, os)
                    }
                }
                if let Some(bytes) = mi_core::align_up(size_of::<Directory>(), os.page_size()) {
                    os.free(dir.cast(), bytes, os.page_size())
                }
            }
        }
        self.retired.drain(&self.domain, |p| {
            // SAFETY: exclusive teardown after qsbr_can_reclaim.
            unsafe { Node::free(p, os) }
        });
    }
}
impl Default for PageMap {
    fn default() -> Self {
        Self::new()
    }
}
