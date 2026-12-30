#include "mimalloc.h"
#include <assert.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct test_ctx_s {
    size_t output_bytes;
    size_t deferred_calls;
    size_t error_calls;
    size_t visited_areas;
} test_ctx_t;

static void test_output(const char *msg, void *arg) {
    test_ctx_t *ctx = (test_ctx_t *)arg;
    if (ctx && msg) {
        ctx->output_bytes += strlen(msg);
    }
}

static void test_error(int err, void *arg) {
    (void)err;
    test_ctx_t *ctx = (test_ctx_t *)arg;
    if (ctx) {
        ctx->error_calls += 1;
    }
}

static void test_deferred(bool force, unsigned long long heartbeat, void *arg) {
    (void)force;
    (void)heartbeat;
    test_ctx_t *ctx = (test_ctx_t *)arg;
    if (ctx) {
        ctx->deferred_calls += 1;
    }
}

static bool test_visit_block(
    const mi_heap_t *heap,
    const mi_heap_area_t *area,
    void *block,
    size_t block_size,
    void *arg
) {
    (void)heap;
    (void)area;
    (void)block;
    (void)block_size;
    test_ctx_t *ctx = (test_ctx_t *)arg;
    if (ctx && block == NULL) {
        ctx->visited_areas += 1;
    }
    return true;
}

static void test_posix_and_crt(void) {
    void *p = NULL;
    assert(mi_posix_memalign(NULL, 16, 32) == 22);
    assert(mi_posix_memalign(&p, 3, 32) == 22);
    assert(mi_posix_memalign(&p, 2, 32) == 22);
    assert(mi_posix_memalign(&p, 64, 100) == 0);
    assert(p && ((uintptr_t)p % 64) == 0 && mi_check_owned(p));
    assert(mi_malloc_size(p) == mi_usable_size(p));
    assert(mi_malloc_usable_size(p) == mi_usable_size(p));
    assert(mi_malloc_good_size(100) == mi_good_size(100));
    assert(mi__expand(p, mi_malloc_size(p)) == p);
    mi_cfree(p);

    void *m = mi_memalign(128, 64);
    assert(m && ((uintptr_t)m % 128) == 0);
    mi_free(m);

    assert(mi_aligned_alloc(64, 100) == NULL);
    assert(mi_aligned_alloc(3, 9) == NULL);
    void *aa = mi_aligned_alloc(64, 128);
    assert(aa && ((uintptr_t)aa % 64) == 0);
    mi_free(aa);

    void *va = mi_valloc(32);
    assert(va && ((uintptr_t)va % 4096) == 0);
    mi_free(va);

    void *pva = mi_pvalloc(1);
    assert(pva && ((uintptr_t)pva % 4096) == 0 && mi_usable_size(pva) >= 4096);
    mi_free(pva);

    void *arr = mi_reallocarray(NULL, 4, 16);
    assert(arr);
    arr = mi_reallocarray(arr, 8, 16);
    assert(arr);
    assert(mi_reallocarr(NULL, 4, 16) == 22);
    assert(mi_reallocarr(&arr, SIZE_MAX, 2) != 0);
    assert(mi_reallocarr(&arr, 16, 16) == 0 && arr != NULL);
    mi_free(arr);

    unsigned char *ar = (unsigned char *)mi_aligned_recalloc(NULL, 4, 8, 64);
    assert(ar && ((uintptr_t)ar % 64) == 0);
    for (size_t i = 0; i < 32; ++i) assert(ar[i] == 0);
    ar[0] = 9;
    ar = (unsigned char *)mi_aligned_recalloc(ar, 8, 8, 64);
    assert(ar && ((uintptr_t)ar % 64) == 0 && ar[0] == 9 && ar[63] == 0);
    mi_free(ar);

    unsigned char *aor = (unsigned char *)mi_aligned_offset_recalloc(NULL, 4, 8, 64, 8);
    assert(aor && (((uintptr_t)aor + 8) % 64) == 0);
    aor[0] = 11;
    aor = (unsigned char *)mi_aligned_offset_recalloc(aor, 8, 8, 64, 8);
    assert(aor && (((uintptr_t)aor + 8) % 64) == 0 && aor[0] == 11 && aor[63] == 0);
    mi_free(aor);

    const uint16_t wide_src[] = {'v', 'z', 'a', 'l', 'l', 'o', 'c', 0};
    uint16_t *wide_dup = (uint16_t *)mi_wcsdup((const unsigned short *)wide_src);
    assert(wide_dup && wide_dup[0] == 'v' && wide_dup[6] == 'c' && wide_dup[7] == 0);
    mi_free(wide_dup);

    unsigned char *mbs_dup = mi_mbsdup((const unsigned char *)"hello");
    assert(mbs_dup && strcmp((const char *)mbs_dup, "hello") == 0);
    mi_free(mbs_dup);

    char *env_val = NULL;
    size_t env_len = 0;
    assert(mi_dupenv_s(NULL, &env_len, "PATH") == 22);
    assert(mi_dupenv_s(&env_val, &env_len, "VZALLOC_NONEXISTENT_ENV_VAR_XYZ") == 0);
    assert(env_val == NULL && env_len == 0);
    assert(mi_dupenv_s(&env_val, &env_len, "PATH") == 0);
    if (env_val) {
        assert(env_len == strlen(env_val) + 1);
        mi_free(env_val);
    }

    unsigned short *wenv_val = NULL;
    size_t wenv_len = 0;
    const uint16_t path_w[] = {'P', 'A', 'T', 'H', 0};
    assert(mi_wdupenv_s(NULL, &wenv_len, (const unsigned short *)path_w) == 22);
    assert(mi_wdupenv_s(&wenv_val, &wenv_len, (const unsigned short *)path_w) == 0);
    if (wenv_val) {
        assert(wenv_len > 0);
        mi_free(wenv_val);
    }

    assert(!mi_is_redirected());
    mi_collect_reduce(0);
}

