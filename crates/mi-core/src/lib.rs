//! Pure, formally verified core for the `vzalloc` allocator (`mimalloc` v3.7.3 geometry).
#![no_std]
#![forbid(unsafe_code)]
#![recursion_limit = "512"]

pub mod recip;
pub mod verified;
pub use recip::div_by_bin_block_size;
pub use verified::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_classes_match_mimalloc_v3_bins() {
        assert_eq!(block_size_from_bin(BIN_EMPTY), None);
        assert_eq!(block_size_from_bin(BIN_HUGE), None);
        assert_eq!(block_size_from_bin(BIN_FULL), None);

        // Bins 1..=8 are exact 8-byte multiples: 8, 16, 24, 32, 40, 48, 56, 64.
        for bin in 1..=8 {
            assert_eq!(block_size_from_bin(bin), Some(bin * WORD_SIZE));
        }

        for bin in 1..BIN_HUGE {
            let bsize = block_size_from_bin(bin).expect("valid bin");
            assert!(bsize >= WORD_SIZE);
            assert_eq!(bsize % WORD_SIZE, 0);
            assert!(bsize <= BIN_TABLE_MAX_SIZE);
            let selected = match bin {
                _ if bsize > MAX_BIN_SIZE => BIN_SINGLETON,
                3 | 5 | 7 if !TIGHT_SMALL_BINS => bin + 1,
                _ => bin,
            };
            assert_eq!(bin_from_size(bsize), selected);
            if bin + 1 < BIN_HUGE {
                assert!(bsize < block_size_from_bin(bin + 1).expect("next bin"));
            }
        }
        assert_eq!(block_size_from_bin(BIN_HUGE - 1), Some(BIN_TABLE_MAX_SIZE));
    }

    #[test]
    fn singleton_boundary() {
        let (limit, last) = if cfg!(feature = "large-pages") {
            (524_288, 60)
        } else {
            (81_920, 49)
        };
        assert_eq!(MEDIUM_OBJ_SIZE_MAX, 81_920);
        assert_eq!(MAX_BIN_SIZE, limit);
        assert_eq!(bin_from_size(limit - 1), last);
        assert_eq!(bin_from_size(limit), last);
        assert_eq!(block_size_from_bin(last), Some(limit));
        assert_eq!(bin_from_size(81_921), if last == 49 { 73 } else { 50 });
        assert_eq!(bin_from_size(524_289), 73);
        assert_eq!(bin_from_size(BIN_TABLE_MAX_SIZE), 73);
        assert_eq!(bin_from_size(MAX_BIN_SIZE + 1), BIN_HUGE);
        assert_eq!(bin_from_size(usize::MAX), BIN_HUGE);
    }

    #[test]
    fn small_bins_match_mimalloc_align2w() {
        // Direct lookup uses word indices even when multiple entries share a queue.
        for size in 0usize..=65 {
            let (bin, bytes) = match size {
                0..=8 => (1, 8),
                9..=16 => (2, 16),
                17..=24 if TIGHT_SMALL_BINS => (3, 24),
                17..=32 => (4, 32),
                33..=40 if TIGHT_SMALL_BINS => (5, 40),
                33..=48 => (6, 48),
                49..=56 if TIGHT_SMALL_BINS => (7, 56),
                49..=64 => (8, 64),
                _ => (9, 80),
            };
            assert_eq!(direct_page_index(size), Some(size.div_ceil(WORD_SIZE)));
            assert_eq!(bin_from_size(size), bin, "size={size}");
            assert_eq!(block_size_from_bin(bin), Some(bytes));
        }
    }

    #[test]
    fn size_classes_direct_table_and_monotonicity() {
        assert_eq!(direct_page_index(0), Some(0));
        assert_eq!(direct_page_index(1), Some(1));
        assert_eq!(direct_page_index(8), Some(1));
        assert_eq!(direct_page_index(24), Some(3));
        assert_eq!(direct_page_index(SMALL_SIZE_MAX), Some(SMALL_WSIZE_MAX));
        assert_eq!(direct_page_index(SMALL_SIZE_MAX + 1), None);
        assert_eq!(wsize_from_size(usize::MAX), None);
        assert_eq!(wsize_from_size(usize::MAX - 7), Some(usize::MAX / 8));

        let mut prev_bsize = 0usize;
        let mut s = 0usize;
        while s <= MAX_BIN_SIZE {
            let bin = bin_from_size(s);
            assert!((1..BIN_HUGE).contains(&bin));
            let bsize = block_size_from_bin(bin).expect("valid bin");
            assert!(bsize >= s);
            assert!(bsize >= prev_bsize);
            prev_bsize = bsize;
            s = if s < 512 {
                s + 1
            } else if s < 65_536 {
                s + 127
            } else {
                s + 8_191
            };
        }
    }

    #[test]
    fn align_up_and_page_map_geometry() {
        assert_eq!(align_up(16, 0), None);
        assert_eq!(align_up(0, 16), Some(0));
        assert_eq!(align_up(1, 16), Some(16));
        assert_eq!(align_up(17, 16), Some(32));
        assert_eq!(align_up(usize::MAX, 2), None);

        let l1_span = PAGE_MAP_L1_SPAN as u64;
        let slice_sz = ARENA_SLICE_SIZE as u64;
        assert_eq!(page_map_l1_index(0), Some(0));
        assert_eq!(page_map_l1_index(l1_span - 1), Some(0));
        assert_eq!(page_map_l1_index(l1_span), Some(1));
        assert_eq!(
            page_map_l1_index(PAGE_MAP_MAX_ADDR - 1),
            Some(PAGE_MAP_L1_COUNT - 1)
        );
        assert_eq!(page_map_l1_index(PAGE_MAP_MAX_ADDR), None);

        assert_eq!(page_map_l2_index(0), 0);
        assert_eq!(page_map_l2_index(slice_sz), 1);
        assert_eq!(page_map_l2_index(l1_span - 1), PAGE_MAP_SUB_COUNT - 1);
        assert_eq!(page_map_l2_index(l1_span), 0);

        assert_eq!(arena_slice_align_down(ARENA_SLICE_SIZE + 123), ARENA_SLICE_SIZE);
        assert_eq!(arena_slice_index(0x1000_0000, 0x1000_0000, 16), Some(0));
        assert_eq!(
            arena_slice_index(0x1000_0000, 0x1000_0000 + ARENA_SLICE_SIZE * 3, 16),
            Some(3)
        );
        assert_eq!(
            arena_slice_index(0x1000_0000, 0x1000_0000 + ARENA_SLICE_SIZE * 16, 16),
            None
        );
    }

    #[test]
    fn page_meta_v3_lifecycle() {
        assert_eq!(page_meta_new(PageKind::Small, 4, 2, 4), None);
        assert_eq!(page_meta_new(PageKind::Small, 12, 2, 4), None);
        assert_eq!(page_meta_new(PageKind::Small, 32, 5, 4), None);

        let p0 = page_meta_new(PageKind::Small, 32, 1, 2).expect("valid meta");
        let p_ext = page_extend_capacity(p0, 1).expect("extend capacity");
        assert_eq!(p_ext.capacity, 2);
        assert_eq!(p_ext.free_count, 2);
        assert_eq!(page_extend_capacity(p_ext, 1), None);

        let p1 = page_on_alloc(p_ext).expect("alloc 1");
        let p2 = page_on_alloc(p1).expect("alloc 2");
        assert_eq!(p2.state, PageState::Full);
        assert_eq!(p2.used, 2);

        let p_local = page_on_local_free(p2).expect("local free");
        assert_eq!(p_local.state, PageState::Active);
        assert_eq!(p_local.local_free_count, 1);

        let p_xthread = page_on_xthread_free(p_local).expect("xthread free");
        assert_eq!(p_xthread.used, 0);
        assert_eq!(p_xthread.xthread_free_count, 1);

        let mut p_collected = page_collect_free(p_xthread).expect("collect");
        assert_eq!(p_collected.local_free_count, 0);
        assert_eq!(p_collected.xthread_free_count, 0);
        assert_eq!(p_collected.free_count, 2);

        p_collected.retire_expire = 1;
        let p_tick1 = page_tick_retire(p_collected).expect("tick 1");
        assert_eq!(p_tick1.state, PageState::Active);
        assert_eq!(p_tick1.retire_expire, 0);

        let p_retired = page_tick_retire(p_tick1).expect("retire");
        assert_eq!(p_retired.state, PageState::Retired);

        let p_purged = page_purge(p_retired).expect("purge");
        assert_eq!(p_purged.state, PageState::Purged);
        assert_eq!(p_purged.capacity, 0);
        assert_eq!(page_reclaim(p_purged), None);
    }

    #[test]
    fn hierarchical_bitmaps_and_purge_delay() {
        assert_eq!(bitmap_chunk_index(0), Some(0));
        assert_eq!(bitmap_chunk_index(512), Some(1));
        assert_eq!(bitmap_field_in_chunk(512 + 64), Some(1));
        assert_eq!(bitmap_bit_in_field(512 + 64 + 7), Some(7));
        assert_eq!(bitmap_chunk_index(ARENA_MAX_SLICES), None);

        assert!(bitmap_range_valid(0, 8, 64));
        assert!(!bitmap_range_valid(60, 8, 64));
        assert_eq!(bitmap_contiguous_mask(0, 64), Some(u64::MAX));
        assert_eq!(bitmap_contiguous_mask(4, 4), Some(0xF0));
        assert_eq!(bitmap_contiguous_mask(60, 5), None);
        assert_eq!(bitmap_contiguous_mask(0, 0), None);

        let mut word = 0u64;
        for b in 0..64u32 {
            assert_eq!(bitmap_is_set(word, b), Some(false));
            word = bitmap_set_bit(word, b).expect("set");
            assert_eq!(bitmap_is_set(word, b), Some(true));
            word = bitmap_clear_bit(word, b).expect("clear");
            assert_eq!(bitmap_is_set(word, b), Some(false));
        }
        assert_eq!(slice_bit_mask(64), None);
        assert_eq!(bitmap_free_slices(1024, 256), Some(768));

        assert_eq!(purge_expire_at(100, 10), 110);
        assert_eq!(purge_expire_at(u64::MAX - 5, 10), u64::MAX);
        assert!(!should_purge(100, 0));
        assert!(!should_purge(109, 110));
        assert!(should_purge(110, 110));
        assert_eq!(checked_mul_bytes(16, 64), Some(1024));
        assert_eq!(checked_layout_size(33, 16), Some(48));
        assert_eq!(high_water_purge_target(120, 100, 4), 5);
        assert_eq!(good_size(0), Some(8));
        assert_eq!(good_size(24), Some(if TIGHT_SMALL_BINS { 24 } else { 32 }));
        assert_eq!(good_size(MAX_BIN_SIZE), Some(MAX_BIN_SIZE));
        assert!(good_size(MAX_BIN_SIZE + 1).unwrap() > MAX_BIN_SIZE);
        assert_eq!(qsbr_epoch_advance(1), 2);
        assert_eq!(qsbr_epoch_advance(u64::MAX), u64::MAX);
        assert!(!qsbr_can_reclaim(5, 5));
        assert!(qsbr_can_reclaim(5, 6));
    }

    #[test]
    fn reciprocal_division_exact_for_all_bins() {
        assert_eq!(div_by_bin_block_size(100, BIN_EMPTY), None);
        assert_eq!(div_by_bin_block_size(100, BIN_HUGE), None);
        for bin in 1..BIN_HUGE {
            let bsize = block_size_from_bin(bin).expect("valid bin") as u32;
            for offset in [0u32, 1, bsize - 1, bsize, bsize + 1, bsize * 17 + 3, 65_535, 1_048_575] {
                assert_eq!(
                    div_by_bin_block_size(offset, bin),
                    Some(offset / bsize),
                    "mismatch for bin={bin}, bsize={bsize}, offset={offset}"
                );
            }
        }
    }

    #[test]
    fn secure_freelist_and_sample_guarded_math() {
        let k0 = 0xDEAD_BEEF_CAFE_BABEu64;
        let k1 = 0x0123_4567_89AB_CDEFu64;
        let slot = 0x0000_7FFF_0010_0040u64;
        for next in [0u64, 0x0000_7FFF_0010_0080u64, u64::MAX] {
            let enc = secure_encode_next(next, slot, k0, k1);
            assert_ne!(enc, next);
            assert_eq!(secure_decode_next(enc, slot, k0, k1), next);
        }

        let start = 0x1000_0000u64;
        let end = 0x1001_0000u64;
        let bsize = 64u64;
        assert!(secure_ptr_in_page_bounds(start, start, end, bsize));
        assert!(secure_ptr_in_page_bounds(end - bsize, start, end, bsize));
        assert!(!secure_ptr_in_page_bounds(start + 8, start, end, bsize));
        assert!(!secure_ptr_in_page_bounds(end, start, end, bsize));
        assert!(!secure_ptr_in_page_bounds(end - 32, start, end, bsize));
        assert!(!secure_ptr_in_page_bounds(start, start, end, 0));

        assert!(!sample_guarded_should_trigger(0, 0));
        assert!(sample_guarded_should_trigger(0, 100));
        assert!(!sample_guarded_should_trigger(1, 100));
        assert!(sample_guarded_should_trigger(100, 100));

        let (total, data_off, guard_off) =
            sample_guarded_layout(256, 100, 4096).expect("valid guarded layout");
        assert_eq!(data_off, 4096);
        assert_eq!(guard_off, 8192);
        assert_eq!(total, 12288);
        assert_eq!(sample_guarded_layout(256, 100, 4095), None);
        assert_eq!(sample_guarded_layout(256, usize::MAX, 4096), None);
    }

    #[test]
    fn options_stats_profile_and_pprof_math() {
        assert_eq!(option_clamp(5, 0, 10), 5);
        assert_eq!(option_clamp(-3, 0, 10), 0);
        assert_eq!(option_clamp(42, 0, 10), 10);
        assert_eq!(option_clamp(99, 10, 5), 99);

        let (c1, p1, t1) = stat_counter_add(0, 0, 0, 128);
        assert_eq!((c1, p1, t1), (128, 128, 128));
        let (c2, p2, t2) = stat_counter_add(c1, p1, t1, -64);
        assert_eq!((c2, p2, t2), (64, 128, 128));
        let (c3, p3, t3) = stat_counter_add(i64::MAX - 10, i64::MAX - 10, i64::MAX - 10, 100);
        assert_eq!((c3, p3, t3), (i64::MAX, i64::MAX, i64::MAX));
        let (c4, _, _) = stat_counter_add(i64::MIN + 5, 0, 0, -20);
        assert_eq!(c4, i64::MIN);

        assert_eq!(profile_sample_should_trigger(1024, 0), (false, 0));
        assert_eq!(profile_sample_should_trigger(512, 1024), (false, 512));
        assert_eq!(profile_sample_should_trigger(1024, 1024), (true, 0));
        assert_eq!(profile_sample_should_trigger(2500, 1024), (true, 452));

        assert_eq!(pprof_varint_len(0), 1);
        assert_eq!(pprof_varint_len(127), 1);
        assert_eq!(pprof_varint_len(128), 2);
        assert_eq!(pprof_varint_len(16_383), 2);
        assert_eq!(pprof_varint_len(16_384), 3);
        assert_eq!(pprof_varint_len(u64::MAX), 10);
    }

    #[test]
    fn aligned_at_interior_and_page_block_start_math() {
        assert_eq!(aligned_at_interior_offset(0x1000, 128, 48, 64, 8), Some(56));
        assert_eq!((0x1000usize + 56 + 8) % 64, 0);
        assert_eq!(aligned_at_interior_offset(0x1000, 64, 48, 64, 8), None);
        assert_eq!(aligned_at_interior_offset(0x1000, 128, 48, 0, 8), None);
        assert_eq!(aligned_at_interior_offset(0x1000, 32, 48, 16, 0), None);
        assert_eq!(aligned_at_interior_offset(usize::MAX - 10, 128, 32, 64, usize::MAX - 3).map(|d| (usize::MAX - 10).wrapping_add(d).wrapping_add(usize::MAX - 3) % 64), Some(0));

        let start = 0x1000_0000usize;
        let end = start + 64 * 10;
        assert_eq!(page_block_start(start, start, end, 64), Some(start));
        assert_eq!(page_block_start(start + 56, start, end, 64), Some(start));
        assert_eq!(page_block_start(start + 127, start, end, 64), Some(start + 64));
        assert_eq!(page_block_start(end - 1, start, end, 64), Some(end - 64));
        assert_eq!(page_block_start(end, start, end, 64), None);
        assert_eq!(page_block_start(start - 1, start, end, 64), None);
        assert_eq!(page_block_start(start, start, end, 0), None);
    }

    #[test]
    fn direct_page_range_partitions_small_sizes() {
        assert_eq!(direct_page_range_for_bin(0), None);
        if TIGHT_SMALL_BINS {
            assert_eq!(direct_page_range_for_bin(3), Some((3, 3)));
            assert_eq!(direct_page_range_for_bin(5), Some((5, 5)));
            assert_eq!(direct_page_range_for_bin(7), Some((7, 7)));
        } else {
            assert_eq!(direct_page_range_for_bin(3), None);
            assert_eq!(direct_page_range_for_bin(5), None);
            assert_eq!(direct_page_range_for_bin(7), None);
        }
        assert_eq!(direct_page_range_for_bin(25), None);

        for size in 0..=SMALL_SIZE_MAX {
            let bin = bin_from_size(size);
            let w = direct_page_index(size).expect("small size has direct index");
            let (start_w, end_w) =
                direct_page_range_for_bin(bin).expect("active small bin has direct range");
            assert!(
                (start_w..=end_w).contains(&w),
                "size={size}, bin={bin}, w={w}, range=({start_w}..={end_w})"
            );
        }

        let mut covered = [false; PAGES_DIRECT];
        for bin in 1..BIN_HUGE {
            if let Some((start_w, end_w)) = direct_page_range_for_bin(bin) {
                assert!(start_w <= end_w);
                assert!(end_w < PAGES_DIRECT);
                for slot in &mut covered[start_w..=end_w] {
                    assert!(!*slot, "overlapping direct range at bin={bin}");
                    *slot = true;
                }
            }
        }
        assert!(covered.into_iter().all(|c| c), "hole in pages_direct coverage");
    }

    #[test]
    fn arena_gap_at_alignment_and_bounds() {
        assert_eq!(arena_gap_at(0x1000, 0x2000, 64, 32, 0, 8), None);
        assert_eq!(arena_gap_at(0x1000, 0x2000, 64, 32, 3, 8), None);
        assert_eq!(arena_gap_at(usize::MAX - 10, usize::MAX, 32, 8, 16, 4), None);

        let p0 = arena_gap_at(0x1000, 0x2000, 64, 32, 64, 0).expect("offset 0");
        assert!(p0 >= 0x1000 + 64 && p0 + 32 <= 0x2000);
        assert_eq!(p0 % 64, 0);

        let p1 = arena_gap_at(0x1000, 0x2000, 64, 32, 64, 16).expect("non-zero offset");
        assert!(p1 >= 0x1000 + 64 && p1 + 32 <= 0x2000);
        assert_eq!((p1 + 16) % 64, 0);

        let p2 = arena_gap_at(0x1000, 0x2000, 64, 32, 64, 80).expect("offset > align");
        assert_eq!(p2, p1);

        assert_eq!(arena_gap_at(0x1000, 0x1050, 64, 32, 64, 16), None);
    }

    #[test]
    fn secure_guard_padding_and_canary_math() {
        assert_eq!(DEBUG_UNINIT_BYTE, 0xD0);
        assert_eq!(DEBUG_FREED_BYTE, 0xDF);
        assert_eq!(PADDING_CANARY_SIZE, 8);
        assert_eq!(MAX_SECURE_LEVEL, 4);

        assert_eq!(secure_level_clamp(i64::MIN), 0);
        assert_eq!(secure_level_clamp(0), 0);
        assert_eq!(secure_level_clamp(2), 2);
        assert_eq!(secure_level_clamp(4), 4);
        assert_eq!(secure_level_clamp(i64::MAX), 4);

        assert_eq!(secure_page_guard_layout(65_536, 0), None);
        assert_eq!(secure_page_guard_layout(65_536, 4097), None);
        assert_eq!(secure_page_guard_layout(65_537, 4096), None);
        assert_eq!(secure_page_guard_layout(4096, 4096), None);
        assert_eq!(
            secure_page_guard_layout(65_536, 4096),
            Some((61_440, 61_440))
        );

        assert_eq!(padding_usable_size(0, 8), None);
        assert_eq!(padding_usable_size(8, 8), None);
        assert_eq!(padding_usable_size(32, 8), Some(24));

        let c1 = padding_canary_value(0x1000, 64, 0xDEAD_BEEF, 0xCAFE_BABE);
        let c2 = padding_canary_value(0x1040, 64, 0xDEAD_BEEF, 0xCAFE_BABE);
        assert_ne!(c1, 0);
        assert_ne!(c2, 0);
        assert_ne!(c1, c2);
    }

    #[test]
    fn options_kib_guarded_range_and_teb_offset() {
        assert_eq!(TEB_TLS_SLOTS_OFFSET, 0x1480);
        assert_eq!(TEB_TLS_SLOT_COUNT, 64);

        assert_eq!(option_kib_to_bytes(i64::MIN), 0);
        assert_eq!(option_kib_to_bytes(-1), 0);
        assert_eq!(option_kib_to_bytes(0), 0);
        assert_eq!(option_kib_to_bytes(1), 1024);
        assert_eq!(option_kib_to_bytes(64), 65_536);
        assert_eq!(option_kib_to_bytes(i64::MAX), usize::MAX);

        assert!(!guarded_size_in_range(7, 8, 64));
        assert!(guarded_size_in_range(8, 8, 64));
        assert!(guarded_size_in_range(64, 8, 64));
        assert!(!guarded_size_in_range(65, 8, 64));
        assert!(guarded_size_in_range(usize::MAX, 8, 0));
        assert!(!guarded_size_in_range(0, 8, 0));

        assert_eq!(teb_tls_slot_offset(0), Some(0x1480));
        assert_eq!(teb_tls_slot_offset(1), Some(0x1488));
        assert_eq!(teb_tls_slot_offset(63), Some(0x1480 + 63 * 8));
        assert_eq!(teb_tls_slot_offset(64), None);
        assert_eq!(teb_tls_slot_offset(u32::MAX), None);
    }
}
