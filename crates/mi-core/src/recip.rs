//! Division-free reciprocal table for `mi-core` size classes (0 `div`/`idiv` instructions).

use crate::{BIN_COUNT, BIN_HUGE};

#[derive(Copy, Clone)]
struct RecipEntry {
    mul: u64,
    shift: u32,
}

const fn const_block_size(bin: usize) -> usize {
    if bin <= 8 {
        bin * 8
    } else {
        let b = (bin - 9) >> 2;
        let base = 64usize << b;
        let step = 16usize << b;
        let offset = (bin - (9 + (b << 2))) + 1;
        base + offset * step
    }
}

const BIN_RECIPROCAL: [RecipEntry; BIN_COUNT] = {
    let mut table = [RecipEntry { mul: 0, shift: 0 }; BIN_COUNT];
    let mut bin = 1usize;
    while bin < BIN_HUGE {
        let bsize = const_block_size(bin);
        if bsize.is_power_of_two() {
            table[bin] = RecipEntry {
                mul: 0,
                shift: bsize.trailing_zeros(),
            };
        } else {
            let s = usize::BITS - 1 - bsize.leading_zeros();
            let numer = 1u128 << (64 + s);
            let m = numer.div_ceil(bsize as u128);
            table[bin] = RecipEntry {
                mul: m as u64,
                shift: 64 + s,
            };
        }
        bin += 1;
    }
    table
};

/// Computes `offset / block_size_from_bin(bin)` without any hardware division instruction
/// for `offset <= u32::MAX` and `1 <= bin < BIN_HUGE`.
#[inline]
#[must_use]
pub fn div_by_bin_block_size(offset: u32, bin: usize) -> Option<u32> {
    if bin == 0 || bin >= BIN_HUGE {
        return None;
    }
    let entry = BIN_RECIPROCAL[bin];
    if entry.mul == 0 {
        Some(offset >> entry.shift)
    } else {
        let q = ((u128::from(offset) * u128::from(entry.mul)) >> entry.shift) as u32;
        Some(q)
    }
}