static void test_tp_and_new(void) {
    int *a = mi_malloc_tp(int);
    int *b = mi_zalloc_tp(int);
    int *c = mi_calloc_tp(int, 4);
    int *d = mi_mallocn_tp(int, 4);
    assert(a && b && *b == 0 && c && c[3] == 0 && d);
    a = mi_reallocn_tp(a, int, 4);
    d = mi_reallocn_tp(d, int, 8);
    c = mi_recalloc_tp(c, int, 8);
    assert(a && d && c && c[7] == 0);
    mi_free(a);
    mi_free(b);
    mi_free(c);
    mi_free(d);

    void *n1 = mi_new(32);
    void *n2 = mi_new_aligned(64, 64);
    void *n3 = mi_new_nothrow(16);
    void *n4 = mi_new_aligned_nothrow(32, 32);
    void *n5 = mi_new_n(4, 16);
    assert(n1 && n2 && n3 && n4 && n5);
    n1 = mi_new_realloc(n1, 128);
    n5 = mi_new_reallocn(n5, 8, 16);
    assert(n1 && n5);
    mi_free(n1);
    mi_free(n2);
    mi_free(n3);
    mi_free(n4);
    mi_free(n5);
}

static void test_heaps_and_options(void) {
    long old_delay = mi_option_get(mi_option_purge_delay);
    mi_option_set_default(mi_option_purge_delay, 250);
    mi_option_set(mi_option_purge_delay, 500);
    assert(mi_option_get(mi_option_purge_delay) == 500);
    assert(mi_option_get_clamp(mi_option_purge_delay, 0, 300) == 300);
    assert(mi_option_get_size(mi_option_arena_reserve) > 0);
    bool was_verbose = mi_option_is_enabled(mi_option_verbose);
    mi_option_enable(mi_option_verbose);
    assert(mi_option_is_enabled(mi_option_verbose));
    mi_option_disable(mi_option_verbose);
    assert(!mi_option_is_enabled(mi_option_verbose));
    mi_option_set_enabled(mi_option_verbose, was_verbose);
    mi_option_set_enabled_default(mi_option_verbose, was_verbose);
    mi_option_set(mi_option_purge_delay, old_delay);

    mi_heap_t *backing = mi_heap_get_backing();
    mi_heap_t *def = mi_heap_get_default();
    assert(backing && def);

    mi_heap_t *h = mi_heap_new_ex(7, true, 0);
    assert(h);
    mi_heap_t *prev = mi_heap_set_default(h);
    assert(mi_heap_get_default() == h);

    void *routed = mi_malloc(64);
    assert(routed && mi_heap_check_owned(h, routed));
    mi_free(routed);

    assert(mi_heap_set_default(prev) == h);
    assert(mi_heap_get_default() == prev);

    mi_heap_guarded_set_sample_rate(h, 0, 42);
    mi_heap_guarded_set_size_bound(h, 0, 4096);

    int *tp1 = mi_heap_malloc_tp(h, int);
    int *tp2 = mi_heap_zalloc_tp(h, int);
    int *tp3 = mi_heap_calloc_tp(h, int, 4);
    int *tp4 = mi_heap_mallocn_tp(h, int, 4);
    assert(tp1 && tp2 && *tp2 == 0 && tp3 && tp3[3] == 0 && tp4);
    tp1 = mi_heap_reallocn_tp(h, tp1, int, 4);
    tp4 = mi_heap_reallocn_tp(h, tp4, int, 8);
    tp3 = mi_heap_recalloc_tp(h, tp3, int, 8);
    assert(tp1 && tp3 && tp3[7] == 0 && tp4);

    char *hs = mi_heap_strdup(h, "heap-str");
    char *hsn = mi_heap_strndup(h, "heap-str", 4);
    assert(hs && strcmp(hs, "heap-str") == 0);
    assert(hsn && strcmp(hsn, "heap") == 0);
    assert(mi_heap_check_owned(h, hs));

    char *hrp = mi_heap_realpath(h, ".", NULL);
    if (hrp) {
        assert(mi_heap_check_owned(h, hrp));
        mi_free(hrp);
    }

    unsigned char *ha = (unsigned char *)mi_heap_malloc_aligned_at(h, 32, 64, 8);
    assert(ha && (((uintptr_t)ha + 8) % 64) == 0);
    ha = (unsigned char *)mi_heap_realloc_aligned_at(h, ha, 64, 64, 8);
    assert(ha && (((uintptr_t)ha + 8) % 64) == 0);
    mi_free(ha);

    unsigned char *hz = (unsigned char *)mi_heap_zalloc_aligned_at(h, 16, 64, 8);
    assert(hz && hz[0] == 0 && hz[15] == 0);
    hz = (unsigned char *)mi_heap_rezalloc_aligned_at(h, hz, 32, 64, 8);
    assert(hz && hz[31] == 0);
    mi_free(hz);

    unsigned char *hc = (unsigned char *)mi_heap_calloc_aligned_at(h, 2, 16, 64, 8);
    assert(hc && hc[31] == 0);
    hc = (unsigned char *)mi_heap_recalloc_aligned_at(h, hc, 4, 16, 64, 8);
    assert(hc && hc[63] == 0);
    mi_free(hc);

    unsigned char *hrz = (unsigned char *)mi_heap_zalloc(h, 16);
    assert(hrz && hrz[0] == 0);
    hrz = (unsigned char *)mi_heap_rezalloc(h, hrz, 48);
    assert(hrz && hrz[47] == 0);
    hrz = (unsigned char *)mi_heap_recalloc(h, hrz, 4, 16);
    assert(hrz && hrz[63] == 0);
    mi_free(hrz);

    mi_heap_collect(h, true);
    mi_heap_destroy(h);
}

