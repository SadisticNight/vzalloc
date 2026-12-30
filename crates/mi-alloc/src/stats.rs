//! Detailed per-bin and subproc-wide statistics (`src/util/stats.c`, `mimalloc-stats.h`).

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicI64, Ordering};

use mi_core::BIN_HUGE;

/// Snapshot of a signed counter tracking `total`, `peak`, and `current` (`mi_stat_counter_t`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct StatCounter {
    pub total: i64,
    pub peak: i64,
    pub current: i64,
}

impl StatCounter {
    /// Adds `amount` (positive or negative) using verified saturating arithmetic.
    #[inline]
    pub fn add(&mut self, amount: i64) {
        let (c, p, t) = mi_core::stat_counter_add(self.current, self.peak, self.total, amount);
        self.current = c;
        self.peak = p;
        self.total = t;
    }

    /// Merges another [`StatCounter`] snapshot into `self`.
    #[inline]
    pub fn merge(&mut self, other: &Self) {
        self.total = self.total.saturating_add(other.total);
        self.current = self.current.saturating_add(other.current);
        if other.peak > self.peak {
            self.peak = other.peak;
        }
        if self.current > self.peak {
            self.peak = self.current;
        }
    }
}

/// Snapshot of a monotonic count-only statistic (`mi_stat_count_t`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct StatCount {
    pub total: i64,
}

impl StatCount {
    /// Merges another [`StatCount`] into `self`.
    #[inline]
    pub fn merge(&mut self, other: &Self) {
        self.total = self.total.saturating_add(other.total);
    }
}

/// Lock-free atomic stat counter (`total`, `peak`, `current`).
pub struct AtomicStatCounter {
    total: AtomicI64,
    peak: AtomicI64,
    current: AtomicI64,
}

impl AtomicStatCounter {
    /// Creates a zero-initialized [`AtomicStatCounter`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            total: AtomicI64::new(0),
            peak: AtomicI64::new(0),
            current: AtomicI64::new(0),
        }
    }

    /// Increases the counter by `amount` (`>= 0`), updating `peak` and `total`.
    #[inline]
    pub fn increase(&self, amount: i64) {
        if amount == 0 {
            return;
        }
        let prev = self.current.fetch_add(amount, Ordering::Relaxed);
        let next = prev.saturating_add(amount);
        self.peak.fetch_max(next, Ordering::Relaxed);
        if amount > 0 {
            self.total.fetch_add(amount, Ordering::Relaxed);
        }
    }

    /// Decreases `current` by `amount` without reducing `total` or `peak`.
    #[inline]
    pub fn decrease(&self, amount: i64) {
        if amount == 0 {
            return;
        }
        self.current.fetch_sub(amount, Ordering::Relaxed);
    }

    pub(crate) fn publish(&self, delta: StatCounter) {
        if delta.total == 0 && delta.current == 0 {
            return;
        }
        let base = self.current.fetch_add(delta.current, Ordering::Relaxed);
        self.total.fetch_add(delta.total, Ordering::Relaxed);
        self.peak
            .fetch_max(base.saturating_add(delta.peak), Ordering::Relaxed);
    }

    /// Returns a point-in-time [`StatCounter`] snapshot.
    #[must_use]
    pub fn snapshot(&self) -> StatCounter {
        let current = self.current.load(Ordering::Relaxed);
        let peak = self.peak.load(Ordering::Relaxed).max(current);
        let total = self.total.load(Ordering::Relaxed);
        StatCounter {
            total,
            peak,
            current,
        }
    }

    /// Start an interval without losing live allocations that may be freed later.
    fn restart(&self) {
        self.total.store(0, Ordering::Relaxed);
        self.peak.store(0, Ordering::Relaxed);
        self.peak
            .fetch_max(self.current.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    /// Resets `total`, `peak`, and `current` to zero.
    pub fn reset(&self) {
        self.total.store(0, Ordering::Relaxed);
        self.peak.store(0, Ordering::Relaxed);
        self.current.store(0, Ordering::Relaxed);
    }
}

impl Default for AtomicStatCounter {
    fn default() -> Self {
        Self::new()
    }
}

/// Complete allocator statistics snapshot mirroring `mi_stats_t`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MiStats {
    pub pages: StatCounter,
    pub reserved: StatCounter,
    pub committed: StatCounter,
    pub purged: StatCount,
    pub arenas: StatCounter,
    pub malloc_normal: StatCounter,
    pub malloc_huge: StatCounter,
    pub malloc_requested: StatCounter,
    pub malloc_bins: [StatCounter; BIN_HUGE + 1],
    pub threads: StatCounter,
    pub pages_abandoned: StatCounter,
    pub pages_reclaimed: StatCount,
    pub guarded_allocs: StatCount,
}

impl Default for MiStats {
    fn default() -> Self {
        Self::new()
    }
}

