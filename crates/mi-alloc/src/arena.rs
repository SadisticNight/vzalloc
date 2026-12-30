//! Each used word arbitrates both allocation and decommit. A range never spans words.
use core::{
    mem::size_of,
    ptr::NonNull,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering::*},
};
use mi_core::{
    ARENA_MAX_SLICES, ARENA_SLICE_SIZE, BIN_COUNT, BITMAP_CHUNK_BITS, BITMAP_CHUNK_FIELDS,
};
use mi_sys::OsMemory;

pub const DEFAULT_ARENA_SLICES: usize = 512;

#[repr(C)]
struct Field {
    used: AtomicU64,
    committed: AtomicU64,
    purge: AtomicU64,
    reset_dirty: AtomicU64,
    // Metadata stays outside the slices, even when their pages are decommitted.
    deadlines: [AtomicU64; 64],
    abandoned: [AtomicU64; BIN_COUNT],
}

#[repr(C, align(64))]
pub struct Arena {
    base: NonNull<u8>,
    size_bytes: usize,
    slice_count: usize,
    fields: NonNull<Field>,
    metadata_bytes: usize,
    id: usize,
    exclusive: bool,
    is_external: bool,
    committed: AtomicUsize,
    expire: AtomicU64,
    available: AtomicU64,
    abandoned_chunks: [AtomicU64; BIN_COUNT],
}

impl Arena {
    /// # Safety
    /// Keep the backing OS alive and use the same backend through release.
    #[cold]
    #[inline(never)]
    pub unsafe fn new<M: OsMemory>(os: &M, slice_count: usize, commit_eager: bool) -> Option<Self> {
        if !mi_core::bitmap_range_valid(0, slice_count, ARENA_MAX_SLICES) {
            return None;
        }
        let chunks = slice_count.div_ceil(BITMAP_CHUNK_BITS);
        let available = mi_core::bitmap_contiguous_mask(0, chunks as u32)?;
        let bytes = mi_core::checked_mul_bytes(slice_count, ARENA_SLICE_SIZE)?;
        let meta = mi_core::align_up(
            mi_core::checked_mul_bytes(slice_count.div_ceil(64), size_of::<Field>())?,
            os.page_size(),
        )?;
        // SAFETY: checked_mul_bytes bounds this slice-aligned reservation.
        let info = unsafe { os.reserve_aligned(bytes, ARENA_SLICE_SIZE, commit_eager) }.ok()?;
        // SAFETY: align_up covers every Field and alloc_aligned zeroes the atomics.
        let Ok(bm) = (unsafe { os.alloc_aligned(meta, os.page_size()) }) else {
            // SAFETY: unpublished reservation from checked_mul_bytes above.
            unsafe { os.free(info.ptr, info.size, ARENA_SLICE_SIZE) };
            return None;
        };
        let arena = Self {
            base: info.ptr,
            size_bytes: info.size,
            slice_count,
            fields: bm.ptr.cast(),
            metadata_bytes: bm.size,
            id: 0,
            exclusive: false,
            is_external: false,
            committed: AtomicUsize::new(if commit_eager { slice_count } else { 0 }),
            expire: AtomicU64::new(0),
            available: AtomicU64::new(available),
            abandoned_chunks: [const { AtomicU64::new(0) }; BIN_COUNT],
        };
        if commit_eager {
            for f in arena.fields() {
                f.committed.store(u64::MAX, Relaxed)
            }
        }
        Some(arena)
    }

