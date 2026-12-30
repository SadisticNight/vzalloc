//! Quiescent-State-Based Reclamation (`qsbr.h` equivalent) for lock-free metadata reclamation.

use core::sync::atomic::{AtomicU64, Ordering};

const QSBR_SLOTS: usize = 64;
const STRIPES: usize = 16;

#[repr(align(64))]
struct Readers(AtomicU64);

/// RAII guard marking a reader slot active in a [`QsbrDomain`] epoch.
pub struct QsbrGuard<'a> {
    slot: &'a AtomicU64,
}

impl Drop for QsbrGuard<'_> {
    fn drop(&mut self) {
        self.slot.store(0, Ordering::SeqCst);
    }
}

/// Lock-free epoch-based QSBR coordinator backed by `mi_core::qsbr_*` verified logic.
pub struct QsbrDomain {
    global_epoch: AtomicU64,
    readers: [Readers; STRIPES],
    slots: [AtomicU64; QSBR_SLOTS],
}

impl QsbrDomain {
    /// Creates a new [`QsbrDomain`] starting at epoch `1`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            global_epoch: AtomicU64::new(1),
            readers: [const { Readers(AtomicU64::new(0)) }; STRIPES],
            slots: [const { AtomicU64::new(0) }; QSBR_SLOTS],
        }
    }

    /// Enters a QSBR read-side critical section, returning a guard that clears the slot on drop.
    pub fn enter(&self) -> Option<QsbrGuard<'_>> {
        let epoch = self.global_epoch.load(Ordering::SeqCst);
        for slot in &self.slots {
            if slot
                .compare_exchange(0, epoch, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                return Some(QsbrGuard { slot });
            }
        }
        None
    }

    /// Advances the global QSBR epoch monotonically and returns the new epoch.
    pub fn advance_epoch(&self) -> u64 {
        let mut cur = self.global_epoch.load(Ordering::SeqCst);
        loop {
            let next = mi_core::qsbr_epoch_advance(cur);
            match self.global_epoch.compare_exchange_weak(
                cur,
                next,
                Ordering::SeqCst,
                Ordering::Relaxed,
            ) {
                Ok(_) => return next,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Returns whether all active readers have passed `retire_epoch` (`mi_core::qsbr_can_reclaim`).
    #[must_use]
    pub fn can_reclaim(&self, retire_epoch: u64) -> bool {
        if self.readers.iter().any(|r| r.0.load(Ordering::SeqCst) != 0) {
            return false;
        }
        let mut min_active = self.global_epoch.load(Ordering::SeqCst);
        for slot in &self.slots {
            let ep = slot.load(Ordering::SeqCst);
            if ep != 0 && ep < min_active {
                min_active = ep;
            }
        }
        mi_core::qsbr_can_reclaim(retire_epoch, min_active)
    }
}

impl Default for QsbrDomain {
    fn default() -> Self {
        Self::new()
    }
}

use core::{
    ptr::{self, NonNull},
    sync::atomic::{AtomicPtr, AtomicUsize, Ordering::*},
};
use mi_sys::OsMemory;

// Internal readers need bounded entry even when every public epoch slot is occupied.
// SeqCst orders registration and pointer loads against detachment and the grace check.
pub(crate) struct Read<'a>(&'a AtomicU64);
impl Drop for Read<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}
impl QsbrDomain {
    pub(crate) fn read(&self) -> Read<'_> {
        self.read_for(0)
    }
    // A reader stays on the same stripe through Drop. After unlink, a single
    // SeqCst scan suffices: a later entrant must observe the detached slot.
    pub(crate) fn read_for(&self, key: usize) -> Read<'_> {
        let active = &self.readers[key % STRIPES].0;
        active.fetch_add(1, SeqCst);
        Read(active)
    }
}

