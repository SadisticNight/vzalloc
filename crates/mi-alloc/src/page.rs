//! Intrusive local queues and concurrent remote frees.
use core::{
    mem::size_of,
    ptr::{self, NonNull},
    sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering::*},
};

#[repr(C)]
pub struct FreeBlock {
    pub next: *mut FreeBlock,
}
#[repr(C, align(64))]
pub struct RemoteFreeLine {
    pub xthread_free: AtomicPtr<FreeBlock>,
    // Remote validation must not borrow the owner's mutable capacity.
    published_capacity: AtomicU32,
}
#[derive(Clone, Copy)]
pub(crate) struct PageQueue {
    pub first: *mut Page,
    pub last: *mut Page,
}
impl PageQueue {
    pub const fn empty() -> Self {
        Self {
            first: ptr::null_mut(),
            last: ptr::null_mut(),
        }
    }
    pub unsafe fn push_front(&mut self, p: *mut Page) {
        // SAFETY: owner links a detached Active or Full page.
        unsafe {
            (*p).prev = ptr::null_mut();
            (*p).next = self.first;
            if self.first.is_null() {
                self.last = p
            } else {
                (*self.first).prev = p
            }
            self.first = p
        }
    }
    pub unsafe fn remove(&mut self, p: *mut Page) {
        // SAFETY: owner unlinks a live Active or Full page from its unique queue.
        unsafe {
            let (prev, next) = ((*p).prev, (*p).next);
            if prev.is_null() {
                self.first = next
            } else {
                (*prev).next = next
            }
            if next.is_null() {
                self.last = prev
            } else {
                (*next).prev = prev
            }
            (*p).prev = ptr::null_mut();
            (*p).next = ptr::null_mut();
        }
    }
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PageSpan {
    pub arena_idx: u16,
    pub slice_start: u32,
    pub slice_count: u32,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PageInit {
    pub bin: u8,
    pub span: PageSpan,
    pub owner_tid: usize,
    pub is_zero_init: bool,
    pub is_secure: bool,
    pub secure_level: u8,
    pub has_padding: bool,
    pub keys: [u64; 2],
}

#[repr(C, align(64))]
pub struct Page {
    pub free: *mut FreeBlock,
    pub local_free: *mut FreeBlock,
    pub block_size: usize,
    pub used: u32,
    pub capacity: u32,
    pub reserved: u32,
    pub bin: u8,
    pub retire_expire: u8,
    pub is_full: bool,
    pub is_abandoned: bool,
    pub is_huge: bool,
    pub is_guarded: bool,
    pub is_secure: bool,
    pub secure_level: u8,
    pub has_padding: bool,
    pub free_is_zero: bool,
    pub has_aligned: bool,
    pub arena_idx: u16,
    pub slice_start: u32,
    pub slice_count: u32,
    pub heap_tag: i32,
    pub start: *mut u8,
    pub next: *mut Page,
    pub prev: *mut Page,
    pub next_free_offset: usize,
    pub huge_alloc_bytes: usize,
    pub huge_alloc_align: usize,
    pub guard_ptr: *mut u8,
    pub guard_size: usize,
    pub keys: [u64; 2],
    pub subproc_ptr: *const (),
    pub owner_tid: AtomicUsize,
    pub owner_heap_id: AtomicUsize,
    pub owner_heap_ptr: AtomicPtr<()>,
    pub remote: RemoteFreeLine,
}
struct SyncPage(Page);
// SAFETY: the sentinel is immutable, with zero PageMeta capacity and null free.
unsafe impl Sync for SyncPage {}
static EMPTY_PAGE: SyncPage = SyncPage(Page::empty());
pub const fn empty_page_ptr() -> *mut Page {
    (&raw const EMPTY_PAGE.0).cast_mut()
}

impl Page {
    const fn empty() -> Self {
        Self {
            free: ptr::null_mut(),
            local_free: ptr::null_mut(),
            block_size: 0,
            used: 0,
            capacity: 0,
            reserved: 0,
            bin: 0,
            retire_expire: 0,
            is_full: true,
            is_abandoned: false,
            is_huge: false,
            is_guarded: false,
            is_secure: false,
            secure_level: 0,
            has_padding: false,
            free_is_zero: false,
            has_aligned: false,
            arena_idx: u16::MAX,
            slice_start: 0,
            slice_count: 0,
            heap_tag: 0,
            start: ptr::null_mut(),
            next: ptr::null_mut(),
            prev: ptr::null_mut(),
            next_free_offset: 0,
            huge_alloc_bytes: 0,
            huge_alloc_align: 0,
            guard_ptr: ptr::null_mut(),
            guard_size: 0,
            keys: [0; 2],
            subproc_ptr: ptr::null(),
            owner_tid: AtomicUsize::new(0),
            owner_heap_id: AtomicUsize::new(0),
            owner_heap_ptr: AtomicPtr::new(ptr::null_mut()),
            remote: RemoteFreeLine {
                xthread_free: AtomicPtr::new(ptr::null_mut()),
                published_capacity: AtomicU32::new(0),
            },
        }
    }
    /// # Safety
    /// base must exclusively own a committed, slice-aligned region of bytes bytes.
    pub unsafe fn init_in_place(
        base: NonNull<u8>,
        bytes: usize,
        block_size: usize,
        init: PageInit,
    ) -> Option<NonNull<Self>> {
        if block_size < mi_core::WORD_SIZE || !block_size.is_multiple_of(mi_core::WORD_SIZE) {
            return None;
        }
        let align = if block_size.is_power_of_two() {
            block_size.clamp(64, 4096)
        } else {
            64
        };
        let offset = mi_core::align_up(size_of::<Self>(), align)?;
        let reserved = u32::try_from(bytes.checked_sub(offset)? / block_size).ok()?;
        if reserved == 0 {
            return None;
        }
        let page = base.cast::<Self>();
        // SAFETY: align_up and reserved bound the header and every block in this exclusive span.
        unsafe {
            page.as_ptr().write(Self {
                block_size,
                reserved,
                bin: init.bin,
                is_full: false,
                is_secure: init.secure_level >= 1 || init.is_secure,
                secure_level: init.secure_level,
                has_padding: init.has_padding,
                free_is_zero: init.is_zero_init,
                keys: init.keys,
                owner_tid: AtomicUsize::new(init.owner_tid),
                start: base.as_ptr().add(offset),
                arena_idx: init.span.arena_idx,
                slice_start: init.span.slice_start,
                slice_count: init.span.slice_count,
                ..Self::empty()
            });
            Self::extend_capacity_raw(page.as_ptr(), 64);
        }
        Some(page)
    }
    /// # Safety
    /// base must be an exclusive aligned allocation of bytes bytes with room for the header.
    pub unsafe fn init_huge_in_place(
        base: NonNull<u8>,
        bytes: usize,
        align: usize,
        offset: usize,
        tid: usize,
    ) -> Option<NonNull<Self>> {
        if offset < size_of::<Self>() || offset >= bytes {
            return None;
        }
        let page = base.cast::<Self>();
        // SAFETY: align_up layout from the caller and checked offset keep start in the allocation.
        unsafe {
            page.as_ptr().write(Self {
                start: base.as_ptr().add(offset),
                block_size: bytes - offset,
                capacity: 1,
                reserved: 1,
                used: 1,
                bin: mi_core::BIN_HUGE as u8,
                is_huge: true,
                huge_alloc_bytes: bytes,
                huge_alloc_align: align,
                owner_tid: AtomicUsize::new(tid),
                ..Self::empty()
            })
        }
        Some(page)
    }
    /// # Safety
    /// base must exclusively own the region computed by sample_guarded_layout.
    pub unsafe fn init_guarded_in_place(
        base: NonNull<u8>,
        bytes: usize,
        offset: usize,
        guard: usize,
        size: usize,
        tid: usize,
    ) -> Option<NonNull<Self>> {
        if guard <= offset || guard.checked_add(size)? > bytes {
            return None;
        }
        // SAFETY: sample_guarded_layout and guard bounds keep the data before the protected range.
        unsafe {
            let page = Self::init_huge_in_place(
                base,
                bytes,
                size.max(mi_core::ARENA_SLICE_SIZE),
                offset,
                tid,
            )?;
            let p = page.as_ptr();
            (*p).is_guarded = true;
            (*p).guard_ptr = base.as_ptr().add(guard);
            (*p).guard_size = size;
            (*p).block_size = guard - offset;
            Some(page)
        }
    }
    #[inline(always)]
    fn encode_next(&self, node: *mut FreeBlock, next: *mut FreeBlock) -> *mut FreeBlock {
        if !self.is_secure {
            return next;
        }
        ptr::without_provenance_mut(mi_core::secure_encode_next(
            next.addr() as u64,
            node.addr() as u64,
            self.keys[0],
            self.keys[1],
        ) as usize)
    }
    #[inline(always)]
    fn decode_next(&self, node: *mut FreeBlock, next: *mut FreeBlock) -> *mut FreeBlock {
        if !self.is_secure {
            return next;
        }
        let addr = mi_core::secure_decode_next(
            next.addr() as u64,
            node.addr() as u64,
            self.keys[0],
            self.keys[1],
        ) as usize;
        if addr == 0 {
            ptr::null_mut()
        } else {
            self.start.with_addr(addr).cast()
        }
    }
    pub fn is_ptr_in_bounds(&self, p: *const u8) -> bool {
        // SAFETY: self pins the initialized PageMeta header.
        unsafe { Self::in_bounds_raw(self, p.addr()) }
    }

    /// Returns the usable payload size in bytes for blocks in `page` without forming `&Page`.
    ///
    /// # Safety
    /// `page` must be a live initialized `Page` (only immutable layout fields are read).
    #[inline(always)]
    pub unsafe fn usable_block_size_raw(page: *const Self) -> usize {
        // SAFETY: `has_padding` and `block_size` are immutable after `Page` initialization.
        unsafe {
            if (*page).has_padding {
                mi_core::padding_usable_size((*page).block_size, mi_core::PADDING_CANARY_SIZE)
                    .unwrap_or((*page).block_size)
            } else {
                (*page).block_size
            }
        }
    }

    /// Writes the trailing padding canary for `block` when `(*page).has_padding` is set.
    ///
    /// # Safety
    /// `page` must be a live initialized `Page` and `block` must point to a block of size
    /// `(*page).block_size` owned exclusively by the caller.
    #[inline(always)]
    pub unsafe fn write_canary_raw(page: *const Self, block: *mut u8) {
        // SAFETY: `page` is live and `block` has `(*page).block_size` writable bytes.
        unsafe {
            if !(*page).has_padding {
                return;
            }
            let usable = Self::usable_block_size_raw(page);
            let canary = mi_core::padding_canary_value(
                block.addr() as u64,
                (*page).block_size as u64,
                (*page).keys[0],
                (*page).keys[1],
            );
            block.add(usable).cast::<u64>().write_unaligned(canary);
        }
    }

    /// Verifies the trailing padding canary for `block`, returning `true` if intact or padding is disabled.
    ///
    /// # Safety
    /// `page` must be a live initialized `Page` and `block` must point to a block of size
    /// `(*page).block_size` readable by the caller.
    #[inline(always)]
    pub unsafe fn verify_canary_raw(page: *const Self, block: *const u8) -> bool {
        // SAFETY: `page` is live and `block` has `(*page).block_size` readable bytes.
        unsafe {
            if !(*page).has_padding {
                return true;
            }
            let usable = Self::usable_block_size_raw(page);
            let expected = mi_core::padding_canary_value(
                block.addr() as u64,
                (*page).block_size as u64,
                (*page).keys[0],
                (*page).keys[1],
            );
            let actual = block.add(usable).cast::<u64>().read_unaligned();
            actual == expected
        }
    }

    /// Resolves `addr` (which may be an interior aligned-at pointer when `has_aligned` is set)
    /// to the starting pointer of its enclosing block.
    ///
    /// # Safety
    /// `page` must be a live initialized `Page`.
    pub(crate) unsafe fn block_start_raw(page: *const Self, addr: usize) -> Option<*mut u8> {
        // SAFETY: only immutable layout fields and `published_capacity` are read.
        unsafe {
            if (*page).is_huge {
                return ((*page).start.addr() == addr).then_some((*page).start);
            }
            let capacity = (*page).remote.published_capacity.load(Acquire);
            let start = (*page).start.addr();
            let size = (*page).block_size;
            let end = start.saturating_add((capacity as usize).saturating_mul(size));
            if (*page).has_aligned {
                let base = mi_core::page_block_start(addr, start, end, size)?;
                Some((*page).start.with_addr(base))
            } else if mi_core::secure_ptr_in_page_bounds(
                addr as u64,
                start as u64,
                end as u64,
                size as u64,
            ) {
                Some((*page).start.with_addr(addr))
            } else {
                None
            }
        }
    }

    /// Returns the usable payload size remaining from `addr` to the end of its enclosing block.
    ///
    /// # Safety
    /// `page` must be a live initialized `Page`.
    #[cfg(feature = "std")]
    pub(crate) unsafe fn usable_size_for_ptr_raw(page: *const Self, addr: usize) -> usize {
        // SAFETY: `page` is live per caller contract.
        unsafe {
            let full_usable = Self::usable_block_size_raw(page);
            if !(*page).has_aligned || (*page).is_huge {
                return full_usable;
            }
            let Some(base) = Self::block_start_raw(page, addr) else {
                return 0;
            };
            full_usable.saturating_sub(addr.saturating_sub(base.addr()))
        }
    }

    pub(crate) unsafe fn in_bounds_raw(page: *const Self, addr: usize) -> bool {
        // SAFETY: only immutable layout fields and the published PageMeta capacity
        // are read. A shared reference to the entire page would alias local writes.
        unsafe {
            if (*page).is_huge {
                return addr == (*page).start.addr();
            }
            let capacity = (*page).remote.published_capacity.load(Acquire);
            let start = (*page).start.addr();
            let size = (*page).block_size;
            let end = start.saturating_add((capacity as usize).saturating_mul(size));
            if (*page).has_aligned {
                mi_core::page_block_start(addr, start, end, size).is_some()
            } else {
                mi_core::secure_ptr_in_page_bounds(
                    addr as u64,
                    start as u64,
                    end as u64,
                    size as u64,
                )
            }
        }
    }
    /// # Safety
    /// Only the owner may inspect these live local lists.
    pub unsafe fn is_block_in_free_lists(&self, p: *mut u8) -> bool {
        for mut node in [self.free, self.local_free] {
            for _ in 0..self.capacity {
                if node.is_null() {
                    break;
                }
                if node.cast::<u8>() == p {
                    return true;
                }
                // SAFETY: PageMeta capacity bounds traversal of initialized WORD_SIZE links.
                node = self.decode_next(node, unsafe { (*node).next });
            }
        }
        false
    }

    // Never take &mut Page while a producer can access the atomic remote line.
    #[inline(always)]
    pub(crate) unsafe fn pop_direct(p: *mut Self) -> (*mut u8, bool) {
        // SAFETY: immutable sentinel has null free. PageMeta guarantees used < capacity for a live free head.
        unsafe {
            let node = (*p).free;
            if node.is_null() {
                return (ptr::null_mut(), false);
            }
            let next = (*p).decode_next(node, (*node).next);
            (*p).free = next;
            (*p).used += 1;
            (*p).retire_expire = 0;
            (node.cast(), (*p).free_is_zero)
        }
    }
    #[inline(always)]
    pub(crate) unsafe fn alloc_fast_raw(p: *mut Self) -> *mut u8 {
        // SAFETY: owner's Active page or immutable sentinel.
        unsafe { Self::pop_direct(p).0 }
    }
    #[inline(always)]
    pub(crate) unsafe fn free_local_raw(p: *mut Self, block: *mut u8) {
        let node = block.cast::<FreeBlock>();
        // SAFETY: live WORD_SIZE block is exclusively transferred to its owner's local list.
        unsafe {
            (*node).next = (*p).encode_next(node, (*p).local_free);
            (*p).local_free = node;
            (*p).used -= 1
        }
    }
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn extend_capacity_raw(p: *mut Self, max: u32) -> bool {
        // SAFETY: PageMeta capacity <= reserved and align_up layout bound every initialized link.
        unsafe {
            let count = ((*p).reserved - (*p).capacity).min(max);
            if (*p).is_secure {
                let mut left = count;
                let mut rng =
                    (*p).keys[0] ^ mi_core::sample_mix((*p).keys[1] ^ u64::from((*p).capacity));
                while left != 0 {
                    let mut batch = [ptr::null_mut::<FreeBlock>(); 64];
                    let n = left.min(64) as usize;
                    for node in &mut batch[..n] {
                        *node = (*p).start.add((*p).next_free_offset).cast();
                        (*p).next_free_offset += (*p).block_size;
                    }
                    for i in (1..n).rev() {
                        rng = mi_core::sample_mix(rng);
                        batch.swap(i, mi_core::shuffle_index(rng, i + 1));
                    }
                    for &node in &batch[..n] {
                        (*node).next = (*p).encode_next(node, (*p).free);
                        (*p).free = node;
                    }
                    left -= n as u32;
                }
            } else {
                for _ in 0..count {
                    let node = (*p).start.add((*p).next_free_offset).cast::<FreeBlock>();
                    (*node).next = (*p).encode_next(node, (*p).free);
                    (*p).free = node;
                    (*p).next_free_offset += (*p).block_size;
                }
            }
            (*p).capacity += count;
            if count != 0 {
                (*p).remote.published_capacity.store((*p).capacity, Release);
            }
            count != 0
        }
    }
    // The low bit identifies an armed inbox. Bit 1 pins its lifetime during
    // publication, while other producers can still push to the ordinary list.
    pub(crate) fn arm(&self, inbox: *mut AtomicPtr<FreeBlock>) -> bool {
        self.remote
            .xthread_free
            .compare_exchange(
                ptr::null_mut(),
                inbox.map_addr(|a| a | 1).cast(),
                Release,
                Relaxed,
            )
            .is_ok()
    }
    pub(crate) fn disarm(&self) {
        let list = &self.remote.xthread_free;
        loop {
            let head = list.load(Acquire);
            if head.addr() & 2 != 0 {
                core::hint::spin_loop();
                continue;
            }
            if head.addr() & 1 == 0
                || list
                    .compare_exchange(head, ptr::null_mut(), AcqRel, Acquire)
                    .is_ok()
            {
                return;
            }
        }
    }
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn free_remote_raw(p: *const Self, block: *mut u8) {
        let node = block.cast::<FreeBlock>();
        // SAFETY: live WORD_SIZE block pins the page. Borrow only the atomic line,
        // reading immutable keys separately so the owner can update local fields.
        unsafe {
            let list = &(*p).remote.xthread_free;
            let mut head = list.load(Relaxed);
            loop {
                if head.addr() & 1 != 0 {
                    match list.compare_exchange(
                        head,
                        ptr::without_provenance_mut(2),
                        AcqRel,
                        Acquire,
                    ) {
                        Err(h) => {
                            head = h;
                            continue;
                        }
                        Ok(tagged) => {
                            let inbox =
                                &*tagged.map_addr(|a| a & !1).cast::<AtomicPtr<FreeBlock>>();
                            let mut first = inbox.load(Relaxed);
                            loop {
                                (*node).next = first;
                                match inbox.compare_exchange_weak(first, node, Release, Relaxed) {
                                    Ok(_) => break,
                                    Err(h) => first = h,
                                }
                            }
                            list.fetch_and(!2, Release);
                            return;
                        }
                    }
                }
                let busy = head.addr() & 2;
                let next = head.map_addr(|a| a & !2);
                (*node).next = if (*p).is_secure {
                    let [k0, k1] = (*p).keys;
                    ptr::without_provenance_mut(mi_core::secure_encode_next(
                        next.addr() as u64,
                        node.addr() as u64,
                        k0,
                        k1,
                    ) as usize)
                } else {
                    next
                };
                match list.compare_exchange_weak(
                    head,
                    node.map_addr(|a| a | busy),
                    Release,
                    Relaxed,
                ) {
                    Ok(_) => return,
                    Err(h) => head = h,
                }
            }
        }
    }
    unsafe fn prepend(p: *mut Self, head: *mut FreeBlock) -> u32 {
        if head.is_null() {
            return 0;
        }
        // SAFETY: the detached chain has at most PageMeta capacity WORD_SIZE links.
        unsafe {
            (*p).free_is_zero = false;
            let mut tail = head;
            let mut count = 1;
            loop {
                let next = (*p).decode_next(tail, (*tail).next);
                if next.is_null() {
                    break;
                }
                tail = next;
                count += 1
            }
            (*tail).next = (*p).encode_next(tail, (*p).free);
            (*p).free = head;
            count
        }
    }
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn collect_local_free_raw(p: *mut Self) {
        // SAFETY: only the owner detaches local_free. PageMeta used already excludes these nodes.
        unsafe {
            let head = (*p).local_free;
            (*p).local_free = ptr::null_mut();
            Self::prepend(p, head);
        }
    }
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn collect_xthread_free_raw(p: *mut Self) -> u32 {
        // SAFETY: acquire detaches initialized WORD_SIZE links counted in PageMeta used.
        unsafe {
            let list = &(*p).remote.xthread_free;
            let mut head = list.load(Acquire);
            while !head.is_null() && head.addr() & 3 == 0 {
                match list.compare_exchange_weak(head, ptr::null_mut(), AcqRel, Acquire) {
                    Err(h) => head = h,
                    Ok(chain) => {
                        let count = Self::prepend(p, chain);
                        (*p).used -= count;
                        return count;
                    }
                }
            }
            0
        }
    }
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn collect_free_raw(p: *mut Self) {
        // SAFETY: owner of this Active page exclusively drains both detached chains.
        unsafe {
            Self::collect_local_free_raw(p);
            Self::collect_xthread_free_raw(p);
        }
    }
    /// # Safety
    /// Requires a live PageMeta span and exclusive ownership of the page.
    #[inline(always)]
    pub unsafe fn alloc_fast(&mut self) -> *mut u8 {
        // SAFETY: caller guarantees the PageMeta ownership invariant.
        unsafe { Self::alloc_fast_raw(self) }
    }
    /// # Safety
    /// Requires a live PageMeta span and exclusive ownership of the page.
    #[inline(always)]
    pub unsafe fn alloc_zeroed_fast(&mut self) -> (*mut u8, bool) {
        // SAFETY: caller guarantees the PageMeta ownership invariant.
        unsafe { Self::pop_direct(self) }
    }
    /// # Safety
    /// Requires a live PageMeta span and exclusive transfer of a live block.
    #[inline(always)]
    pub unsafe fn free_local(&mut self, block: *mut u8) {
        // SAFETY: caller guarantees the PageMeta ownership invariant.
        unsafe { Self::free_local_raw(self, block) }
    }
    /// # Safety
    /// Requires a live PageMeta span and exclusive transfer of a live block.
    #[inline(always)]
    pub unsafe fn free_remote(&self, block: *mut u8) {
        // SAFETY: caller guarantees the PageMeta ownership invariant.
        unsafe { Self::free_remote_raw(self, block) }
    }
    /// # Safety
    /// Requires a live PageMeta span and exclusive ownership of the page.
    #[inline(always)]
    pub unsafe fn collect_local_free(&mut self) {
        // SAFETY: caller guarantees the PageMeta ownership invariant.
        unsafe { Self::collect_local_free_raw(self) }
    }
    /// # Safety
    /// Requires a live PageMeta span and exclusive ownership of the page.
    #[inline(always)]
    pub unsafe fn collect_xthread_free(&mut self) -> u32 {
        // SAFETY: caller guarantees the PageMeta ownership invariant.
        unsafe { Self::collect_xthread_free_raw(self) }
    }
    /// # Safety
    /// Requires a live PageMeta span and exclusive ownership of the page.
    #[inline(always)]
    pub unsafe fn collect_free(&mut self) {
        // SAFETY: caller guarantees the PageMeta ownership invariant.
        unsafe { Self::collect_free_raw(self) }
    }
    /// # Safety
    /// Requires a live PageMeta span and exclusive ownership of the page.
    #[inline(always)]
    pub unsafe fn extend_capacity(&mut self, max: u32) -> bool {
        // SAFETY: caller guarantees the PageMeta ownership invariant.
        unsafe { Self::extend_capacity_raw(self, max) }
    }
}
