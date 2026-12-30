//! Sampling heap profiler and `pprof` protobuf wire-format exporter
//! (`src/profile/sample-profile.c`, `pprof*.c`).

use core::cell::UnsafeCell;
use core::fmt::Write as _;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const DEPTH: usize = 12;

#[cfg(all(windows, not(miri)))]
#[inline(never)]
fn capture() -> [usize; DEPTH] {
    unsafe extern "system" {
        fn RtlCaptureStackBackTrace(
            skip: u32,
            count: u32,
            frames: *mut *mut core::ffi::c_void,
            hash: *mut u32,
        ) -> u16;
    }
    let mut frames = [core::ptr::null_mut(); DEPTH];
    // SAFETY: DEPTH bounds the OS output array. PCs are opaque addresses, never dereferenced.
    let n = unsafe {
        RtlCaptureStackBackTrace(0, DEPTH as u32, frames.as_mut_ptr(), core::ptr::null_mut())
    };
    let mut out = frames.map(|p| p.addr());
    if n == 0 && out[0] == 0 {
        out[0] = (capture as *const ()).addr();
    }
    out
}

#[cfg(all(
    any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ),
    not(miri),
    not(target_arch = "arm")
))]
#[inline(never)]
fn capture() -> [usize; DEPTH] {
    use core::ffi::c_void;
    type Context = *mut c_void;
    unsafe extern "C" {
        fn _Unwind_Backtrace(cb: extern "C" fn(Context, Context) -> i32, arg: Context) -> i32;
        fn _Unwind_GetIP(ctx: Context) -> usize;
    }
    extern "C" fn frame(ctx: Context, arg: Context) -> i32 {
        // SAFETY: synchronous unwinder passes our exclusive stack buffer and its live context.
        let (frames, index) = unsafe { &mut *arg.cast::<([usize; DEPTH], usize)>() };
        let Some(slot) = frames.get_mut(*index) else {
            return 5;
        };
        // SAFETY: the context is valid for this callback. Only read its instruction address.
        *slot = unsafe { _Unwind_GetIP(ctx) };
        *index += 1;
        0
    }
    let mut data = ([0usize; DEPTH], 0usize);
    // SAFETY: callback retains no reference beyond this synchronous walk.
    unsafe {
        _Unwind_Backtrace(frame, core::ptr::from_mut(&mut data).cast());
    }
    data.0
}

#[cfg(any(
    miri,
    not(any(
        windows,
        all(
            any(
                target_os = "linux",
                target_os = "android",
                target_os = "macos",
                target_os = "ios"
            ),
            not(target_arch = "arm")
        )
    ))
))]
fn capture() -> [usize; DEPTH] {
    [0; DEPTH]
}

/// Maximum number of distinct `(bin, block_size, tag)` sample buckets retained without heap allocation.
pub const MAX_PROFILE_SAMPLES: usize = 256;

/// Aggregated heap profile sample bucket.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileSample {
    pub bin: u16,
    pub block_size: usize,
    pub requested_bytes: usize,
    pub count: u64,
    pub total_bytes: u64,
    pub tag: u64,
    pub frames: [usize; DEPTH],
}

struct ProfilerState {
    samples: [ProfileSample; MAX_PROFILE_SAMPLES],
    len: usize,
    dropped: u64,
    total_samples: u64,
}

impl ProfilerState {
    const fn new() -> Self {
        Self {
            samples: [ProfileSample {
                bin: 0,
                block_size: 0,
                requested_bytes: 0,
                count: 0,
                total_bytes: 0,
                tag: 0,
                frames: [0; DEPTH],
            }; MAX_PROFILE_SAMPLES],
            len: 0,
            dropped: 0,
            total_samples: 0,
        }
    }
}

struct SpinLock<T> {
    held: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: Acquire/Release serializes access and T can move between owners.
unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    const fn new(value: T) -> Self {
        Self {
            held: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    #[inline]
    fn lock(&self) -> LockGuard<'_, T> {
        while self
            .held
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        LockGuard { lock: self }
    }
}

struct LockGuard<'a, T> {
    lock: &'a SpinLock<T>,
}