    /// Creates an [`Arena`] backed by caller-donated or externally reserved memory.
    ///
    /// # Safety
    /// `base` must be aligned to `ARENA_SLICE_SIZE` and remain exclusively valid for
    /// at least `size_bytes` until [`Arena::release`] is called.
    #[cold]
    #[inline(never)]
    pub unsafe fn from_external<M: OsMemory>(
        os: &M,
        base: NonNull<u8>,
        size_bytes: usize,
        is_committed: bool,
        is_zero: bool,
        exclusive: bool,
        id: usize,
    ) -> Option<Self> {
        if !base.as_ptr().addr().is_multiple_of(ARENA_SLICE_SIZE)
            || size_bytes < ARENA_SLICE_SIZE
        {
            return None;
        }
        let slice_count = (size_bytes / ARENA_SLICE_SIZE).min(ARENA_MAX_SLICES);
        if !mi_core::bitmap_range_valid(0, slice_count, ARENA_MAX_SLICES) {
            return None;
        }
        let aligned_bytes = mi_core::checked_mul_bytes(slice_count, ARENA_SLICE_SIZE)?;
        let chunks = slice_count.div_ceil(BITMAP_CHUNK_BITS);
        let available = mi_core::bitmap_contiguous_mask(0, chunks as u32)?;
        let meta = mi_core::align_up(
            mi_core::checked_mul_bytes(slice_count.div_ceil(64), size_of::<Field>())?,
            os.page_size(),
        )?;
        // SAFETY: `meta` is page-aligned and covers `slice_count.div_ceil(64)` zero-initialized `Field`s.
        let bm = unsafe { os.alloc_aligned(meta, os.page_size()) }.ok()?;
        let arena = Self {
            base,
            size_bytes: aligned_bytes,
            slice_count,
            fields: bm.ptr.cast(),
            metadata_bytes: bm.size,
            id,
            exclusive,
            is_external: true,
            committed: AtomicUsize::new(if is_committed { slice_count } else { 0 }),
            expire: AtomicU64::new(0),
            available: AtomicU64::new(available),
            abandoned_chunks: [const { AtomicU64::new(0) }; BIN_COUNT],
        };
        for f in arena.fields() {
            if is_committed {
                f.committed.store(u64::MAX, Relaxed);
                if !is_zero {
                    f.reset_dirty.store(u64::MAX, Relaxed);
                }
            }
        }
        Some(arena)
    }

    #[must_use]
    pub fn id(&self) -> usize {
        self.id
    }

    #[must_use]
    pub fn is_exclusive(&self) -> bool {
        self.exclusive
    }

    #[must_use]
    pub fn is_external(&self) -> bool {
        self.is_external
    }

    #[must_use]
    pub fn base(&self) -> NonNull<u8> {
        self.base
    }

    #[must_use]
    pub fn size_bytes(&self) -> usize {
        self.size_bytes
    }

    pub(crate) fn visit_abandoned_slices(&self, bin: usize, mut visitor: impl FnMut(NonNull<u8>)) {
        let mut candidates = self.abandoned_chunks[bin].load(Acquire);
        while candidates != 0 {
            let chunk = candidates.trailing_zeros() as usize;
            let Some(bit) = mi_core::slice_bit_mask(chunk as u32) else {
                break;
            };
            candidates &= !bit;
            let Some(fields) = self.fields().chunks(BITMAP_CHUNK_FIELDS).nth(chunk) else {
                continue;
            };
            for (offset, f) in fields.iter().enumerate() {
                let mut pending = f.abandoned[bin].load(Acquire);
                while pending != 0 {
                    let pos = pending.trailing_zeros() as usize;
                    pending &= pending - 1;
                    if let Some(start) = mi_core::bitmap_slice_from_parts(chunk, offset, pos) {
                        if let Some(ptr) = self.at(start) {
                            visitor(ptr);
                        }
                    }
                }
            }
        }
    }
    fn fields(&self) -> &[Field] {
        // SAFETY: checked_mul_bytes in new covers exactly this many zero-initialized fields.
        unsafe { core::slice::from_raw_parts(self.fields.as_ptr(), self.slice_count.div_ceil(64)) }
    }
    // Clear only after an apparently full scan. The second scan pairs with
    // every unlock's Release OR, even when the summary bit was already set.
    fn refresh(summary: &AtomicU64, bit: u64, present: impl Fn() -> bool) {
        if !present() {
            summary.fetch_and(!bit, AcqRel);
            if present() {
                summary.fetch_or(bit, Release);
            }
        }
    }

