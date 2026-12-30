//! Hardware-assisted pointer security primitives (ARM MTE & PAC) with portable fallbacks.
//!
//! Mirrors mimalloc's `prim-mte.h` / `prim-pac.h` surface:
//! - ARM MTE (Memory Tagging Extension): 4-bit logical tag in bits `56..60`.
//! - ARM PAC (Pointer Authentication): top-byte tag signing and verification.

const MTE_TAG_SHIFT: u32 = 56;
const MTE_TAG_MASK: u64 = 0x0Fu64 << MTE_TAG_SHIFT;

const PAC_TAG_SHIFT: u32 = 56;
const PAC_ADDR_MASK: u64 = !(0xFFu64 << PAC_TAG_SHIFT);

/// Returns `true` if ARM MTE is detected at runtime.
#[inline]
pub fn mte_supported() -> bool {
    #[cfg(all(target_arch = "aarch64", feature = "std"))]
    {
        std::arch::is_aarch64_feature_detected!("mte")
    }
    #[cfg(not(all(target_arch = "aarch64", feature = "std")))]
    {
        false
    }
}

/// Returns `true` if ARM PAC (`paca`) is detected at runtime.
#[inline]
pub fn pac_supported() -> bool {
    #[cfg(all(target_arch = "aarch64", feature = "std"))]
    {
        std::arch::is_aarch64_feature_detected!("paca")
    }
    #[cfg(not(all(target_arch = "aarch64", feature = "std")))]
    {
        false
    }
}

/// Embeds a 4-bit MTE tag (`tag & 0x0F`) into bits `56..60` of `addr`.
#[inline]
pub const fn mte_tag_addr(addr: usize, tag: u8) -> usize {
    let raw = (addr as u64) & !MTE_TAG_MASK;
    let tagged = raw | (((tag as u64) & 0x0F) << MTE_TAG_SHIFT);
    tagged as usize
}

/// Strips the 4-bit MTE tag from bits `56..60` of `addr`.
#[inline]
pub const fn mte_strip_tag(addr: usize) -> usize {
    ((addr as u64) & !MTE_TAG_MASK) as usize
}

#[inline]
const fn compute_pac_tag(raw_addr: u64, modifier: usize, key: u64) -> u8 {
    let mixed = raw_addr
        ^ (modifier as u64).rotate_left(13)
        ^ key
        ^ key.rotate_right(29);
    let folded = mixed ^ (mixed >> 32);
    let folded16 = folded ^ (folded >> 16);
    ((folded16 ^ (folded16 >> 8)) & 0xFF) as u8
}

/// Signs `addr` using `modifier` and `key`, embedding an 8-bit authentication tag in bits `56..63`.
#[inline]
pub const fn pac_sign_addr(addr: usize, modifier: usize, key: u64) -> usize {
    let raw = (addr as u64) & PAC_ADDR_MASK;
    let tag = compute_pac_tag(raw, modifier, key);
    (raw | ((tag as u64) << PAC_TAG_SHIFT)) as usize
}

/// Authenticates `signed_addr` against `modifier` and `key`, returning the stripped address on success.
#[inline]
pub const fn pac_auth_addr(signed_addr: usize, modifier: usize, key: u64) -> Option<usize> {
    let raw = (signed_addr as u64) & PAC_ADDR_MASK;
    let expected = compute_pac_tag(raw, modifier, key);
    let actual = (((signed_addr as u64) >> PAC_TAG_SHIFT) & 0xFF) as u8;
    if actual == expected {
        Some(raw as usize)
    } else {
        None
    }
}