// One reference per live mapping/page plus in-flight writers. A closed node
// cannot acquire new references. Any participant can finish unlinking it.
#[repr(C)]
pub(crate) struct Node<T> {
    refs: AtomicUsize,
    next: AtomicPtr<Self>,
    pub value: T,
}
impl<T> Node<T> {
    pub fn acquire(&self) -> bool {
        self.refs
            .try_update(AcqRel, Acquire, |n| {
                n.checked_add(1).filter(|v| *v != usize::MAX)
            })
            .is_ok()
    }
    pub fn release(&self) {
        self.refs.fetch_sub(1, Release);
    }
    pub fn close(&self) -> bool {
        self.refs
            .compare_exchange(0, usize::MAX, AcqRel, Acquire)
            .is_ok()
    }
    pub fn allocate(os: &impl OsMemory) -> Option<NonNull<Self>> {
        let bytes = mi_core::align_up(core::mem::size_of::<Self>(), os.page_size())?;
        // SAFETY: align_up covers Node. Only project the initialized atomic
        // prefix until the caller has written the value (zero suffices for tables).
        let node =
            unsafe { os.alloc_aligned(bytes, os.page_size().max(core::mem::align_of::<Self>())) }
                .ok()?
                .ptr
                .cast::<Self>();
        // SAFETY: the private, aligned Node prefix is not visible until publication.
        unsafe { ptr::addr_of_mut!((*node.as_ptr()).refs).write(AtomicUsize::new(1)) };
        Some(node)
    }
    pub unsafe fn free(ptr: NonNull<Self>, os: &impl OsMemory) {
        if let Some(bytes) = mi_core::align_up(core::mem::size_of::<Self>(), os.page_size()) {
            // SAFETY: original align_up layout, exclusively owned after qsbr_can_reclaim or failed publication.
            unsafe {
                os.free(
                    ptr.cast(),
                    bytes,
                    os.page_size().max(core::mem::align_of::<Self>()),
                )
            }
        }
    }
}
pub(crate) struct Retired<T>(AtomicPtr<Node<T>>);
impl<T> Retired<T> {
    pub const fn new() -> Self {
        Self(AtomicPtr::new(ptr::null_mut()))
    }
    pub fn unlink(&self, slot: &AtomicPtr<Node<T>>, p: *mut Node<T>) {
        if slot
            .compare_exchange(p, ptr::null_mut(), SeqCst, SeqCst)
            .is_ok()
        {
            self.push(p)
        }
    }
    fn push(&self, p: *mut Node<T>) {
        let mut head = self.0.load(SeqCst);
        loop {
            // SAFETY: only the unlink winner or detached batch owner writes next before qsbr_can_reclaim.
            unsafe { (*p).next.store(head, Relaxed) }
            match self.0.compare_exchange_weak(head, p, SeqCst, SeqCst) {
                Ok(_) => return,
                Err(h) => head = h,
            }
        }
    }
    pub fn drain(&self, domain: &QsbrDomain, mut free: impl FnMut(NonNull<Node<T>>)) {
        // The empty path does not take exclusive cache-line ownership.
        if self.0.load(Relaxed).is_null() {
            return;
        }
        let mut head = self.0.swap(ptr::null_mut(), SeqCst);
        if head.is_null() {
            return;
        }
        let old = domain.global_epoch.load(SeqCst);
        domain.advance_epoch();
        let ready = domain.can_reclaim(old);
        // Like unlink, a failed batch must pin speculative list heads against
        // address reuse until it finishes publishing the whole batch.
        let _pin = (!ready).then(|| domain.read());
        while let Some(p) = NonNull::new(head) {
            // SAFETY: detached batch is exclusively owned until republished or freed after qsbr_can_reclaim.
            head = unsafe { (*p.as_ptr()).next.load(Relaxed) };
            if ready {
                free(p)
            } else {
                self.push(p.as_ptr())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mi_sys::MockOsMemory;
    #[test]
    fn creator_pins_before_publication() {
        let os = MockOsMemory::new(4096);
        let node = Node::<AtomicU64>::allocate(&os).unwrap();
        // SAFETY: align_up covers this private zero-initialized atomic value.
        unsafe {
            assert!(!node.as_ref().close());
            node.as_ref().release();
            assert!(node.as_ref().close());
            assert!(!node.as_ref().acquire());
            Node::free(node, &os);
        }
        assert_eq!(os.stats().active_regions, 0);
    }
}