    fn unlock(&self, f: &Field, index: usize, mask: u64) {
        f.used.fetch_and(!mask, Release);
        let chunk = index / BITMAP_CHUNK_FIELDS;
        self.available
            .fetch_or(mi_core::slice_bit_mask(chunk as u32).unwrap_or(0), Release);
    }

    pub(crate) fn abandon(&self, start: usize, bin: usize) {
        let index = start / 64;
        let chunk = index / BITMAP_CHUNK_FIELDS;
        let mask = mi_core::slice_bit_mask((start % 64) as u32).unwrap_or(0);
        self.fields()[index].abandoned[bin].fetch_or(mask, Release);
        self.abandoned_chunks[bin]
            .fetch_or(mi_core::slice_bit_mask(chunk as u32).unwrap_or(0), Release);
    }

    // Claim just one start slice. No link in a possibly recycled page is read.
    // If a bit is reused before our RMW, Acquire claims the new publication.
    pub(crate) fn reclaim_if(
        &self,
        bin: usize,
        mut pred: impl FnMut(NonNull<u8>) -> bool,
    ) -> Option<NonNull<u8>> {
        let summary = &self.abandoned_chunks[bin];
        let mut candidates = summary.load(Acquire);
        while candidates != 0 {
            let chunk = candidates.trailing_zeros() as usize;
            let bit = mi_core::slice_bit_mask(chunk as u32).unwrap_or(0);
            candidates &= !bit;
            let fields = self.fields().chunks(BITMAP_CHUNK_FIELDS).nth(chunk)?;
            for (offset, f) in fields.iter().enumerate() {
                let word = &f.abandoned[bin];
                let mut pending = word.load(Acquire);
                while pending != 0 {
                    let pos = pending.trailing_zeros() as usize;
                    let mask = mi_core::slice_bit_mask(pos as u32).unwrap_or(0);
                    let start = mi_core::bitmap_slice_from_parts(chunk, offset, pos)?;
                    let ptr = self.at(start)?;
                    if !pred(ptr) {
                        pending &= !mask;
                        continue;
                    }
                    let old = word.fetch_and(!mask, AcqRel);
                    if old & mask != 0 {
                        if old == mask {
                            Self::refresh(summary, bit, || {
                                fields.iter().any(|f| f.abandoned[bin].load(Acquire) != 0)
                            });
                        }
                        return Some(ptr);
                    }
                    pending = old;
                }
            }
            Self::refresh(summary, bit, || {
                fields.iter().any(|f| f.abandoned[bin].load(Acquire) != 0)
            });
        }
        None
    }