static void test_process_and_subproc(void) {
    test_ctx_t ctx = {0, 0, 0, 0};
    mi_register_output(test_output, &ctx);
    mi_register_error(test_error, &ctx);
    mi_register_deferred_free(test_deferred, &ctx);

    mi_collect(true);
    assert(ctx.deferred_calls >= 1);

    mi_thread_stats_print_out(test_output, &ctx);
    assert(ctx.output_bytes > 0);

    mi_options_print();
    mi_arenas_print();

    mi_arena_id_t arena_id = 0;
    bool reserved = mi_reserve_os_memory_ex(1024 * 1024, false, false, true, &arena_id);
    (void)reserved;

    mi_subproc_id_t main_sp = mi_subproc_main();
    mi_subproc_id_t sp = mi_subproc_new();
    mi_subproc_add_current_thread(sp);
    mi_abandoned_visit_blocks(main_sp, 0, false, test_visit_block, &ctx);
    mi_abandoned_visit_blocks(sp, 0, false, test_visit_block, &ctx);
    mi_subproc_delete(sp);

    mi_register_deferred_free(NULL, NULL);
    mi_register_error(NULL, NULL);
    mi_register_output(NULL, NULL);
}

int main(void) {
    assert(mi_version() == MI_MALLOC_VERSION);
    test_posix_and_crt();
    test_tp_and_new();
    test_heaps_and_options();
    test_process_and_subproc();
    return 0;
}