impl MiStats {
    /// Creates a zero-initialized [`MiStats`] snapshot.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pages: StatCounter {
                total: 0,
                peak: 0,
                current: 0,
            },
            reserved: StatCounter {
                total: 0,
                peak: 0,
                current: 0,
            },
            committed: StatCounter {
                total: 0,
                peak: 0,
                current: 0,
            },
            purged: StatCount { total: 0 },
            arenas: StatCounter {
                total: 0,
                peak: 0,
                current: 0,
            },
            malloc_normal: StatCounter {
                total: 0,
                peak: 0,
                current: 0,
            },
            malloc_huge: StatCounter {
                total: 0,
                peak: 0,
                current: 0,
            },
            malloc_requested: StatCounter {
                total: 0,
                peak: 0,
                current: 0,
            },
            malloc_bins: [StatCounter {
                total: 0,
                peak: 0,
                current: 0,
            }; BIN_HUGE + 1],
            threads: StatCounter {
                total: 0,
                peak: 0,
                current: 0,
            },
            pages_abandoned: StatCounter {
                total: 0,
                peak: 0,
                current: 0,
            },
            pages_reclaimed: StatCount { total: 0 },
            guarded_allocs: StatCount { total: 0 },
        }
    }

    /// Merges `other` into `self`.
    pub fn merge(&mut self, other: &Self) {
        self.pages.merge(&other.pages);
        self.reserved.merge(&other.reserved);
        self.committed.merge(&other.committed);
        self.purged.merge(&other.purged);
        self.arenas.merge(&other.arenas);
        self.malloc_normal.merge(&other.malloc_normal);
        self.malloc_huge.merge(&other.malloc_huge);
        self.malloc_requested.merge(&other.malloc_requested);
        for (dst, src) in self.malloc_bins.iter_mut().zip(other.malloc_bins.iter()) {
            dst.merge(src);
        }
        self.threads.merge(&other.threads);
        self.pages_abandoned.merge(&other.pages_abandoned);
        self.pages_reclaimed.merge(&other.pages_reclaimed);
        self.guarded_allocs.merge(&other.guarded_allocs);
    }

    /// Formats a `mimalloc`-style statistics report into `out`.
    pub fn format_report<W: Write>(&self, out: &mut W) -> fmt::Result {
        writeln!(out, "heap stats:       peak      total    current")?;
        writeln!(
            out,
            "  reserved:   {:>8}   {:>8}   {:>8}",
            self.reserved.peak, self.reserved.total, self.reserved.current
        )?;
        writeln!(
            out,
            "  committed:  {:>8}   {:>8}   {:>8}",
            self.committed.peak, self.committed.total, self.committed.current
        )?;
        writeln!(
            out,
            "  pages:      {:>8}   {:>8}   {:>8}",
            self.pages.peak, self.pages.total, self.pages.current
        )?;
        writeln!(
            out,
            "  normal:     {:>8}   {:>8}   {:>8}",
            self.malloc_normal.peak, self.malloc_normal.total, self.malloc_normal.current
        )?;
        writeln!(
            out,
            "  huge:       {:>8}   {:>8}   {:>8}",
            self.malloc_huge.peak, self.malloc_huge.total, self.malloc_huge.current
        )?;
        writeln!(
            out,
            "  purged:     {:>8}   abandoned: {:>6}   reclaimed: {:>6}   guarded: {:>6}",
            self.purged.total,
            self.pages_abandoned.current,
            self.pages_reclaimed.total,
            self.guarded_allocs.total
        )?;
        writeln!(
            out,
            "  threads:    {:>8}   {:>8}   {:>8}",
            self.threads.peak, self.threads.total, self.threads.current
        )?;
        for (bin, counter) in self.malloc_bins.iter().enumerate() {
            if counter.total > 0 || counter.current > 0 {
                writeln!(
                    out,
                    "  bin[{bin:>2}]:    {:>8}   {:>8}   {:>8}",
                    counter.peak, counter.total, counter.current
                )?;
            }
        }
        Ok(())
    }
}

/// Lock-free atomic statistics aggregator embedded in [`crate::Subproc`].
pub struct AtomicMiStats {
    pub pages: AtomicStatCounter,
    pub reserved: AtomicStatCounter,
    pub committed: AtomicStatCounter,
    pub purged: AtomicI64,
    pub arenas: AtomicStatCounter,
    pub malloc_normal: AtomicStatCounter,
    pub malloc_huge: AtomicStatCounter,
    pub malloc_requested: AtomicStatCounter,
    pub malloc_bins: [AtomicStatCounter; BIN_HUGE + 1],
    pub threads: AtomicStatCounter,
    pub pages_abandoned: AtomicStatCounter,
    pub pages_reclaimed: AtomicI64,
    pub guarded_allocs: AtomicI64,
}