    fn at(&self, start: usize) -> Option<NonNull<u8>> {
        let offset = mi_core::checked_mul_bytes(start, ARENA_SLICE_SIZE)?;
        if offset >= self.size_bytes {
            return None;
        }
        // SAFETY: checked_mul_bytes and the reservation bound keep this pointer in the arena.
        Some(unsafe { self.base.add(offset) })
    }
    #[cold]
    #[inline(never)]
    pub fn alloc_slices<M: OsMemory>(
        &self,
        os: &M,
        count: usize,
    ) -> Option<(usize, NonNull<u8>, bool)> {
        self.claim(os, count, None)
    }
    pub(crate) fn claim<M: OsMemory>(
        &self,
        os: &M,
        count: usize,
        stats: Option<&crate::stats::AtomicStatCounter>,
    ) -> Option<(usize, NonNull<u8>, bool)> {
        let bytes = mi_core::checked_mul_bytes(count, ARENA_SLICE_SIZE)?;
        let low = mi_core::bitmap_contiguous_mask(0, u32::try_from(count).ok()?)?;
        let mut candidates = self.available.load(Acquire);
        while candidates != 0 {
            let chunk = candidates.trailing_zeros() as usize;
            let chunk_bit = mi_core::slice_bit_mask(chunk as u32).unwrap_or(0);
            candidates &= !chunk_bit;
            let fields = self.fields().chunks(BITMAP_CHUNK_FIELDS).nth(chunk)?;
            let refresh = || {
                Self::refresh(&self.available, chunk_bit, || {
                    fields.iter().any(|f| f.used.load(Acquire) != u64::MAX)
                })
            };
            for (offset, f) in fields.iter().enumerate() {
                let i = chunk * BITMAP_CHUNK_FIELDS + offset;
                let mut used = f.used.load(Relaxed);
                loop {
                    let mut free = !used;
                    let bit = loop {
                        if free == 0 {
                            break None;
                        }
                        let bit = free.trailing_zeros();
                        if (free >> bit) & low == low {
                            break Some(bit);
                        }
                        free &= free - 1;
                    };
                    let Some(bit) = bit else { break };
                    let start = mi_core::bitmap_slice_from_parts(chunk, offset, bit as usize)?;
                    if !mi_core::bitmap_range_valid(start, count, self.slice_count) {
                        break;
                    }
                    let mask = mi_core::bitmap_contiguous_mask(bit, count as u32)?;
                    let ptr = self.at(start)?;
                    if let Err(actual) =
                        f.used
                            .compare_exchange_weak(used, used | mask, AcqRel, Relaxed)
                    {
                        used = actual;
                        continue;
                    }
                    let missing = mask & !f.committed.load(Relaxed);
                    if missing != 0 {
                        // SAFETY: bitmap_range_valid and the used CAS exclude every allocator and purger.
                        if unsafe { os.recommit(ptr, bytes) }.is_err() {
                            self.unlock(f, i, mask);
                            return None;
                        }
                        if let Some(c) = stats {
                            c.increase((missing.count_ones() as usize * ARENA_SLICE_SIZE) as i64);
                        }
                        f.committed.fetch_or(mask, Relaxed);
                        self.committed
                            .fetch_add(missing.count_ones() as usize, Relaxed);
                    }
                    let dirty = (f.purge.fetch_and(!mask, Relaxed)
                        | f.reset_dirty.fetch_and(!mask, Relaxed))
                        & mask;
                    if used | mask == u64::MAX {
                        refresh();
                    }
                    return Some((start, ptr, dirty == 0));
                }
            }
            refresh();
        }
        None
    }
    pub fn free_slices_range(&self, start: usize, count: usize, now: u64, delay: u64) {
        if !mi_core::bitmap_range_valid(start, count, self.slice_count) {
            return;
        }
        let Some(mask) = mi_core::bitmap_contiguous_mask((start % 64) as u32, count as u32) else {
            return;
        };
        let f = &self.fields()[start / 64];
        let deadline = mi_core::purge_expire_at(now, delay).max(1);
        for slot in &f.deadlines[start % 64..start % 64 + count] {
            slot.store(deadline, Relaxed);
        }
        f.purge.fetch_or(mask, Relaxed);
        self.unlock(f, start / 64, mask);
        self.schedule(deadline);
    }
    fn schedule(&self, deadline: u64) {
        let _ = self.expire.try_update(Release, Relaxed, |old| {
            Some(mi_core::earlier_deadline(old, deadline))
        });
    }
    #[cold]
    #[inline(never)]
    pub fn try_purge<M: OsMemory>(&self, os: &M, now: u64, force: bool) -> usize {
        self.purge_with(os, now, force, true)
    }
    pub(crate) fn purge_with<M: OsMemory>(
        &self,
        os: &M,
        now: u64,
        force: bool,
        decommit: bool,
    ) -> usize {
        if self.is_external {
            return 0;
        }
        let deadline = self.expire.load(Acquire);
        if deadline == 0 || (!force && !mi_core::should_purge(now, deadline)) {
            return 0;
        }
        if self
            .expire
            .compare_exchange(deadline, 0, AcqRel, Relaxed)
            .is_err()
        {
            return 0;
        }
        let mut total = 0;
        for (i, f) in self.fields().iter().enumerate() {
            let mut used = f.used.load(Acquire);
            let claimed = loop {
                let pending = f.purge.load(Relaxed) & !used;
                if pending == 0 {
                    break 0;
                }
                match f
                    .used
                    .compare_exchange_weak(used, used | pending, AcqRel, Relaxed)
                {
                    Ok(_) => break pending,
                    Err(next) => used = next,
                }
            };
            if claimed == 0 {
                continue;
            }
            // Revalidate both membership and deadlines under the same ownership
            // as decommit. A slice could have been reused between load and CAS.
            let mut pending = f.purge.load(Acquire) & claimed;
            let mut due = 0u64;
            let mut next = 0;
            while pending != 0 {
                let pos = pending.trailing_zeros() as usize;
                pending &= pending - 1;
                let at = f.deadlines[pos].load(Relaxed);
                if force || mi_core::should_purge(now, at) {
                    due |= mi_core::slice_bit_mask(pos as u32).unwrap_or(0);
                } else {
                    next = mi_core::earlier_deadline(next, at)
                }
            }
            while due != 0 {
                let bit = due.trailing_zeros();
                let run = (due >> bit).trailing_ones();
                let Some(mask) = mi_core::bitmap_contiguous_mask(bit, run) else {
                    break;
                };
                let Some(ptr) = self.at(i * 64 + bit as usize) else {
                    break;
                };
                let Some(bytes) = mi_core::checked_mul_bytes(run as usize, ARENA_SLICE_SIZE) else {
                    break;
                };
                // SAFETY: bitmap_contiguous_mask selects exclusively claimed, previously freed slices.
                if unsafe {
                    if decommit {
                        os.decommit(ptr, bytes)
                    } else {
                        os.reset(ptr, bytes)
                    }
                }
                .is_err()
                {
                    break;
                }
                if decommit {
                    f.committed.fetch_and(!mask, Relaxed);
                    self.committed.fetch_sub(run as usize, Relaxed);
                } else {
                    f.reset_dirty.fetch_or(mask, Relaxed);
                }
                f.purge.fetch_and(!mask, Relaxed);
                due &= !mask;
                total += bytes;
            }
            self.unlock(f, i, claimed);
            if due != 0 {
                self.schedule(deadline)
            }
            if next != 0 {
                self.schedule(next)
            }
        }
        total
    }
    pub fn free_slices(&self) -> usize {
        self.slice_count
            - self
                .fields()
                .iter()
                .map(|f| f.used.load(Acquire).count_ones() as usize)
                .sum::<usize>()
    }
    pub fn committed_bytes(&self) -> usize {
        self.committed.load(Relaxed) * ARENA_SLICE_SIZE
    }
    /// # Safety
    /// All outstanding allocations and readers must be gone.
    pub unsafe fn release<M: OsMemory>(self, os: &M) {
        // SAFETY: both regions retain their original checked_mul_bytes layouts and exclusive ownership.
        unsafe {
            os.free(self.fields.cast(), self.metadata_bytes, os.page_size());
            if !self.is_external {
                os.free(self.base, self.size_bytes, ARENA_SLICE_SIZE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mi_sys::MockOsMemory;

    #[test]
    fn summary_reopens_a_full_chunk() {
        let os = MockOsMemory::new(4096);
        // SAFETY: bitmap_range_valid covers two complete chunks.
        let arena = unsafe { Arena::new(&os, 1024, false) }.unwrap();
        for i in 0..16 {
            assert_eq!(arena.alloc_slices(&os, 64).unwrap().0, i * 64);
            if i == 7 {
                assert_eq!(arena.available.load(Acquire), 2)
            }
        }
        assert_eq!(arena.available.load(Acquire), 0);
        arena.free_slices_range(448, 64, 1, 10);
        assert_eq!(arena.available.load(Acquire), 1);
        assert_eq!(arena.alloc_slices(&os, 64).unwrap().0, 448);
        assert_eq!(arena.available.load(Acquire), 0);
        // SAFETY: no pointer from any bitmap_range_valid claim is retained.
        unsafe { arena.release(&os) }
    }
}