/// Generates a random non-zero 4-bit MTE tag (`1..=15`) for `ptr`, excluding tags in `exclude_mask`.
///
/// Uses ARM64 `irg` when MTE is detected at runtime (outside Miri), and falls back to a
/// deterministic `mi_core::sample_mix` tag on other targets.
#[inline]
pub fn mte_create_random_tag(ptr: *mut u8, exclude_mask: u16) -> *mut u8 {
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    if mte_supported() {
        let out: usize;
        // SAFETY: `mte_supported()` confirmed ARMv8.5-A MTE is available at runtime;
        // `irg` only computes a tagged address in a register without accessing memory.
        unsafe {
            core::arch::asm!(
                ".arch_extension memtag",
                "irg {out}, {ptr}, {mask}",
                out = out(reg) out,
                ptr = in(reg) ptr.addr(),
                mask = in(reg) u64::from(exclude_mask),
                options(nomem, nostack, preserves_flags),
            );
        }
        return ptr.with_addr(out);
    }

    let mixed = mi_core::sample_mix((ptr.addr() as u64) ^ u64::from(exclude_mask));
    let tag = ((mixed % 15) + 1) as u8;
    ptr.with_addr(mte_tag_addr(ptr.addr(), tag))
}

/// Sets the hardware MTE allocation tag for `[ptr, ptr + size)` in 16-byte granules.
///
/// No-op when ARM64 MTE is not supported or when running under Miri.
///
/// # Safety
/// When MTE is active, `ptr` must be 16-byte aligned and point to at least `size` bytes
/// (rounded up to 16-byte MTE granules) of valid mapped memory.
#[inline]
pub unsafe fn mte_set_tag_range(ptr: *mut u8, size: usize) {
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    if mte_supported() {
        let granules = size.div_ceil(16);
        let mut cur = ptr;
        for _ in 0..granules {
            // SAFETY: Caller guarantees `ptr` is 16-byte aligned and valid for `size` bytes
            // (rounded up to 16-byte MTE granules), and `mte_supported()` is true.
            unsafe {
                core::arch::asm!(
                    ".arch_extension memtag",
                    "stg {p}, [{p}], #16",
                    p = inout(reg) cur,
                    options(nostack, preserves_flags),
                );
            }
        }
        return;
    }

    let _ = (ptr, size);
}

/// Loads the hardware MTE allocation tag from the 16-byte granule at `ptr`.
///
/// Returns `ptr` unchanged when ARM64 MTE is not supported or when running under Miri.
///
/// # Safety
/// When MTE is active, `ptr` must point to valid mapped memory in a 16-byte MTE granule.
#[inline]
pub unsafe fn mte_load_tag(ptr: *const u8) -> *const u8 {
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    if mte_supported() {
        let mut out = ptr;
        // SAFETY: Caller guarantees `ptr` points to valid mapped memory, and `mte_supported()`
        // confirmed ARMv8.5-A MTE is available at runtime.
        unsafe {
            core::arch::asm!(
                ".arch_extension memtag",
                "ldg {out}, [{p}]",
                out = inout(reg) out,
                p = in(reg) ptr,
                options(readonly, nostack, preserves_flags),
            );
        }
        return out;
    }

    ptr
}