impl Default for AtomicMiStats {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicMiStats {
    /// Creates a zero-initialized [`AtomicMiStats`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pages: AtomicStatCounter::new(),
            reserved: AtomicStatCounter::new(),
            committed: AtomicStatCounter::new(),
            purged: AtomicI64::new(0),
            arenas: AtomicStatCounter::new(),
            malloc_normal: AtomicStatCounter::new(),
            malloc_huge: AtomicStatCounter::new(),
            malloc_requested: AtomicStatCounter::new(),
            malloc_bins: [const { AtomicStatCounter::new() }; BIN_HUGE + 1],
            threads: AtomicStatCounter::new(),
            pages_abandoned: AtomicStatCounter::new(),
            pages_reclaimed: AtomicI64::new(0),
            guarded_allocs: AtomicI64::new(0),
        }
    }

    /// Records a normal-bin allocation of `bytes`.
    #[inline]
    pub fn record_bin_alloc(&self, bin: usize, bytes: usize) {
        let amt = bytes.min(i64::MAX as usize) as i64;
        self.malloc_normal.increase(amt);
        self.malloc_requested.increase(amt);
        if bin <= BIN_HUGE {
            self.malloc_bins[bin].increase(amt);
        }
    }

    /// Records a normal-bin free of `bytes`.
    #[inline]
    pub fn record_bin_free(&self, bin: usize, bytes: usize) {
        let amt = bytes.min(i64::MAX as usize) as i64;
        self.malloc_normal.decrease(amt);
        self.malloc_requested.decrease(amt);
        if bin <= BIN_HUGE {
            self.malloc_bins[bin].decrease(amt);
        }
    }

    /// Records a huge allocation of `bytes`.
    #[inline]
    pub fn record_huge_alloc(&self, bytes: usize) {
        let amt = bytes.min(i64::MAX as usize) as i64;
        self.malloc_huge.increase(amt);
        self.malloc_bins[BIN_HUGE].increase(amt);
        self.reserved.increase(amt);
        self.committed.increase(amt);
    }

    /// Records a huge free of `bytes`.
    #[inline]
    pub fn record_huge_free(&self, bytes: usize) {
        let amt = bytes.min(i64::MAX as usize) as i64;
        self.malloc_huge.decrease(amt);
        self.malloc_bins[BIN_HUGE].decrease(amt);
        self.reserved.decrease(amt);
        self.committed.decrease(amt);
    }

    /// Snapshots all atomic counters into a [`MiStats`].
    #[must_use]
    pub fn snapshot(&self) -> MiStats {
        let mut bins = [StatCounter::default(); BIN_HUGE + 1];
        for (dst, src) in bins.iter_mut().zip(self.malloc_bins.iter()) {
            *dst = src.snapshot();
        }
        MiStats {
            pages: self.pages.snapshot(),
            reserved: self.reserved.snapshot(),
            committed: self.committed.snapshot(),
            purged: StatCount {
                total: self.purged.load(Ordering::Relaxed),
            },
            arenas: self.arenas.snapshot(),
            malloc_normal: self.malloc_normal.snapshot(),
            malloc_huge: self.malloc_huge.snapshot(),
            malloc_requested: self.malloc_requested.snapshot(),
            malloc_bins: bins,
            threads: self.threads.snapshot(),
            pages_abandoned: self.pages_abandoned.snapshot(),
            pages_reclaimed: StatCount {
                total: self.pages_reclaimed.load(Ordering::Relaxed),
            },
            guarded_allocs: StatCount {
                total: self.guarded_allocs.load(Ordering::Relaxed),
            },
        }
    }

    /// Reset interval totals and peaks while retaining live gauges.
    pub fn restart(&self) {
        self.pages.restart();
        self.reserved.restart();
        self.committed.restart();
        self.purged.store(0, Ordering::Relaxed);
        self.arenas.restart();
        self.malloc_normal.restart();
        self.malloc_huge.restart();
        self.malloc_requested.restart();
        for b in &self.malloc_bins {
            b.restart();
        }
        self.threads.restart();
        self.pages_abandoned.restart();
        self.pages_reclaimed.store(0, Ordering::Relaxed);
        self.guarded_allocs.store(0, Ordering::Relaxed);
    }
    /// Resets all counters to zero.
    pub fn reset(&self) {
        self.pages.reset();
        self.reserved.reset();
        self.committed.reset();
        self.purged.store(0, Ordering::Relaxed);
        self.arenas.reset();
        self.malloc_normal.reset();
        self.malloc_huge.reset();
        self.malloc_requested.reset();
        for b in &self.malloc_bins {
            b.reset();
        }
        self.threads.reset();
        self.pages_abandoned.reset();
        self.pages_reclaimed.store(0, Ordering::Relaxed);
        self.guarded_allocs.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_preserves_live_bytes() {
        let stats = AtomicMiStats::new();
        stats.committed.increase(4096);
        stats.committed.increase(4096);
        stats.committed.decrease(4096);
        stats.restart();
        let c = stats.snapshot().committed;
        assert_eq!((c.current, c.peak, c.total), (4096, 4096, 0));
        stats.committed.decrease(4096);
        assert_eq!(stats.snapshot().committed.current, 0);
    }
}