impl<T> core::ops::Deref for LockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: `self` holds `lock.held` exclusively until `Drop`.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> core::ops::DerefMut for LockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: `self` holds `lock.held` exclusively until `Drop`.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for LockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.held.store(false, Ordering::Release);
    }
}

/// Fixed-memory sampling heap profiler with zero internal heap allocations.
pub struct HeapProfiler {
    sample_period: AtomicU64,
    bytes_accum: AtomicU64,
    state: SpinLock<ProfilerState>,
}

impl Default for HeapProfiler {
    fn default() -> Self {
        Self::new()
    }
}

impl HeapProfiler {
    /// Creates a disabled [`HeapProfiler`] (`sample_period = 0`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            sample_period: AtomicU64::new(0),
            bytes_accum: AtomicU64::new(0),
            state: SpinLock::new(ProfilerState::new()),
        }
    }

    /// Configures the byte sampling period (`0` disables sampling).
    pub fn set_sample_period(&self, period_bytes: u64) {
        self.sample_period.store(period_bytes, Ordering::Release);
    }

    /// Returns the configured byte sampling period.
    #[inline]
    #[must_use]
    pub fn sample_period(&self) -> u64 {
        self.sample_period.load(Ordering::Acquire)
    }

    /// Advances the byte accumulator and records a sample when `sample_period` is reached.
    /// Returns `true` if a sample was recorded.
    #[inline(never)]
    pub fn record_alloc(
        &self,
        bin: usize,
        block_size: usize,
        requested_bytes: usize,
        tag: u64,
    ) -> bool {
        let period = self.sample_period.load(Ordering::Acquire);
        if period == 0 {
            return false;
        }
        let add = (requested_bytes.max(1)) as u64;
        let mut guard = self.state.lock();
        let next_accum = self.bytes_accum.load(Ordering::Relaxed).saturating_add(add);
        let (trigger, rem) = mi_core::profile_sample_should_trigger(next_accum, period);
        self.bytes_accum.store(rem, Ordering::Relaxed);
        if !trigger {
            return false;
        }

        let state = &mut *guard;
        state.total_samples = state.total_samples.saturating_add(1);
        let frames = capture();
        let bin_u16 = bin.min(u16::MAX as usize) as u16;
        for slot in &mut state.samples[..state.len] {
            if slot.bin == bin_u16
                && slot.block_size == block_size
                && slot.tag == tag
                && slot.frames == frames
            {
                slot.count = slot.count.saturating_add(1);
                slot.total_bytes = slot.total_bytes.saturating_add(add);
                return true;
            }
        }
        if state.len < MAX_PROFILE_SAMPLES {
            state.samples[state.len] = ProfileSample {
                bin: bin_u16,
                block_size,
                requested_bytes,
                count: 1,
                total_bytes: add,
                tag,
                frames,
            };
            state.len += 1;
        } else {
            state.dropped = state.dropped.saturating_add(1);
        }
        true
    }

    /// Returns total recorded samples.
    #[must_use]
    pub fn sample_count(&self) -> u64 {
        self.state.lock().total_samples
    }

    /// Returns number of samples dropped due to bucket table capacity.
    #[must_use]
    pub fn dropped_samples(&self) -> u64 {
        self.state.lock().dropped
    }

    /// Clears all collected samples and resets the byte accumulator.
    pub fn reset(&self) {
        let mut guard = self.state.lock();
        self.bytes_accum.store(0, Ordering::Relaxed);
        *guard = ProfilerState::new();
    }

    /// Encodes the collected samples into Google `pprof` (`perftools.profiles.Profile`) protobuf
    /// wire format directly into `out`, returning the number of bytes written.
    pub fn export_pprof(&self, out: &mut [u8]) -> Option<usize> {
        let period = self.sample_period.load(Ordering::Acquire);
        let guard = self.state.lock();
        let state = &*guard;

        let mut w = ProtoWriter::new(out);
        // Field 6: string_table (repeated string)
        const BASE_STRINGS: [&str; 6] = [
            "",
            "alloc_objects",
            "count",
            "alloc_space",
            "bytes",
            "vzalloc_bin",
        ];
        for s in BASE_STRINGS {
            w.write_string(6, s)?;
        }
        for sample in &state.samples[..state.len] {
            let mut label = StackStr::<32>::new();
            let _ = write!(label, "vzalloc::bin_{}", sample.bin);
            w.write_string(6, label.as_str())?;
        }

        // Field 1: sample_type (repeated ValueType { type: 1, unit: 2 })
        w.write_value_type(1, 1, 2)?;
        w.write_value_type(1, 3, 4)?;

        // Field 2: sample (repeated Sample)
        for (idx, sample) in state.samples[..state.len].iter().enumerate() {
            let id = (idx + 1) as u64;
            let depth = sample.frames.iter().take_while(|pc| **pc != 0).count();
            let ids = (0..depth).map(|index| frame_id(idx, index));
            let payload_len = tag_len(1, 0)
                + mi_core::pprof_varint_len(id)
                + ids
                    .clone()
                    .map(|v| tag_len(1, 0) + mi_core::pprof_varint_len(v))
                    .sum::<usize>()
                + tag_len(2, 0)
                + mi_core::pprof_varint_len(sample.count)
                + tag_len(2, 0)
                + mi_core::pprof_varint_len(sample.total_bytes);
            w.write_tag(2, 2)?;
            w.write_varint(payload_len as u64)?;
            w.write_varint_field(1, id)?;
            for location in ids {
                w.write_varint_field(1, location)?;
            }
            w.write_varint_field(2, sample.count)?;
            w.write_varint_field(2, sample.total_bytes)?;
        }

        // Field 4: location (repeated Location { id, address, line: Line { function_id, line } })
        for (idx, sample) in state.samples[..state.len].iter().enumerate() {
            let id = (idx + 1) as u64;
            for (index, &pc) in sample.frames.iter().take_while(|pc| **pc != 0).enumerate() {
                let location = frame_id(idx, index);
                let len = tag_len(1, 0)
                    + mi_core::pprof_varint_len(location)
                    + tag_len(3, 0)
                    + mi_core::pprof_varint_len(pc as u64);
                w.write_tag(4, 2)?;
                w.write_varint(len as u64)?;
                w.write_varint_field(1, location)?;
                w.write_varint_field(3, pc as u64)?;
            }
            let line_len = tag_len(1, 0)
                + mi_core::pprof_varint_len(id)
                + tag_len(2, 0)
                + mi_core::pprof_varint_len(sample.bin as u64);
            let loc_len = tag_len(1, 0)
                + mi_core::pprof_varint_len(id)
                + tag_len(3, 0)
                + mi_core::pprof_varint_len(0)
                + tag_len(4, 2)
                + mi_core::pprof_varint_len(line_len as u64)
                + line_len;
            w.write_tag(4, 2)?;
            w.write_varint(loc_len as u64)?;
            w.write_varint_field(1, id)?;
            w.write_varint_field(3, 0)?;
            w.write_tag(4, 2)?;
            w.write_varint(line_len as u64)?;
            w.write_varint_field(1, id)?;
            w.write_varint_field(2, sample.bin as u64)?;
        }

        // Field 5: function (repeated Function { id, name, system_name })
        for idx in 0..state.len {
            let id = (idx + 1) as u64;
            let name_idx = (BASE_STRINGS.len() + idx) as u64;
            let fn_len = tag_len(1, 0)
                + mi_core::pprof_varint_len(id)
                + tag_len(2, 0)
                + mi_core::pprof_varint_len(name_idx)
                + tag_len(3, 0)
                + mi_core::pprof_varint_len(5);
            w.write_tag(5, 2)?;
            w.write_varint(fn_len as u64)?;
            w.write_varint_field(1, id)?;
            w.write_varint_field(2, name_idx)?;
            w.write_varint_field(3, 5)?;
        }

        // Field 11: period_type (ValueType { type: 3 ("alloc_space"), unit: 4 ("bytes") })
        w.write_value_type(11, 3, 4)?;
        // Field 12: period (int64)
        w.write_varint_field(12, period)?;

        Some(w.pos)
    }

    /// Exports `pprof` protobuf bytes into a freshly allocated `Vec<u8>`.
    #[cfg(feature = "std")]
    #[must_use]
    pub fn export_pprof_vec(&self) -> std::vec::Vec<u8> {
        let mut buf = std::vec![0u8; 128 * 1024];
        if let Some(len) = self.export_pprof(&mut buf) {
            buf.truncate(len);
            buf
        } else {
            std::vec::Vec::new()
        }
    }
}

