#![forbid(unsafe_code)]

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg(not(verus_keep_ghost))]
macro_rules! verus {
    () => {};
    ($(#[$meta:meta])* pub open spec fn $name:ident ($($args:tt)*) $($rest:tt)*) => {
        verus!(@drop_until_body $($rest)*);
    };
    ($(#[$meta:meta])* open spec fn $name:ident ($($args:tt)*) $($rest:tt)*) => {
        verus!(@drop_until_body $($rest)*);
    };
    ($(#[$meta:meta])* spec fn $name:ident ($($args:tt)*) $($rest:tt)*) => {
        verus!(@drop_until_body $($rest)*);
    };
    ($(#[$meta:meta])* pub broadcast proof fn $name:ident ($($args:tt)*) $($rest:tt)*) => {
        verus!(@drop_until_body $($rest)*);
    };
    ($(#[$meta:meta])* pub proof fn $name:ident ($($args:tt)*) $($rest:tt)*) => {
        verus!(@drop_until_body $($rest)*);
    };
    ($(#[$meta:meta])* proof fn $name:ident ($($args:tt)*) $($rest:tt)*) => {
        verus!(@drop_until_body $($rest)*);
    };
    (broadcast use { $($item:path),+ $(,)? } ; $($rest:tt)*) => {
        verus!($($rest)*);
    };
    (mod $m:ident { $($inner:tt)* } $($rest:tt)*) => {
        verus!($($rest)*);
    };
    ($(#[$meta:meta])* pub fn $name:ident ($($args:tt)*) -> ($ret_name:ident : $ret_ty:ty) $($rest:tt)*) => {
        verus!(@emit_fn [$(#[$meta])* pub fn $name ($($args)*) -> $ret_ty] $($rest)*);
    };
    (@drop_until_body { $($body:tt)* } $($rest:tt)*) => {
        verus!($($rest)*);
    };
    (@drop_until_body $tok:tt $($rest:tt)*) => {
        verus!(@drop_until_body $($rest)*);
    };
    (@emit_fn [$($sig:tt)*] { $($body:tt)* } $($rest:tt)*) => {
        $($sig)* { $($body)* }
        verus!($($rest)*);
    };
    (@emit_fn [$($sig:tt)*] $tok:tt $($rest:tt)*) => {
        verus!(@emit_fn [$($sig)*] $($rest)*);
    };
}

/// Machine word size in bytes (64-bit target).
pub const WORD_SIZE: usize = 8;

/// Maximum small object size in words (`MI_SMALL_WSIZE_MAX = 128`).
pub const SMALL_WSIZE_MAX: usize = 128;

/// Maximum small object size in bytes (`MI_SMALL_SIZE_MAX = 1024`).
pub const SMALL_SIZE_MAX: usize = 1_024;

/// Direct page-table entries for small sizes (`MI_PAGES_DIRECT = 129`).
pub const PAGES_DIRECT: usize = 129;

/// Six medium blocks fit in a 512 KiB page at this class boundary.
pub const MEDIUM_OBJ_SIZE_MAX: usize = 81_920;

/// MI_ENABLE_LARGE_PAGES controls regular page queues, not OS huge pages.
#[cfg(not(feature = "large-pages"))]
pub const LARGE_OBJ_SIZE_MAX: usize = MEDIUM_OBJ_SIZE_MAX;
#[cfg(feature = "large-pages")]
pub const LARGE_OBJ_SIZE_MAX: usize = 524_288;

/// Enables exact 8-byte small bins (`24 / 40 / 56 B`) for `align <= WORD_SIZE` requests.
#[cfg(not(feature = "tight-small-bins"))]
pub const TIGHT_SMALL_BINS: bool = false;
#[cfg(feature = "tight-small-bins")]
pub const TIGHT_SMALL_BINS: bool = true;

/// Largest request routed to an ordinary queue.
pub const MAX_BIN_SIZE: usize = LARGE_OBJ_SIZE_MAX;
/// Last entry in the static table, including inactive queues.
pub const BIN_TABLE_MAX_SIZE: usize = 4_194_304;
/// Sentinel empty bin index (`0`).
pub const BIN_EMPTY: usize = 0;

/// Dedicated page for a single allocation.
pub const BIN_SINGLETON: usize = 73;
/// Compatibility name for the singleton sentinel.
pub const BIN_HUGE: usize = BIN_SINGLETON;

/// Sentinel bin index for full page queues (`MI_BIN_FULL = 74`).
pub const BIN_FULL: usize = 74;

/// Total number of page-queue bins (`MI_BIN_COUNT = 75`).
pub const BIN_COUNT: usize = 75;

/// Log2 of an arena slice size (`64 KiB = 1 << 16`, `MI_ARENA_SLICE_SHIFT`).
pub const ARENA_SLICE_SHIFT: usize = 16;

/// Size of a single arena slice in bytes (`64 KiB`, `MI_ARENA_SLICE_SIZE`).
pub const ARENA_SLICE_SIZE: usize = 65_536;

/// Log2 of a Level-1 page-map span (`512 MiB = 1 << 29`).
pub const PAGE_MAP_L1_SHIFT: usize = 29;

/// Span of a single Level-1 page-map entry in bytes (`512 MiB`).
pub const PAGE_MAP_L1_SPAN: usize = 536_870_912;

/// Number of Level-2 slice entries per Level-1 page-map table (`512 MiB / 64 KiB = 8192`).
pub const PAGE_MAP_SUB_COUNT: usize = 8_192;

/// Number of Level-1 page-map entries for 48-bit user virtual addresses (`1 << 19 = 524,288`).
pub const PAGE_MAP_L1_COUNT: usize = 524_288;

/// Upper bound of 48-bit virtual address space (`1 << 48`).
pub const PAGE_MAP_MAX_ADDR: u64 = 281_474_976_710_656;

/// Number of bits per bitmap word (`64`).
pub const BITMAP_FIELD_BITS: usize = 64;

/// Number of `u64` words per hierarchical bitmap chunk (`8` words = `512` slices).
pub const BITMAP_CHUNK_FIELDS: usize = 8;

/// Number of slices tracked by one hierarchical bitmap chunk (`512`).
pub const BITMAP_CHUNK_BITS: usize = 512;

/// Maximum number of chunks in an arena bitmap (`64` chunks = `32,768` slices = `2 GiB`).
pub const BITMAP_MAX_CHUNKS: usize = 64;

/// Maximum number of 64 KiB slices in a single arena (`32,768`).
pub const ARENA_MAX_SLICES: usize = 32_768;

/// Page size-class tier in Microsoft `mimalloc` v3.
#[cfg_attr(not(verus_keep_ghost), derive(Copy, Clone, Debug, PartialEq, Eq))]
pub enum PageKind {
    Small,
    Medium,
    Large,
    Huge,
}

/// Lifecycle state of an allocator page.
#[cfg_attr(not(verus_keep_ghost), derive(Copy, Clone, Debug, PartialEq, Eq))]
pub enum PageState {
    Active,
    Full,
    Retired,
    Abandoned,
    Purged,
}

/// Pure metadata snapshot for a v3 `mi_page_t`, verified against state-machine invariants.
#[cfg_attr(not(verus_keep_ghost), derive(Copy, Clone, Debug, PartialEq, Eq))]
pub struct PageMeta {
    pub kind: PageKind,
    pub state: PageState,
    pub block_size: usize,
    pub capacity: usize,
    pub reserved: usize,
    pub used: usize,
    pub free_count: usize,
    pub local_free_count: usize,
    pub xthread_free_count: usize,
    pub retire_expire: u8,
}

verus! {

// ---------------------------------------------------------------------------
// 1. Size classes (exact Microsoft mimalloc v3.7.3 page-queue.c mapping)
// ---------------------------------------------------------------------------

pub open spec fn bin_from_size_spec(size: int) -> int {
    if size > MAX_BIN_SIZE as int { BIN_SINGLETON as int } else { table_bin_spec(size) }
}

pub open spec fn table_bin_spec(size: int) -> int {
    if size <= 8 {
        1
    } else if size <= 64 {
        if TIGHT_SMALL_BINS {
            ((size - 1) / 8) + 1
        } else {
            // MI_ALIGN2W keeps the first word and rounds larger blocks to word pairs.
            let padded = size + 15;
            (padded / 16) * 2
        }
    } else if size <= 128 {
        9 + ((size - 65) / 16)
    } else if size <= 256 {
        13 + ((size - 129) / 32)
    } else if size <= 512 {
        17 + ((size - 257) / 64)
    } else if size <= 1024 {
        21 + ((size - 513) / 128)
    } else if size <= 2048 {
        25 + ((size - 1025) / 256)
    } else if size <= 4096 {
        29 + ((size - 2049) / 512)
    } else if size <= 8192 {
        33 + ((size - 4097) / 1024)
    } else if size <= 16384 {
        37 + ((size - 8193) / 2048)
    } else if size <= 32768 {
        41 + ((size - 16385) / 4096)
    } else if size <= 65536 {
        45 + ((size - 32769) / 8192)
    } else if size <= 131072 {
        49 + ((size - 65537) / 16384)
    } else if size <= 262144 {
        53 + ((size - 131073) / 32768)
    } else if size <= 524288 {
        57 + ((size - 262145) / 65536)
    } else if size <= 1048576 {
        61 + ((size - 524289) / 131072)
    } else if size <= 2097152 {
        65 + ((size - 1048577) / 262144)
    } else if size <= 4194304 {
        69 + ((size - 2097153) / 524288)
    } else {
        BIN_HUGE as int
    }
}

pub open spec fn block_size_from_bin_spec(bin: int) -> int {
    if bin <= 8 {
        bin * 8
    } else if bin <= 12 {
        64 + (bin - 8) * 16
    } else if bin <= 16 {
        128 + (bin - 12) * 32
    } else if bin <= 20 {
        256 + (bin - 16) * 64
    } else if bin <= 24 {
        512 + (bin - 20) * 128
    } else if bin <= 28 {
        1024 + (bin - 24) * 256
    } else if bin <= 32 {
        2048 + (bin - 28) * 512
    } else if bin <= 36 {
        4096 + (bin - 32) * 1024
    } else if bin <= 40 {
        8192 + (bin - 36) * 2048
    } else if bin <= 44 {
        16384 + (bin - 40) * 4096
    } else if bin <= 48 {
        32768 + (bin - 44) * 8192
    } else if bin <= 52 {
        65536 + (bin - 48) * 16384
    } else if bin <= 56 {
        131072 + (bin - 52) * 32768
    } else if bin <= 60 {
        262144 + (bin - 56) * 65536
    } else if bin <= 64 {
        524288 + (bin - 60) * 131072
    } else if bin <= 68 {
        1048576 + (bin - 64) * 262144
    } else {
        2097152 + (bin - 68) * 524288
    }
}

/// Converts a byte size to machine words rounded up (`_mi_wsize_from_size`), returning `None` on overflow.
#[inline]
pub fn wsize_from_size(size: usize) -> (res: Option<usize>)
    ensures
        res.is_some() <==> size <= usize::MAX - 7,
        res.is_some() ==> res.unwrap() == (size as int + 7) / 8,
{
    if size > usize::MAX - 7 {
        None
    } else {
        let padded = size + 7;
        Some(padded / 8)
    }
}

/// Returns the `pages_direct` table index (`< PAGES_DIRECT`) for small sizes (`<= SMALL_SIZE_MAX`).
#[inline]
pub fn direct_page_index(size: usize) -> (res: Option<usize>)
    ensures
        res.is_some() <==> size <= SMALL_SIZE_MAX,
        res.is_some() ==> res.unwrap() < PAGES_DIRECT,
        res.is_some() ==> res.unwrap() == (size as int + 7) / 8,
{
    if size > SMALL_SIZE_MAX {
        None
    } else {
        let padded = size + 7;
        Some(padded / 8)
    }
}

/// Maps any request size to its mimalloc v3 bin index (`1..=BIN_HUGE`).
#[inline]
pub fn bin_from_size(size: usize) -> (bin: usize)
    ensures
        1 <= bin && bin <= BIN_HUGE,
        bin == bin_from_size_spec(size as int),
        size <= 8 ==> bin == 1,
        8 < size && size <= 64 && !TIGHT_SMALL_BINS ==> (bin <= 8 && bin % 2 == 0
            && size <= bin * 8 && bin * 8 < size + 16),
        8 < size && size <= 64 && TIGHT_SMALL_BINS ==> (bin <= 8
            && size <= bin * 8 && bin * 8 < size + 8),
        size <= MAX_BIN_SIZE ==> (bin < BIN_HUGE && block_size_from_bin_spec(bin as int) >= size as int),
        size <= MAX_BIN_SIZE ==> block_size_from_bin_spec(bin as int) % (WORD_SIZE as int) == 0,
        size > MAX_BIN_SIZE ==> bin == BIN_SINGLETON,
        size <= MAX_BIN_SIZE ==> block_size_from_bin_spec(bin as int) <= MAX_BIN_SIZE,
{
    if size <= 8 {
        1
    } else if size <= 64 {
        if TIGHT_SMALL_BINS {
            ((size - 1) / 8) + 1
        } else {
            // MI_ALIGN2W keeps the first word and rounds larger blocks to word pairs.
            let padded = size + 15;
            (padded / 16) * 2
        }
    } else if size <= 128 {
        9 + ((size - 65) / 16)
    } else if size <= 256 {
        13 + ((size - 129) / 32)
    } else if size <= 512 {
        17 + ((size - 257) / 64)
    } else if size <= 1_024 {
        21 + ((size - 513) / 128)
    } else if size <= 2_048 {
        25 + ((size - 1_025) / 256)
    } else if size <= 4_096 {
        29 + ((size - 2_049) / 512)
    } else if size <= 8_192 {
        33 + ((size - 4_097) / 1_024)
    } else if size <= 16_384 {
        37 + ((size - 8_193) / 2_048)
    } else if size <= 32_768 {
        41 + ((size - 16_385) / 4_096)
    } else if size <= 65_536 {
        45 + ((size - 32_769) / 8_192)
    } else if size > MAX_BIN_SIZE {
        BIN_SINGLETON
    } else if size <= 131_072 {
        49 + ((size - 65_537) / 16_384)
    } else if size <= 262_144 {
        53 + ((size - 131_073) / 32_768)
    } else {
        57 + ((size - 262_145) / 65_536)
    }
}
/// Returns the block size in bytes for a valid bin (`1 <= bin < BIN_HUGE`).
#[inline]
pub fn block_size_from_bin(bin: usize) -> (res: Option<usize>)
    ensures
        res.is_some() <==> (1 <= bin && bin < BIN_HUGE),
        res.is_some() ==> res.unwrap() == block_size_from_bin_spec(bin as int),
        res.is_some() ==> res.unwrap() >= WORD_SIZE,
        res.is_some() ==> res.unwrap() % WORD_SIZE == 0,
        res.is_some() ==> res.unwrap() <= BIN_TABLE_MAX_SIZE,
{
    if bin == 0 || bin >= BIN_HUGE {
        None
    } else if bin <= 8 {
        Some(bin * 8)
    } else if bin <= 12 {
        Some(64 + (bin - 8) * 16)
    } else if bin <= 16 {
        Some(128 + (bin - 12) * 32)
    } else if bin <= 20 {
        Some(256 + (bin - 16) * 64)
    } else if bin <= 24 {
        Some(512 + (bin - 20) * 128)
    } else if bin <= 28 {
        Some(1_024 + (bin - 24) * 256)
    } else if bin <= 32 {
        Some(2_048 + (bin - 28) * 512)
    } else if bin <= 36 {
        Some(4_096 + (bin - 32) * 1_024)
    } else if bin <= 40 {
        Some(8_192 + (bin - 36) * 2_048)
    } else if bin <= 44 {
        Some(16_384 + (bin - 40) * 4_096)
    } else if bin <= 48 {
        Some(32_768 + (bin - 44) * 8_192)
    } else if bin <= 52 {
        Some(65_536 + (bin - 48) * 16_384)
    } else if bin <= 56 {
        Some(131_072 + (bin - 52) * 32_768)
    } else if bin <= 60 {
        Some(262_144 + (bin - 56) * 65_536)
    } else if bin <= 64 {
        Some(524_288 + (bin - 60) * 131_072)
    } else if bin <= 68 {
        Some(1_048_576 + (bin - 64) * 262_144)
    } else {
        Some(2_097_152 + (bin - 68) * 524_288)
    }
}

pub proof fn proof_table_monotonic(s1: int, s2: int)
    requires
        0 <= s1 <= s2 <= BIN_TABLE_MAX_SIZE as int,
    ensures
        block_size_from_bin_spec(table_bin_spec(s1))
            <= block_size_from_bin_spec(table_bin_spec(s2)),
{
}

pub proof fn proof_size_class_monotonic(s1: int, s2: int)
    requires
        0 <= s1 <= s2 <= MAX_BIN_SIZE as int,
    ensures
        block_size_from_bin_spec(bin_from_size_spec(s1))
            <= block_size_from_bin_spec(bin_from_size_spec(s2)),
{
}

pub proof fn proof_block_size_strictly_increasing(b1: int, b2: int)
    requires
        1 <= b1 < b2 < BIN_HUGE as int,
    ensures
        block_size_from_bin_spec(b1) < block_size_from_bin_spec(b2),
{
}

pub open spec fn direct_page_range_for_bin_spec(bin: int) -> Option<(int, int)> {
    if bin == 1 {
        Some((0, 1))
    } else if bin == 2 {
        Some((2, 2))
    } else if bin == 3 {
        if TIGHT_SMALL_BINS { Some((3, 3)) } else { None }
    } else if bin == 4 {
        if TIGHT_SMALL_BINS { Some((4, 4)) } else { Some((3, 4)) }
    } else if bin == 5 {
        if TIGHT_SMALL_BINS { Some((5, 5)) } else { None }
    } else if bin == 6 {
        if TIGHT_SMALL_BINS { Some((6, 6)) } else { Some((5, 6)) }
    } else if bin == 7 {
        if TIGHT_SMALL_BINS { Some((7, 7)) } else { None }
    } else if bin == 8 {
        if TIGHT_SMALL_BINS { Some((8, 8)) } else { Some((7, 8)) }
    } else if 9 <= bin && bin <= 12 {
        let end_w = (64 + (bin - 8) * 16) / 8;
        Some((end_w - 1, end_w))
    } else if 13 <= bin && bin <= 16 {
        let end_w = (128 + (bin - 12) * 32) / 8;
        Some((end_w - 3, end_w))
    } else if 17 <= bin && bin <= 20 {
        let end_w = (256 + (bin - 16) * 64) / 8;
        Some((end_w - 7, end_w))
    } else if 21 <= bin && bin <= 24 {
        let end_w = (512 + (bin - 20) * 128) / 8;
        Some((end_w - 15, end_w))
    } else {
        None
    }
}

/// Returns the inclusive word-index range `(start_w, end_w)` in `pages_direct` covered by `bin`.
#[inline]
pub fn direct_page_range_for_bin(bin: usize) -> (res: Option<(usize, usize)>)
    ensures
        res.is_some() <==> direct_page_range_for_bin_spec(bin as int).is_some(),
        res.is_some() ==> ({
            let (s, e) = res.unwrap();
            let (ss, se) = direct_page_range_for_bin_spec(bin as int).unwrap();
            s as int == ss
                && e as int == se
                && s <= e
                && e < PAGES_DIRECT
                && (e as int) * (WORD_SIZE as int) == block_size_from_bin_spec(bin as int)
        }),
{
    if bin == 1 {
        Some((0, 1))
    } else if bin == 2 {
        Some((2, 2))
    } else if bin == 3 {
        if TIGHT_SMALL_BINS { Some((3, 3)) } else { None }
    } else if bin == 4 {
        if TIGHT_SMALL_BINS { Some((4, 4)) } else { Some((3, 4)) }
    } else if bin == 5 {
        if TIGHT_SMALL_BINS { Some((5, 5)) } else { None }
    } else if bin == 6 {
        if TIGHT_SMALL_BINS { Some((6, 6)) } else { Some((5, 6)) }
    } else if bin == 7 {
        if TIGHT_SMALL_BINS { Some((7, 7)) } else { None }
    } else if bin == 8 {
        if TIGHT_SMALL_BINS { Some((8, 8)) } else { Some((7, 8)) }
    } else if bin < 9 {
        None
    } else if bin <= 12 {
        let end_w = 8 + (bin - 8) * 2;
        Some((end_w - 1, end_w))
    } else if bin <= 16 {
        let end_w = 16 + (bin - 12) * 4;
        Some((end_w - 3, end_w))
    } else if bin <= 20 {
        let end_w = 32 + (bin - 16) * 8;
        Some((end_w - 7, end_w))
    } else if bin <= 24 {
        let end_w = 64 + (bin - 20) * 16;
        Some((end_w - 15, end_w))
    } else {
        None
    }
}

pub proof fn proof_direct_page_range_exact(bin: int, size: int)
    requires
        0 <= size <= SMALL_SIZE_MAX as int,
        1 <= bin <= 24,
    ensures
        direct_page_range_for_bin_spec(bin).is_some() ==> (
            (bin_from_size_spec(size) == bin)
                <==> (direct_page_range_for_bin_spec(bin).unwrap().0 <= (size + 7) / 8
                    && (size + 7) / 8 <= direct_page_range_for_bin_spec(bin).unwrap().1)
        ),
        direct_page_range_for_bin_spec(bin).is_none() ==> (bin_from_size_spec(size) != bin),
{
}

pub proof fn proof_direct_page_range_covers_all_small(size: int)
    requires
        0 <= size <= SMALL_SIZE_MAX as int,
    ensures
        ({
            let bin = bin_from_size_spec(size);
            let w = (size + 7) / 8;
            match direct_page_range_for_bin_spec(bin) {
                Some((start_w, end_w)) => start_w <= w && w <= end_w && end_w < PAGES_DIRECT as int,
                None => false,
            }
        }),
{
}

} // verus!

verus! {

// ---------------------------------------------------------------------------
// 2. Alignment, Arena Slices, and 2-Level Page-Map (src/heap/page-map.c)
// ---------------------------------------------------------------------------

mod lemmas {
    use vstd::prelude::*;

    pub broadcast proof fn lemma_align_up_mod(size: int, align: int, rem: int)
        requires
            size >= 0,
            align > 0,
            rem == size % align,
            0 < rem < align,
        ensures
            #[trigger] ((size + (align - rem)) % align) == 0,
    {
        let q = size / align;
        vstd::arithmetic::div_mod::lemma_fundamental_div_mod(size, align);
        assert(size + (align - rem) == (q + 1) * align) by (nonlinear_arith)
            requires
                size == q * align + rem;
        vstd::arithmetic::div_mod::lemma_mod_multiples_basic(q + 1, align);
    }

    pub broadcast proof fn lemma_slice_bit_mask_nonzero(bit: u32)
        requires
            bit < 64,
        ensures
            #[trigger] (1u64 << bit) != 0,
    {
        assert((1u64 << bit) != 0) by (bit_vector)
            requires bit < 64;
    }

    pub broadcast proof fn lemma_bitmap_set_sets_bit(word: u64, bit: u32)
        requires
            bit < 64,
        ensures
            #[trigger] ((word | (1u64 << bit)) & (1u64 << bit)) != 0,
    {
        assert(((word | (1u64 << bit)) & (1u64 << bit)) != 0) by (bit_vector)
            requires bit < 64;
    }

    pub broadcast proof fn lemma_bitmap_clear_clears_bit(word: u64, bit: u32)
        requires
            bit < 64,
        ensures
            #[trigger] ((word & !(1u64 << bit)) & (1u64 << bit)) == 0,
    {
        assert(((word & !(1u64 << bit)) & (1u64 << bit)) == 0) by (bit_vector)
            requires bit < 64;
    }

    pub broadcast proof fn lemma_contiguous_mask_nonzero(start_bit: u32, count: u32)
        requires
            0 < count < 64,
            start_bit < 64,
            start_bit + count <= 64,
        ensures
            #[trigger] ((((1u64 << count) - 1u64) as u64) << start_bit) != 0,
    {
        assert(((((1u64 << count) - 1u64) as u64) << start_bit) != 0) by (bit_vector)
            requires
                0 < count < 64,
                start_bit < 64,
                start_bit + count <= 64;
    }

    pub broadcast proof fn lemma_secure_next_roundtrip(
        next_addr: u64,
        slot_addr: u64,
        key0: u64,
        key1: u64,
    )
        ensures
            #[trigger] ((next_addr ^ (key0 ^ ((slot_addr >> 3) ^ key1))) ^ (key0 ^ ((slot_addr >> 3) ^ key1))) == next_addr,
    {
        assert(((next_addr ^ (key0 ^ ((slot_addr >> 3) ^ key1))) ^ (key0 ^ ((slot_addr >> 3) ^ key1))) == next_addr) by (bit_vector);
    }
}

broadcast use {
    lemmas::lemma_align_up_mod,
    lemmas::lemma_slice_bit_mask_nonzero,
    lemmas::lemma_bitmap_set_sets_bit,
    lemmas::lemma_bitmap_clear_clears_bit,
    lemmas::lemma_contiguous_mask_nonzero,
    lemmas::lemma_secure_next_roundtrip,
};

/// Rounds `size` up to the nearest multiple of `align` (`None` if `align == 0` or overflow).
#[inline]
pub fn align_up(size: usize, align: usize) -> (res: Option<usize>)
    ensures
        align == 0 ==> res.is_none(),
        res.is_some() ==> (align > 0 && res.unwrap() >= size && res.unwrap() % align == 0 && res.unwrap() - size < align),
        (align > 0 && res.is_none()) ==> size + align - 1 > usize::MAX,
{
    if align == 0 {
        None
    } else {
        let rem = size % align;
        if rem == 0 {
            Some(size)
        } else {
            let add = align - rem;
            if size > usize::MAX - add {
                None
            } else {
                Some(size + add)
            }
        }
    }
}

/// Returns the Level-1 index (`< PAGE_MAP_L1_COUNT`) in the 2-level page-map, or `None` if `addr >= PAGE_MAP_MAX_ADDR`.
#[inline]
pub fn page_map_l1_index(addr: u64) -> (res: Option<usize>)
    ensures
        res.is_some() <==> addr < PAGE_MAP_MAX_ADDR,
        res.is_some() ==> res.unwrap() < PAGE_MAP_L1_COUNT,
        res.is_some() ==> res.unwrap() == (addr as int) / (PAGE_MAP_L1_SPAN as int),
{
    if addr >= PAGE_MAP_MAX_ADDR {
        None
    } else {
        Some((addr / (PAGE_MAP_L1_SPAN as u64)) as usize)
    }
}

/// Returns the Level-2 slice index (`< PAGE_MAP_SUB_COUNT`) within a 512 MiB page-map span.
#[inline]
pub fn page_map_l2_index(addr: u64) -> (idx: usize)
    ensures
        idx < PAGE_MAP_SUB_COUNT,
        idx == ((addr as int % PAGE_MAP_L1_SPAN as int) / ARENA_SLICE_SIZE as int),
{
    let offset = addr % 536_870_912u64;
    (offset / 65_536u64) as usize
}

/// Exclusive end of a nonempty byte range within the 48-bit map.
#[inline]
pub fn page_map_end(start: u64, bytes: u64) -> (end: Option<u64>)
    ensures
        end.is_some() <==> (0 < start < PAGE_MAP_MAX_ADDR && bytes > 0
            && start as int + bytes as int <= PAGE_MAP_MAX_ADDR),
        end.is_some() ==> (start < end.unwrap() <= PAGE_MAP_MAX_ADDR
            && end.unwrap() == start as int + bytes as int),
{
    if start == 0 || start >= PAGE_MAP_MAX_ADDR || bytes == 0 || bytes > PAGE_MAP_MAX_ADDR - start {
        None
    } else {
        Some(start + bytes)
    }
}

/// Mirror mi_page_map_end_slice, keeping the exact byte end for checked lookup.
#[inline]
pub fn page_map_visible_end(start: u64, bytes: u64) -> (end: Option<u64>)
    ensures
        end.is_some() <==> (0 < start < PAGE_MAP_MAX_ADDR && bytes > 0
            && start as int + bytes as int <= PAGE_MAP_MAX_ADDR),
        end.is_some() ==> (start < end.unwrap() <= PAGE_MAP_MAX_ADDR
            && end.unwrap() <= start as int + bytes as int
            && end.unwrap() == start as int + (if bytes > 4194304 { 4128768int } else { bytes as int })),
{
    match page_map_end(start, bytes) {
        None => None,
        Some(limit) => {
            if bytes > 4_194_304 { Some(start + 4_128_768) } else { Some(limit) }
        }
    }
}

/// Coordinates identify exactly one slice, including across L1 boundaries.
#[inline]
pub fn page_map_slot(addr: u64) -> (slot: Option<(usize, usize)>)
    ensures
        slot.is_some() <==> addr < PAGE_MAP_MAX_ADDR,
        slot.is_some() ==> (slot.unwrap().0 < PAGE_MAP_L1_COUNT
            && slot.unwrap().1 < PAGE_MAP_SUB_COUNT
            && slot.unwrap().0 as int * PAGE_MAP_SUB_COUNT as int + slot.unwrap().1 as int
               == addr as int / ARENA_SLICE_SIZE as int),
{
    if addr >= PAGE_MAP_MAX_ADDR {
        None
    } else {
        Some(((addr / PAGE_MAP_L1_SPAN as u64) as usize, page_map_l2_index(addr)))
    }
}

/// Never recycle a generation, even after exhaustion.
#[inline]
pub fn page_map_next_generation(old: u64) -> (res: Option<u64>)
    ensures
        res.is_some() <==> old < u64::MAX,
        res.is_some() ==> (res.unwrap() == old as int + 1 && res.unwrap() > old),
{
    if old == u64::MAX { None } else { Some(old + 1) }
}

/// Aligns `addr` down to the start of its 64 KiB arena slice.
#[inline]
pub fn arena_slice_align_down(addr: usize) -> (start: usize)
    ensures
        start <= addr,
        addr - start < ARENA_SLICE_SIZE,
        start % ARENA_SLICE_SIZE == 0,
{
    addr - (addr % ARENA_SLICE_SIZE)
}

/// Computes the slice index of `addr` within an arena `[base, base + slice_count * ARENA_SLICE_SIZE)`.
#[inline]
pub fn arena_slice_index(base: usize, addr: usize, slice_count: usize) -> (res: Option<usize>)
    ensures
        res.is_some() <==> (addr >= base && slice_count <= ARENA_MAX_SLICES && (addr - base) / (ARENA_SLICE_SIZE as int) < slice_count),
        res.is_some() ==> res.unwrap() < slice_count,
        res.is_some() ==> res.unwrap() < ARENA_MAX_SLICES,
{
    if addr < base || slice_count > ARENA_MAX_SLICES {
        None
    } else {
        let idx = (addr - base) / ARENA_SLICE_SIZE;
        if idx >= slice_count {
            None
        } else {
            Some(idx)
        }
    }
}

} // verus!

verus! {

// ---------------------------------------------------------------------------
// 3. PageMeta v3 state machine (src/alloc/page.c)
// ---------------------------------------------------------------------------

pub open spec fn page_meta_wf(p: PageMeta) -> bool {
    p.block_size >= WORD_SIZE as usize
        && p.block_size % (WORD_SIZE as usize) == 0
        && p.used <= p.capacity
        && p.capacity <= p.reserved
        && p.free_count + p.local_free_count + p.xthread_free_count + p.used <= p.capacity
        && (p.state == PageState::Full ==> (p.used == p.capacity && p.free_count == 0))
        && (p.state == PageState::Retired ==> p.used == 0)
        && (p.state == PageState::Purged ==> (p.used == 0 && p.free_count == 0 && p.local_free_count == 0 && p.xthread_free_count == 0 && p.capacity == 0))
}

/// Runtime well-formedness check matching `page_meta_wf`.
#[inline]
pub fn is_page_meta_wf(p: &PageMeta) -> (ok: bool)
    ensures
        ok == page_meta_wf(*p),
{
    let state_ok = match p.state {
        PageState::Full => p.used == p.capacity && p.free_count == 0,
        PageState::Retired => p.used == 0,
        PageState::Purged => {
            p.used == 0
                && p.free_count == 0
                && p.local_free_count == 0
                && p.xthread_free_count == 0
                && p.capacity == 0
        }
        PageState::Active | PageState::Abandoned => true,
    };
    p.block_size >= WORD_SIZE
        && (p.block_size / WORD_SIZE) * WORD_SIZE == p.block_size
        && p.used <= p.capacity
        && p.capacity <= p.reserved
        && p.free_count <= p.capacity - p.used
        && p.local_free_count <= p.capacity - p.used - p.free_count
        && p.xthread_free_count <= p.capacity - p.used - p.free_count - p.local_free_count
        && state_ok
}

/// Creates a well-formed initial `PageMeta`, or `None` if invariants are violated.
pub fn page_meta_new(
    kind: PageKind,
    block_size: usize,
    capacity: usize,
    reserved: usize,
) -> (res: Option<PageMeta>)
    ensures
        res.is_some() <==> (block_size >= WORD_SIZE && block_size % WORD_SIZE == 0 && capacity <= reserved),
        res.is_some() ==> page_meta_wf(res.unwrap()),
        res.is_some() ==> (res.unwrap().used == 0 && res.unwrap().capacity == capacity && res.unwrap().reserved == reserved && res.unwrap().free_count == capacity),
{
    if block_size < WORD_SIZE
        || (block_size / WORD_SIZE) * WORD_SIZE != block_size
        || capacity > reserved
    {
        None
    } else {
        let state = if capacity == 0 {
            PageState::Full
        } else {
            PageState::Active
        };
        Some(PageMeta {
            kind,
            state,
            block_size,
            capacity,
            reserved,
            used: 0,
            free_count: capacity,
            local_free_count: 0,
            xthread_free_count: 0,
            retire_expire: 0,
        })
    }
}

/// Incrementally extends `capacity` by `extend` blocks up to `reserved` (`_mi_page_extend_free`).
pub fn page_extend_capacity(p: PageMeta, extend: usize) -> (res: Option<PageMeta>)
    ensures
        res.is_some() <==> (page_meta_wf(p) && (p.state == PageState::Active || p.state == PageState::Full) && extend > 0 && extend <= p.reserved - p.capacity),
        res.is_some() ==> page_meta_wf(res.unwrap()),
        res.is_some() ==> (res.unwrap().state == PageState::Active && res.unwrap().capacity == p.capacity + extend && res.unwrap().free_count == p.free_count + extend),
{
    let is_live = matches!(p.state, PageState::Active | PageState::Full);
    if !is_page_meta_wf(&p) || !is_live || extend == 0 || extend > p.reserved - p.capacity {
        None
    } else {
        Some(PageMeta {
            kind: p.kind,
            state: PageState::Active,
            block_size: p.block_size,
            capacity: p.capacity + extend,
            reserved: p.reserved,
            used: p.used,
            free_count: p.free_count + extend,
            local_free_count: p.local_free_count,
            xthread_free_count: p.xthread_free_count,
            retire_expire: 0,
        })
    }
}

/// Transitions `PageMeta` on a fast-path block allocation from `free`.
pub fn page_on_alloc(p: PageMeta) -> (res: Option<PageMeta>)
    ensures
        res.is_some() <==> (page_meta_wf(p) && p.state == PageState::Active && p.free_count > 0 && p.used < p.capacity),
        res.is_some() ==> page_meta_wf(res.unwrap()),
        res.is_some() ==> (res.unwrap().used == p.used + 1 && res.unwrap().free_count == p.free_count - 1),
        res.is_some() ==> (res.unwrap().capacity == p.capacity && res.unwrap().reserved == p.reserved && res.unwrap().block_size == p.block_size),
{
    let is_active = matches!(p.state, PageState::Active);
    if !is_page_meta_wf(&p) || !is_active || p.free_count == 0 || p.used >= p.capacity {
        None
    } else {
        let next_used = p.used + 1;
        let next_free = p.free_count - 1;
        let next_state = if next_used == p.capacity {
            PageState::Full
        } else {
            PageState::Active
        };
        Some(PageMeta {
            kind: p.kind,
            state: next_state,
            block_size: p.block_size,
            capacity: p.capacity,
            reserved: p.reserved,
            used: next_used,
            free_count: next_free,
            local_free_count: p.local_free_count,
            xthread_free_count: p.xthread_free_count,
            retire_expire: 0,
        })
    }
}

/// Transitions `PageMeta` on a same-thread block deallocation into `local_free`.
pub fn page_on_local_free(p: PageMeta) -> (res: Option<PageMeta>)
    ensures
        res.is_some() <==> (page_meta_wf(p) && (p.state == PageState::Active || p.state == PageState::Full) && p.used > 0),
        res.is_some() ==> page_meta_wf(res.unwrap()),
        res.is_some() ==> (res.unwrap().state == PageState::Active && res.unwrap().used == p.used - 1 && res.unwrap().local_free_count == p.local_free_count + 1),
{
    let is_live = matches!(p.state, PageState::Active | PageState::Full);
    if !is_page_meta_wf(&p) || !is_live || p.used == 0 {
        None
    } else {
        Some(PageMeta {
            kind: p.kind,
            state: PageState::Active,
            block_size: p.block_size,
            capacity: p.capacity,
            reserved: p.reserved,
            used: p.used - 1,
            free_count: p.free_count,
            local_free_count: p.local_free_count + 1,
            xthread_free_count: p.xthread_free_count,
            retire_expire: p.retire_expire,
        })
    }
}

/// Transitions `PageMeta` on a cross-thread block deallocation into `xthread_free`.
pub fn page_on_xthread_free(p: PageMeta) -> (res: Option<PageMeta>)
    ensures
        res.is_some() <==> (page_meta_wf(p) && (p.state == PageState::Active || p.state == PageState::Full || p.state == PageState::Abandoned) && p.used > 0),
        res.is_some() ==> page_meta_wf(res.unwrap()),
        res.is_some() ==> (res.unwrap().used == p.used - 1 && res.unwrap().xthread_free_count == p.xthread_free_count + 1),
{
    let is_allocatable = matches!(
        p.state,
        PageState::Active | PageState::Full | PageState::Abandoned
    );
    if !is_page_meta_wf(&p) || !is_allocatable || p.used == 0 {
        None
    } else {
        let next_state = match p.state {
            PageState::Abandoned => PageState::Abandoned,
            _ => PageState::Active,
        };
        Some(PageMeta {
            kind: p.kind,
            state: next_state,
            block_size: p.block_size,
            capacity: p.capacity,
            reserved: p.reserved,
            used: p.used - 1,
            free_count: p.free_count,
            local_free_count: p.local_free_count,
            xthread_free_count: p.xthread_free_count + 1,
            retire_expire: p.retire_expire,
        })
    }
}

/// Drains `local_free` and `xthread_free` in batch into `free` (`_mi_page_free_collect`).
pub fn page_collect_free(p: PageMeta) -> (res: Option<PageMeta>)
    ensures
        res.is_some() <==> (page_meta_wf(p) && (p.state == PageState::Active || p.state == PageState::Full)),
        res.is_some() ==> page_meta_wf(res.unwrap()),
        res.is_some() ==> (res.unwrap().local_free_count == 0 && res.unwrap().xthread_free_count == 0 && res.unwrap().free_count == p.free_count + p.local_free_count + p.xthread_free_count),
{
    let is_live = matches!(p.state, PageState::Active | PageState::Full);
    if !is_page_meta_wf(&p) || !is_live {
        None
    } else {
        let total_free = p.free_count + p.local_free_count + p.xthread_free_count;
        let next_state = if p.used == p.capacity && total_free == 0 {
            PageState::Full
        } else {
            PageState::Active
        };
        Some(PageMeta {
            kind: p.kind,
            state: next_state,
            block_size: p.block_size,
            capacity: p.capacity,
            reserved: p.reserved,
            used: p.used,
            free_count: total_free,
            local_free_count: 0,
            xthread_free_count: 0,
            retire_expire: p.retire_expire,
        })
    }
}

/// Advances retire hysteresis for an empty active page; retires once `retire_expire` reaches 0.
pub fn page_tick_retire(p: PageMeta) -> (res: Option<PageMeta>)
    ensures
        res.is_some() <==> (page_meta_wf(p) && p.state == PageState::Active && p.used == 0),
        res.is_some() ==> page_meta_wf(res.unwrap()),
        (res.is_some() && p.retire_expire == 0) ==> res.unwrap().state == PageState::Retired,
        (res.is_some() && p.retire_expire > 0) ==> (res.unwrap().state == PageState::Active && res.unwrap().retire_expire == p.retire_expire - 1),
{
    let is_active = matches!(p.state, PageState::Active);
    if !is_page_meta_wf(&p) || !is_active || p.used != 0 {
        None
    } else if p.retire_expire == 0 {
        Some(PageMeta {
            kind: p.kind,
            state: PageState::Retired,
            block_size: p.block_size,
            capacity: p.capacity,
            reserved: p.reserved,
            used: 0,
            free_count: p.free_count,
            local_free_count: p.local_free_count,
            xthread_free_count: p.xthread_free_count,
            retire_expire: 0,
        })
    } else {
        Some(PageMeta {
            kind: p.kind,
            state: PageState::Active,
            block_size: p.block_size,
            capacity: p.capacity,
            reserved: p.reserved,
            used: 0,
            free_count: p.free_count,
            local_free_count: p.local_free_count,
            xthread_free_count: p.xthread_free_count,
            retire_expire: p.retire_expire - 1,
        })
    }
}

/// Purges a retired page, resetting committed capacity and free counts to zero.
pub fn page_purge(p: PageMeta) -> (res: Option<PageMeta>)
    ensures
        res.is_some() <==> (page_meta_wf(p) && p.state == PageState::Retired),
        res.is_some() ==> page_meta_wf(res.unwrap()),
        res.is_some() ==> (res.unwrap().state == PageState::Purged && res.unwrap().used == 0 && res.unwrap().capacity == 0 && res.unwrap().free_count == 0 && res.unwrap().reserved == p.reserved),
{
    let is_retired = matches!(p.state, PageState::Retired);
    if !is_page_meta_wf(&p) || !is_retired {
        None
    } else {
        Some(PageMeta {
            kind: p.kind,
            state: PageState::Purged,
            block_size: p.block_size,
            capacity: 0,
            reserved: p.reserved,
            used: 0,
            free_count: 0,
            local_free_count: 0,
            xthread_free_count: 0,
            retire_expire: 0,
        })
    }
}

/// Abandons an active or full page when its owning thread exits.
pub fn page_abandon(p: PageMeta) -> (res: Option<PageMeta>)
    ensures
        res.is_some() <==> (page_meta_wf(p) && (p.state == PageState::Active || p.state == PageState::Full)),
        res.is_some() ==> page_meta_wf(res.unwrap()),
        res.is_some() ==> (res.unwrap().state == PageState::Abandoned && res.unwrap().used == p.used && res.unwrap().capacity == p.capacity),
{
    let is_live = matches!(p.state, PageState::Active | PageState::Full);
    if !is_page_meta_wf(&p) || !is_live {
        None
    } else {
        Some(PageMeta {
            kind: p.kind,
            state: PageState::Abandoned,
            block_size: p.block_size,
            capacity: p.capacity,
            reserved: p.reserved,
            used: p.used,
            free_count: p.free_count,
            local_free_count: p.local_free_count,
            xthread_free_count: p.xthread_free_count,
            retire_expire: p.retire_expire,
        })
    }
}

/// Reclaims an abandoned page into a thread heap, restoring `Active` or `Full`.
pub fn page_reclaim(p: PageMeta) -> (res: Option<PageMeta>)
    ensures
        res.is_some() <==> (page_meta_wf(p) && p.state == PageState::Abandoned),
        res.is_some() ==> page_meta_wf(res.unwrap()),
        res.is_some() ==> ((res.unwrap().state == PageState::Active || res.unwrap().state == PageState::Full) && res.unwrap().used == p.used && res.unwrap().capacity == p.capacity),
{
    let is_abandoned = matches!(p.state, PageState::Abandoned);
    if !is_page_meta_wf(&p) || !is_abandoned {
        None
    } else {
        let next_state = if p.used == p.capacity && p.free_count == 0 {
            PageState::Full
        } else {
            PageState::Active
        };
        Some(PageMeta {
            kind: p.kind,
            state: next_state,
            block_size: p.block_size,
            capacity: p.capacity,
            reserved: p.reserved,
            used: p.used,
            free_count: p.free_count,
            local_free_count: p.local_free_count,
            xthread_free_count: p.xthread_free_count,
            retire_expire: p.retire_expire,
        })
    }
}

} // verus!

verus! {

// ---------------------------------------------------------------------------
// 4. Hierarchical chunk bitmaps (src/arena/bitmap.c + bitmap-chunk.c)
// ---------------------------------------------------------------------------

/// Returns the chunk index (`< BITMAP_MAX_CHUNKS`) for `slice_idx`, or `None` if out of range.
#[inline]
pub fn bitmap_chunk_index(slice_idx: usize) -> (res: Option<usize>)
    ensures
        res.is_some() <==> slice_idx < ARENA_MAX_SLICES,
        res.is_some() ==> res.unwrap() < BITMAP_MAX_CHUNKS,
        res.is_some() ==> res.unwrap() == (slice_idx as int) / (BITMAP_CHUNK_BITS as int),
{
    if slice_idx >= ARENA_MAX_SLICES {
        None
    } else {
        Some(slice_idx / BITMAP_CHUNK_BITS)
    }
}

/// Returns the `u64` field index (`< BITMAP_CHUNK_FIELDS`) within a chunk for `slice_idx`.
#[inline]
pub fn bitmap_field_in_chunk(slice_idx: usize) -> (res: Option<usize>)
    ensures
        res.is_some() <==> slice_idx < ARENA_MAX_SLICES,
        res.is_some() ==> res.unwrap() < BITMAP_CHUNK_FIELDS,
        res.is_some() ==> res.unwrap() == ((slice_idx as int % BITMAP_CHUNK_BITS as int) / BITMAP_FIELD_BITS as int),
{
    if slice_idx >= ARENA_MAX_SLICES {
        None
    } else {
        Some((slice_idx % BITMAP_CHUNK_BITS) / BITMAP_FIELD_BITS)
    }
}

/// Returns the bit offset (`< 64`) within a `u64` bitmap field for `slice_idx`.
#[inline]
pub fn bitmap_bit_in_field(slice_idx: usize) -> (res: Option<u32>)
    ensures
        res.is_some() <==> slice_idx < ARENA_MAX_SLICES,
        res.is_some() ==> res.unwrap() < 64,
        res.is_some() ==> res.unwrap() == (slice_idx as int) % 64,
{
    if slice_idx >= ARENA_MAX_SLICES {
        None
    } else {
        Some((slice_idx % 64) as u32)
    }
}

/// Validates a contiguous slice range `[start, start + count)` against `total_slices <= ARENA_MAX_SLICES`.
#[inline]
pub fn bitmap_range_valid(start: usize, count: usize, total_slices: usize) -> (ok: bool)
    ensures
        ok <==> (total_slices <= ARENA_MAX_SLICES && count > 0 && start + count <= total_slices),
{
    total_slices <= ARENA_MAX_SLICES && count > 0 && start <= total_slices && count <= total_slices - start
}

/// Builds a `u64` mask with `count` contiguous bits starting at `start_bit`, or `None` if out of bounds.
#[inline]
pub fn bitmap_contiguous_mask(start_bit: u32, count: u32) -> (res: Option<u64>)
    ensures
        res.is_some() <==> (count > 0 && count <= 64 && start_bit < 64 && start_bit + count <= 64),
        res.is_some() ==> res.unwrap() != 0,
{
    if count == 0 || count > 64 || start_bit >= 64 || count > 64 - start_bit {
        None
    } else if count == 64 {
        Some(u64::MAX)
    } else {
        Some(((1u64 << count) - 1u64) << start_bit)
    }
}

/// Computes `1u64 << bit`, returning `None` if `bit >= 64`.
#[inline]
pub fn slice_bit_mask(bit: u32) -> (res: Option<u64>)
    ensures
        res.is_some() <==> bit < 64,
        res.is_some() ==> res.unwrap() == (1u64 << bit),
        res.is_some() ==> res.unwrap() != 0,
{
    if bit >= 64 {
        None
    } else {
        Some(1u64 << bit)
    }
}

/// Returns whether `bit` is set in `word`, or `None` if `bit >= 64`.
#[inline]
pub fn bitmap_is_set(word: u64, bit: u32) -> (res: Option<bool>)
    ensures
        res.is_some() <==> bit < 64,
        res.is_some() ==> res.unwrap() == ((word & (1u64 << bit)) != 0),
{
    if bit >= 64 {
        None
    } else {
        Some((word & (1u64 << bit)) != 0)
    }
}

/// Sets `bit` in `word`, or returns `None` if `bit >= 64`.
#[inline]
pub fn bitmap_set_bit(word: u64, bit: u32) -> (res: Option<u64>)
    ensures
        res.is_some() <==> bit < 64,
        res.is_some() ==> (res.unwrap() & (1u64 << bit)) != 0,
{
    if bit >= 64 {
        None
    } else {
        Some(word | (1u64 << bit))
    }
}

/// Clears `bit` in `word`, or returns `None` if `bit >= 64`.
#[inline]
pub fn bitmap_clear_bit(word: u64, bit: u32) -> (res: Option<u64>)
    ensures
        res.is_some() <==> bit < 64,
        res.is_some() ==> (res.unwrap() & (1u64 << bit)) == 0,
{
    if bit >= 64 {
        None
    } else {
        Some(word & !(1u64 << bit))
    }
}

/// Computes free slices from `capacity` and `committed` without underflow.
#[inline]
pub fn bitmap_free_slices(capacity: usize, committed: usize) -> (res: Option<usize>)
    ensures
        res.is_some() <==> (committed <= capacity && capacity <= ARENA_MAX_SLICES),
        res.is_some() ==> (res.unwrap() <= capacity && res.unwrap() + committed == capacity),
{
    if committed > capacity || capacity > ARENA_MAX_SLICES {
        None
    } else {
        Some(capacity - committed)
    }
}

} // verus!

verus! {

// ---------------------------------------------------------------------------
// 5. Time-based purge delay, high-water mark, and anti-overflow arithmetic
// ---------------------------------------------------------------------------

/// Computes the monotonic expiration timestamp (`now_ms + purge_delay_ms`) with saturation.
#[inline]
pub fn purge_expire_at(now_ms: u64, purge_delay_ms: u64) -> (expire_ms: u64)
    ensures
        expire_ms >= now_ms,
        now_ms + purge_delay_ms <= u64::MAX ==> expire_ms == now_ms + purge_delay_ms,
        now_ms + purge_delay_ms > u64::MAX ==> expire_ms == u64::MAX,
{
    if now_ms > u64::MAX - purge_delay_ms {
        u64::MAX
    } else {
        now_ms + purge_delay_ms
    }
}

/// Returns whether a delayed purge deadline (`expire_ms > 0`) has elapsed at `now_ms`.
#[inline]
pub fn should_purge(now_ms: u64, expire_ms: u64) -> (ready: bool)
    ensures
        ready <==> (expire_ms > 0 && now_ms >= expire_ms),
{
    expire_ms > 0 && now_ms >= expire_ms
}

/// Multiplies `count * block_size` returning `None` on overflow.
#[inline]
pub fn checked_mul_bytes(count: usize, block_size: usize) -> (res: Option<usize>)
    ensures
        res.is_some() ==> (res.unwrap() == count * block_size && res.unwrap() <= usize::MAX),
        res.is_none() ==> count * block_size > usize::MAX,
{
    count.checked_mul(block_size)
}

/// Computes an aligned layout size returning `None` if `align == 0` or on overflow.
#[inline]
pub fn checked_layout_size(size: usize, align: usize) -> (res: Option<usize>)
    ensures
        align == 0 ==> res.is_none(),
        res.is_some() ==> (align > 0 && res.unwrap() >= size && res.unwrap() % align == 0 && res.unwrap() - size < align),
        (align > 0 && res.is_none()) ==> size + align - 1 > usize::MAX,
{
    align_up(size, align)
}

/// Computes how many bytes to release when `current_retained` exceeds `high_water_mark`.
#[inline]
pub fn high_water_purge_target(
    current_retained: usize,
    high_water_mark: usize,
    purge_fraction_denom: usize,
) -> (release: usize)
    ensures
        release <= current_retained,
        (purge_fraction_denom == 0 || current_retained <= high_water_mark) ==> release == 0,
        (purge_fraction_denom > 0 && current_retained > high_water_mark) ==> release >= 1,
        (purge_fraction_denom > 0 && current_retained > high_water_mark) ==> current_retained - release < current_retained,
{
    if purge_fraction_denom == 0 || current_retained <= high_water_mark {
        0
    } else {
        let excess = current_retained - high_water_mark;
        let step = excess / purge_fraction_denom;
        if step == 0 {
            1
        } else {
            step
        }
    }
}

/// Rounds `size` up to the exact mimalloc v3 allocation size (`mi_good_size`), or `None` on overflow.
#[inline]
pub fn good_size(size: usize) -> (res: Option<usize>)
    ensures
        res.is_some() ==> res.unwrap() >= size,
{
    if size <= MAX_BIN_SIZE {
        let bin = bin_from_size(size);
        block_size_from_bin(bin)
    } else {
        align_up(size, ARENA_SLICE_SIZE)
    }
}

/// Advances a QSBR global epoch monotonically without wrapping (`qsbr.h`).
#[inline]
pub fn qsbr_epoch_advance(epoch: u64) -> (next: u64)
    ensures
        next >= epoch,
        epoch < u64::MAX ==> next == epoch + 1,
{
    if epoch == u64::MAX {
        u64::MAX
    } else {
        epoch + 1
    }
}

/// Returns whether a retired resource at `retire_epoch` can be reclaimed given `min_active_epoch`.
#[inline]
pub fn qsbr_can_reclaim(retire_epoch: u64, min_active_epoch: u64) -> (ok: bool)
    ensures
        ok <==> min_active_epoch > retire_epoch,
{
    min_active_epoch > retire_epoch
}

} // verus!

verus! {

/// Per-slot XOR mask used to encode free-list `next` pointers in `secure` mode.
pub open spec fn secure_key_mix(slot_addr: u64, key0: u64, key1: u64) -> u64 {
    key0 ^ ((slot_addr >> 3) ^ key1)
}

/// Encodes a free-list `next` pointer address using per-page random keys and slot address.
#[inline(always)]
pub fn secure_encode_next(next_addr: u64, slot_addr: u64, key0: u64, key1: u64) -> (encoded: u64)
    ensures
        encoded == (next_addr ^ secure_key_mix(slot_addr, key0, key1)),
{
    let mask = key0 ^ ((slot_addr >> 3) ^ key1);
    next_addr ^ mask
}

/// Decodes an encoded free-list `next` pointer address using per-page random keys and slot address.
#[inline(always)]
pub fn secure_decode_next(encoded: u64, slot_addr: u64, key0: u64, key1: u64) -> (decoded: u64)
    ensures
        decoded == (encoded ^ secure_key_mix(slot_addr, key0, key1)),
{
    let mask = key0 ^ ((slot_addr >> 3) ^ key1);
    encoded ^ mask
}

/// Validates that `ptr_addr` lies within `[page_data_start, page_data_end)`, has at least
/// `block_size` bytes remaining, and is aligned to `block_size` from `page_data_start`.
#[inline(always)]
pub fn secure_ptr_in_page_bounds(
    ptr_addr: u64,
    page_data_start: u64,
    page_data_end: u64,
    block_size: u64,
) -> (ok: bool)
    ensures
        ok ==> (
            block_size > 0
            && page_data_start <= ptr_addr
            && ptr_addr < page_data_end
            && (page_data_end - ptr_addr) >= block_size
            && (((ptr_addr - page_data_start) as u64) % block_size) == 0
        ),
{
    if block_size == 0 || ptr_addr < page_data_start || ptr_addr >= page_data_end {
        return false;
    }
    let remaining = page_data_end - ptr_addr;
    if remaining < block_size {
        return false;
    }
    let offset = ptr_addr - page_data_start;
    let rem = offset % block_size;
    rem == 0
}

/// SplitMix64 permutation for sampling and shuffling (not key generation).
#[inline]
pub fn sample_mix(input: u64) -> (out: u64)
    ensures out <= u64::MAX,
{
    let a = input.wrapping_add(0x9e3779b97f4a7c15u64);
    let b = (a ^ (a >> 30)).wrapping_mul(0xbf58476d1ce4e5b9u64);
    let c = (b ^ (b >> 27)).wrapping_mul(0x94d049bb133111ebu64);
    c ^ (c >> 31)
}

pub fn shuffle_index(draw: u64, length: usize) -> (idx: usize)
    ensures length > 0 ==> idx < length,
            length == 0 ==> idx == 0,
{
    if length == 0 { 0 } else { (draw as usize) % length }
}

/// Returns whether a guarded-sample trigger fires for `counter` at `sample_rate`.
#[inline(always)]
pub fn sample_guarded_should_trigger(counter: u64, sample_rate: u64) -> (trigger: bool)
    ensures
        sample_rate == 0 ==> !trigger,
        sample_rate > 0 ==> (trigger <==> ((counter % sample_rate) == 0)),
{
    if sample_rate == 0 {
        return false;
    }
    let rem = counter % sample_rate;
    rem == 0
}

/// Computes `(total_bytes, data_offset, guard_offset)` for a guarded allocation with a trailing
/// `NoAccess` guard OS page, checking all arithmetic against overflow.
pub fn sample_guarded_layout(
    header_size: usize,
    request_size: usize,
    os_page_size: usize,
) -> (res: Option<(usize, usize, usize)>)
    ensures
        res.is_some() ==> (
            os_page_size > 0
            && res.unwrap().1 >= header_size
            && res.unwrap().2 >= res.unwrap().1
            && (res.unwrap().2 - res.unwrap().1) >= request_size
            && res.unwrap().0 == res.unwrap().2 + os_page_size
        ),
{
    if os_page_size == 0 || header_size == 0 {
        return None;
    }
    // Check power-of-two OS page size
    if (os_page_size & (os_page_size - 1)) != 0 {
        return None;
    }
    if let Some(data_offset) = align_up(header_size, os_page_size) {
        let min_data = if request_size == 0 { os_page_size } else { request_size };
        if let Some(data_span) = align_up(min_data, os_page_size) {
            if let Some(guard_offset) = data_offset.checked_add(data_span) {
                if let Some(total_bytes) = guard_offset.checked_add(os_page_size) {
                    return Some((total_bytes, data_offset, guard_offset));
                }
            }
        }
    }
    None
}

} // verus!

verus! {

/// Clamps `val` to `[min_val, max_val]` when `min_val <= max_val`.
#[inline]
pub fn option_clamp(val: i64, min_val: i64, max_val: i64) -> (clamped: i64)
    ensures
        min_val <= max_val ==> (min_val <= clamped && clamped <= max_val),
{
    if min_val > max_val {
        val
    } else if val < min_val {
        min_val
    } else if val > max_val {
        max_val
    } else {
        val
    }
}

/// Saturating stat-counter update returning `(new_current, new_peak, new_total)`.
#[inline]
pub fn stat_counter_add(
    current: i64,
    peak: i64,
    total: i64,
    amount: i64,
) -> (res: (i64, i64, i64))
    ensures
        res.1 >= peak,
        res.1 >= res.0,
        amount >= 0 ==> res.2 >= total,
{
    let new_current = if amount >= 0 {
        if current > i64::MAX - amount {
            i64::MAX
        } else {
            current + amount
        }
    } else if current < i64::MIN - amount {
        i64::MIN
    } else {
        current + amount
    };
    let new_peak = if new_current > peak {
        new_current
    } else {
        peak
    };
    let new_total = if amount > 0 {
        if total > i64::MAX - amount {
            i64::MAX
        } else {
            total + amount
        }
    } else {
        total
    };
    (new_current, new_peak, new_total)
}

/// Evaluates whether byte-accumulated heap profiling should emit a sample for `sample_period`.
#[inline(always)]
pub fn profile_sample_should_trigger(
    bytes_accum: u64,
    sample_period: u64,
) -> (res: (bool, u64))
    ensures
        sample_period == 0 ==> (!res.0 && res.1 == 0),
        sample_period > 0 ==> (res.1 < sample_period && (res.0 <==> bytes_accum >= sample_period)),
{
    if sample_period == 0 {
        return (false, 0);
    }
    if bytes_accum >= sample_period {
        (true, bytes_accum % sample_period)
    } else {
        (false, bytes_accum)
    }
}

/// Returns the encoded protobuf varint byte length (`1..=10`) for `val`.
#[inline]
pub fn pprof_varint_len(val: u64) -> (len: usize)
    ensures
        1 <= len && len <= 10,
        val < 128 ==> len == 1,
{
    if val < 128 {
        1
    } else if val < (1u64 << 14) {
        2
    } else if val < (1u64 << 21) {
        3
    } else if val < (1u64 << 28) {
        4
    } else if val < (1u64 << 35) {
        5
    } else if val < (1u64 << 42) {
        6
    } else if val < (1u64 << 49) {
        7
    } else if val < (1u64 << 56) {
        8
    } else if val < (1u64 << 63) {
        9
    } else {
        10
    }
}


/// Translate a chunk, word and bit back to the bounded slice index.
#[inline]
pub fn bitmap_slice_from_parts(chunk: usize, field: usize, bit: usize) -> (res: Option<usize>)
    ensures
        res.is_some() <==> (chunk < BITMAP_MAX_CHUNKS && field < BITMAP_CHUNK_FIELDS && bit < 64),
        res.is_some() ==> res.unwrap() < ARENA_MAX_SLICES,
        res.is_some() ==> res.unwrap() == chunk * BITMAP_CHUNK_BITS + field * 64 + bit,
{
    if chunk >= BITMAP_MAX_CHUNKS || field >= BITMAP_CHUNK_FIELDS || bit >= 64 {
        None
    } else {
        Some(chunk * BITMAP_CHUNK_BITS + field * 64 + bit)
    }
}

/// Zero means that no pending deadline is currently scheduled.
#[inline]
pub fn earlier_deadline(old: u64, candidate: u64) -> (at: u64)
    ensures
        at == 0 <==> (old == 0 && candidate == 0),
        at == old || at == candidate,
        old > 0 ==> at <= old,
        candidate > 0 ==> at <= candidate,
{
    if old == 0 || (candidate > 0 && candidate < old) { candidate } else { old }
}

/// Geometric reservation policy, capped at 2 GiB.
pub fn arena_growth_slices(index: usize) -> (n: usize)
    ensures 512 <= n <= ARENA_MAX_SLICES,
        index == 0 ==> n == 512,
        index >= 6 ==> n == ARENA_MAX_SLICES,
{
    match index {
        0 => 512, 1 => 1024, 2 => 2048, 3 => 4096,
        4 => 8192, 5 => 16384, _ => 32768,
    }
}

pub fn retire_tick(remaining: u8) -> (next: u8)
    ensures remaining == 0 ==> next == 0,
        remaining > 0 ==> next == remaining - 1,
{
    if remaining == 0 { 0 } else { remaining - 1 }
}

pub fn page_map_directory(l1: usize) -> (pair: Option<(usize, usize)>)
    ensures pair.is_some() <==> l1 < PAGE_MAP_L1_COUNT,
        pair.is_some() ==> (pair.unwrap().0 < 1024 && pair.unwrap().1 < 512 && pair.unwrap().0 * 512 + pair.unwrap().1 == l1),
{
    if l1 >= PAGE_MAP_L1_COUNT { None } else { Some((l1 / 512, l1 % 512)) }
}

/// Place an aligned object in a half-open gap after its intrusive header.
pub fn arena_gap(start:usize, limit:usize, header:usize, size:usize, align:usize) -> (p:Option<usize>)
    ensures p.is_some() ==> (p.unwrap() >= start + header && p.unwrap() + size <= limit
        && align > 0 && p.unwrap() % align == 0),
{
    if start > usize::MAX - header { return None; }
    match align_up(start + header, align) {
        Some(addr) if addr <= limit && size <= limit - addr => Some(addr),
        _ => None,
    }
}

/// Place an aligned object at `(p + offset) % align == 0` in a half-open gap after its intrusive header.
pub fn arena_gap_at(
    start: usize,
    limit: usize,
    header: usize,
    size: usize,
    align: usize,
    offset: usize,
) -> (p: Option<usize>)
    ensures
        p.is_some() ==> (
            p.unwrap() >= start + header
            && p.unwrap() + size <= limit
            && align > 0
            && (p.unwrap() + (offset % align)) % (align as int) == 0
        ),
{
    if align == 0 || (align & (align - 1)) != 0 {
        return None;
    }
    let off = offset % align;
    if off == 0 {
        return arena_gap(start, limit, header, size, align);
    }
    if start > usize::MAX - header {
        return None;
    }
    let min_p = start + header;
    if min_p > usize::MAX - off {
        return None;
    }
    match align_up(min_p + off, align) {
        Some(aligned) => {
            let p = aligned - off;
            if p <= limit && size <= limit - p {
                Some(p)
            } else {
                None
            }
        }
        None => None,
    }
}

} // verus!

/// Uninitialized-fill byte pattern for debug mode (`MI_DEBUG_UNINIT`).
pub const DEBUG_UNINIT_BYTE: u8 = 0xD0;

/// Freed-fill byte pattern for debug mode (`MI_DEBUG_FREED`).
pub const DEBUG_FREED_BYTE: u8 = 0xDF;

/// Canary size in bytes for trailing allocation padding.
pub const PADDING_CANARY_SIZE: usize = 8;

/// Maximum supported `secure` hardening level (`0..=4`).
pub const MAX_SECURE_LEVEL: u8 = 4;

/// Windows TEB `TlsSlots[64]` base offset on x86_64/aarch64.
pub const TEB_TLS_SLOTS_OFFSET: usize = 0x1480;

/// Number of inline `TlsSlots` entries in the Windows TEB.
pub const TEB_TLS_SLOT_COUNT: u32 = 64;

verus! {

/// Clamps a configured `secure` level into `0..=MAX_SECURE_LEVEL`.
#[inline]
pub fn secure_level_clamp(level: i64) -> (clamped: u8)
    ensures
        clamped <= MAX_SECURE_LEVEL,
        level <= 0 ==> clamped == 0,
        level >= 4 ==> clamped == 4,
{
    if level <= 0 {
        0
    } else if level >= 4 {
        4
    } else {
        level as u8
    }
}

/// Computes `(usable_bytes, guard_offset)` for a page with a trailing OS guard page.
#[inline]
pub fn secure_page_guard_layout(page_bytes: usize, os_page_size: usize) -> (res: Option<(usize, usize)>)
    ensures
        res.is_some() ==> (
            res.unwrap().0 == res.unwrap().1
            && res.unwrap().0 >= os_page_size
            && res.unwrap().1 + os_page_size == page_bytes
        ),
{
    if os_page_size == 0 || (os_page_size & (os_page_size - 1)) != 0 {
        return None;
    }
    if !page_bytes.is_multiple_of(os_page_size) || os_page_size > page_bytes / 2 {
        return None;
    }
    let usable = page_bytes - os_page_size;
    Some((usable, usable))
}

/// Returns the usable payload size when `padding_bytes` are reserved at the end of a block.
#[inline(always)]
pub fn padding_usable_size(block_size: usize, padding_bytes: usize) -> (res: Option<usize>)
    ensures
        res.is_some() <==> block_size > padding_bytes,
        res.is_some() ==> res.unwrap() == block_size - padding_bytes,
{
    if block_size <= padding_bytes {
        None
    } else {
        Some(block_size - padding_bytes)
    }
}

/// Derives a non-zero 64-bit padding canary from block address, block size, and per-page keys.
#[inline(always)]
pub fn padding_canary_value(block_addr: u64, block_size: u64, key0: u64, key1: u64) -> (canary: u64)
    ensures
        canary != 0,
{
    let mixed = block_addr
        ^ block_size
        ^ (block_size >> 17)
        ^ key0
        ^ key1
        ^ (key1 >> 23);
    let raw = sample_mix(mixed) | 1u64;
    if raw == 0 {
        1
    } else {
        raw
    }
}

/// Converts a KiB option value into bytes, clamping non-positive values to `0` and saturating on overflow.
#[inline]
pub fn option_kib_to_bytes(kib: i64) -> (bytes: usize)
    ensures
        kib <= 0 ==> bytes == 0,
{
    if kib <= 0 {
        return 0;
    }
    let val = kib as usize;
    let max_kib = usize::MAX / 1024;
    if val > max_kib {
        usize::MAX
    } else {
        val * 1024
    }
}

/// Checks whether `size` falls within `[min_size, max_size]` (treating `max_size == 0` as unbounded).
#[inline(always)]
pub fn guarded_size_in_range(size: usize, min_size: usize, max_size: usize) -> (in_range: bool)
    ensures
        in_range <==> (size >= min_size && (max_size == 0 || size <= max_size)),
{
    size >= min_size && (max_size == 0 || size <= max_size)
}

/// Returns the byte offset of inline TEB TLS slot `slot` when `slot < TEB_TLS_SLOT_COUNT`.
#[inline(always)]
pub fn teb_tls_slot_offset(slot: u32) -> (off: Option<usize>)
    ensures
        off.is_some() <==> slot < TEB_TLS_SLOT_COUNT,
        off.is_some() ==> off.unwrap() == TEB_TLS_SLOTS_OFFSET + (slot as usize) * 8,
{
    if slot >= TEB_TLS_SLOT_COUNT {
        None
    } else {
        Some(TEB_TLS_SLOTS_OFFSET + (slot as usize) * 8)
    }
}

/// Computes the interior byte delta within a block of `block_size` bytes at `block_addr`
/// so that `(block_addr + delta + offset) % align == 0` and `delta + req_size <= block_size`.
#[inline]
pub fn aligned_at_interior_offset(
    block_addr: usize,
    block_size: usize,
    req_size: usize,
    align: usize,
    offset: usize,
) -> (delta: Option<usize>)
    ensures
        delta.is_some() ==> (
            align > 0
                && delta.unwrap() < align
                && req_size <= block_size
                && delta.unwrap() + req_size <= block_size
        ),
{
    if align == 0 || req_size > block_size {
        return None;
    }
    let a = block_addr % align;
    let b = offset % align;
    let rem = if a >= align - b {
        a - (align - b)
    } else {
        a + b
    };
    let d = if rem == 0 { 0 } else { align - rem };
    if d <= block_size - req_size {
        Some(d)
    } else {
        None
    }
}

/// Resolves an arbitrary pointer `ptr_addr` inside `[page_data_start, page_data_end)`
/// to the starting address of its enclosing `block_size` slot.
#[inline]
pub fn page_block_start(
    ptr_addr: usize,
    page_data_start: usize,
    page_data_end: usize,
    block_size: usize,
) -> (start: Option<usize>)
    ensures
        start.is_some() ==> (
            block_size > 0
                && page_data_start <= start.unwrap()
                && start.unwrap() <= ptr_addr
                && ptr_addr - start.unwrap() < block_size
                && start.unwrap() + block_size <= page_data_end
        ),
{
    if block_size == 0
        || page_data_start > page_data_end
        || ptr_addr < page_data_start
        || ptr_addr >= page_data_end
    {
        return None;
    }
    let diff = ptr_addr - page_data_start;
    let rem = diff % block_size;
    if rem > diff || rem >= block_size {
        return None;
    }
    let base = ptr_addr - rem;
    if page_data_end - base >= block_size {
        Some(base)
    } else {
        None
    }
}

} // verus!