/// Increments the 4-bit MTE tag in bits `56..60` of `ptr`, skipping `0` so tags stay in `1..=15`.
#[inline]
pub fn mte_increment_tag(ptr: *mut u8) -> *mut u8 {
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    if mte_supported() {
        let mut out: usize;
        // SAFETY: `mte_supported()` confirmed ARMv8.5-A MTE is available; `addg` only
        // performs tag arithmetic in registers without accessing memory.
        unsafe {
            core::arch::asm!(
                ".arch_extension memtag",
                "addg {out}, {p}, #0, #1",
                out = out(reg) out,
                p = in(reg) ptr.addr(),
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        if ((out as u64 >> MTE_TAG_SHIFT) & 0x0F) == 0 {
            // SAFETY: `mte_supported()` confirmed MTE is available; second `addg` skips tag `0`.
            unsafe {
                core::arch::asm!(
                    ".arch_extension memtag",
                    "addg {out}, {out}, #0, #1",
                    out = inout(reg) out,
                    options(pure, nomem, nostack, preserves_flags),
                );
            }
        }
        return ptr.with_addr(out);
    }

    let cur_tag = ((ptr.addr() as u64 >> MTE_TAG_SHIFT) & 0x0F) as u8;
    let next_tag = if cur_tag == 0 || cur_tag >= 15 {
        1
    } else {
        cur_tag + 1
    };
    ptr.with_addr(mte_tag_addr(ptr.addr(), next_tag))
}

/// Signs `ptr` using ARM64 `pacia` when PAC is supported, or falls back to [`pac_sign_addr`].
#[inline]
pub fn pac_sign_ptr(ptr: *mut u8, modifier: usize, key: u64) -> *mut u8 {
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    if pac_supported() {
        let _ = key;
        let mut p = ptr.addr();
        // SAFETY: `pac_supported()` confirmed `paca` is available; `pacia` only signs the
        // address register without dereferencing memory.
        unsafe {
            core::arch::asm!(
                ".arch_extension pauth",
                "pacia {p}, {m}",
                p = inout(reg) p,
                m = in(reg) modifier,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        return ptr.with_addr(p);
    }

    ptr.with_addr(pac_sign_addr(ptr.addr(), modifier, key))
}

/// Authenticates `ptr` using ARM64 `autia` + `xpaci` when PAC is supported, or falls back to
/// [`pac_auth_addr`].
#[inline]
pub fn pac_auth_ptr(ptr: *mut u8, modifier: usize, key: u64) -> Option<*mut u8> {
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    if pac_supported() {
        let _ = key;
        let mut p = ptr.addr();
        let chk: usize;
        // SAFETY: `pac_supported()` confirmed `paca` is available; `autia` and `xpaci` only
        // operate on register values without dereferencing memory.
        unsafe {
            core::arch::asm!(
                ".arch_extension pauth",
                "autia {p}, {m}",
                "mov {chk}, {p}",
                "xpaci {chk}",
                p = inout(reg) p,
                m = in(reg) modifier,
                chk = out(reg) chk,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        return if p == chk {
            Some(ptr.with_addr(p))
        } else {
            None
        };
    }

    pac_auth_addr(ptr.addr(), modifier, key).map(|raw| ptr.with_addr(raw))
}

/// Tags a newly allocated block with a random MTE tag when `hw-sec` and MTE are active.
///
/// # Safety
/// When `hw-sec` and MTE are active, `ptr` must be 16-byte aligned and point to at least `size`
/// bytes of valid mapped memory.
#[inline(always)]
pub unsafe fn tag_alloc_block(ptr: *mut u8, size: usize) -> *mut u8 {
    if cfg!(feature = "hw-sec") && mte_supported() {
        let tagged = mte_create_random_tag(ptr, 1);
        // SAFETY: Caller guarantees `ptr` (and `tagged`, which only modifies bits 56..60)
        // is 16-byte aligned and valid for `size` bytes.
        unsafe { mte_set_tag_range(tagged, size) };
        tagged
    } else {
        ptr
    }
}

/// Re-tags a freed block with an incremented MTE tag so dangling pointers fault, returning the
/// stripped pointer for internal free-list storage.
///
/// # Safety
/// When `hw-sec` and MTE are active, `ptr` must be 16-byte aligned and point to at least `size`
/// bytes of valid mapped memory.
#[inline(always)]
pub unsafe fn untag_free_block(ptr: *mut u8, size: usize) -> *mut u8 {
    if cfg!(feature = "hw-sec") && mte_supported() {
        let next = mte_increment_tag(ptr);
        // SAFETY: Caller guarantees `ptr` (and `next`, which only modifies bits 56..60)
        // is 16-byte aligned and valid for `size` bytes.
        unsafe { mte_set_tag_range(next, size) };
        ptr.with_addr(mte_strip_tag(ptr.addr()))
    } else {
        ptr
    }
}
