#include <assert.h>
#include <stdio.h>
#include <string.h>

#include "mimalloc-override.h"
#include "mimalloc-stats.h"

int main(void) {
    void* p = malloc(128);
    assert(p != NULL);
    assert(mi_is_in_heap_region(p));
    memset(p, 0xAB, 128);

    p = realloc(p, 512);
    assert(p != NULL);
    assert(mi_is_in_heap_region(p));
    assert(((unsigned char*)p)[0] == 0xAB);

    void* z = calloc(16, 32);
    assert(z != NULL);
    assert(mi_is_in_heap_region(z));
    for (int i = 0; i < 16 * 32; ++i) {
        assert(((unsigned char*)z)[i] == 0);
    }

    char* s = strdup("vzalloc-override-ok");
    assert(s != NULL);
    assert(mi_is_in_heap_region(s));
    assert(strcmp(s, "vzalloc-override-ok") == 0);

    mi_stats_t stats;
    memset(&stats, 0, sizeof(stats));
    assert(mi_stats_get(sizeof(stats), &stats));
    assert(stats.version == MI_STAT_VERSION);
    assert(stats.size == sizeof(stats));
    assert(stats.malloc_normal.total > 0 || stats.malloc_requested.total > 0);

    char json_buf[4096];
    char* out = mi_stats_get_json(sizeof(json_buf), json_buf);
    assert(out == json_buf);
    assert(strstr(json_buf, "\"version\":1") != NULL);
    assert(strstr(json_buf, "\"malloc_bins\":[") != NULL);

    char* alloc_json = mi_stats_get_json(0, NULL);
    assert(alloc_json != NULL);
    assert(mi_is_in_heap_region(alloc_json));
    assert(strstr(alloc_json, "\"version\":1") != NULL);
    mi_free(alloc_json);

    free(s);
    free(z);
    free(p);
    puts("headers_override ok");
    return 0;
}