#[inline]
fn tag_len(field_number: u32, wire_type: u32) -> usize {
    mi_core::pprof_varint_len(((field_number << 3) | wire_type) as u64)
}

struct ProtoWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> ProtoWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn write_byte(&mut self, b: u8) -> Option<()> {
        let slot = self.buf.get_mut(self.pos)?;
        *slot = b;
        self.pos += 1;
        Some(())
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Option<()> {
        let end = self.pos.checked_add(bytes.len())?;
        let dst = self.buf.get_mut(self.pos..end)?;
        dst.copy_from_slice(bytes);
        self.pos = end;
        Some(())
    }

    fn write_varint(&mut self, mut val: u64) -> Option<()> {
        loop {
            let low = (val & 0x7F) as u8;
            val >>= 7;
            if val == 0 {
                return self.write_byte(low);
            }
            self.write_byte(low | 0x80)?;
        }
    }

    fn write_tag(&mut self, field_number: u32, wire_type: u32) -> Option<()> {
        self.write_varint(((field_number << 3) | wire_type) as u64)
    }

    fn write_varint_field(&mut self, field_number: u32, val: u64) -> Option<()> {
        self.write_tag(field_number, 0)?;
        self.write_varint(val)
    }

    fn write_string(&mut self, field_number: u32, s: &str) -> Option<()> {
        self.write_tag(field_number, 2)?;
        self.write_varint(s.len() as u64)?;
        self.write_bytes(s.as_bytes())
    }

    fn write_value_type(&mut self, field_number: u32, type_idx: u64, unit_idx: u64) -> Option<()> {
        let len = tag_len(1, 0)
            + mi_core::pprof_varint_len(type_idx)
            + tag_len(2, 0)
            + mi_core::pprof_varint_len(unit_idx);
        self.write_tag(field_number, 2)?;
        self.write_varint(len as u64)?;
        self.write_varint_field(1, type_idx)?;
        self.write_varint_field(2, unit_idx)
    }
}

struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> core::fmt::Write for StackStr<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let avail = N.saturating_sub(self.len);
        let take = bytes.len().min(avail);
        self.buf[self.len..self.len + take].copy_from_slice(&bytes[..take]);
        self.len += take;
        Ok(())
    }
}

fn frame_id(bucket: usize, index: usize) -> u64 {
    (MAX_PROFILE_SAMPLES + 1 + bucket * DEPTH + index) as u64
}

#[cfg(all(
    test,
    not(miri),
    any(
        windows,
        all(
            any(
                target_os = "linux",
                target_os = "android",
                target_os = "macos",
                target_os = "ios"
            ),
            not(target_arch = "arm")
        )
    )
))]
#[test]
fn stack_locations_are_exported() {
    let profiler = HeapProfiler::new();
    profiler.set_sample_period(1);
    assert!(profiler.record_alloc(1, 8, 8, 1));
    let frames = profiler.state.lock().samples[0].frames;
    let ip = frames
        .iter()
        .copied()
        .find(|&addr| addr != 0)
        .expect("captured stack frame");
    let mut out = [0; 2048];
    let len = profiler.export_pprof(&mut out).unwrap();
    let mut buf = [0; 16];
    let mut writer = ProtoWriter::new(&mut buf);
    writer.write_varint_field(3, ip as u64).unwrap();
    let n = writer.pos;
    assert!(out[..len].windows(n).any(|w| w == &buf[..n]));
}
