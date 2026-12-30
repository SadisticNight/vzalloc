#ifdef _WIN32
#include <windows.h>
#else
#define _GNU_SOURCE
#include <sys/mman.h>
#endif
#include "mimalloc.h"
#include <assert.h>
#include <stdint.h>
#include <string.h>

static _Alignas(4096) unsigned char storage[65536], shared[4096];
static bool visit(const mi_heap_t *heap, const mi_heap_area_t *area,
                  void *p, size_t n, void *arg) {
    size_t *counts = arg;
    assert(area->used >= 1 && area->block_size >= n);
    if (!counts) return false;
    if (p) {
        assert((uintptr_t)p >= (uintptr_t)area->blocks &&
               (uintptr_t)p < (uintptr_t)area->blocks + area->committed);
        assert(mi_heap_contains_block((mi_heap_t *)heap, p));
        assert(mi_usable_size(p) >= n);
        ++counts[1];
    } else ++counts[0];
    return true;
}
int main(void) {
    mi_heap_t *h = mi_heap_new();
    assert(h);
    void *a = mi_heap_malloc(h, 24);
    unsigned char *p = mi_heap_calloc(h, 3, 8);
    void *q = mi_heap_malloc_aligned(h, 1048576, 4096);
    assert(a && p && q && (uintptr_t)q % 4096 == 0);
    assert(!mi_heap_calloc(h, SIZE_MAX, 2));
    mi_free(a);
    assert(!mi_heap_contains_block(h, a));
    assert(!p[23]);
    p[0] = 37;
    assert(!mi_heap_realloc(h, p, SIZE_MAX));
    p = mi_heap_realloc(h, p, 100);
    assert(p && p[0] == 37);
    size_t counts[2] = {0};
    assert(mi_heap_visit_blocks(h, true, visit, counts));
    assert(counts[0] == 2 && counts[1] == 2);
    assert(!mi_heap_visit_blocks(h, true, visit, NULL));
    assert(mi_heap_visit_blocks(h, false, visit, counts));
    assert(counts[0] == 4 && counts[1] == 2);
    mi_stats_reset();
    size_t rss=0, peak=0, commit=0, high=0;
    mi_process_info(NULL,NULL,NULL,&rss,&peak,&commit,&high,NULL);
    assert(rss && peak >= rss && high >= commit);
    mi_heap_delete(h);
    assert(p[0] == 37);
    mi_free(p);
    mi_free(q);
    mi_arena_id_t id;
#ifdef _WIN32
    void *reserved = VirtualAlloc(NULL,65536,MEM_RESERVE,PAGE_NOACCESS);
    assert(reserved);
#else
    void *reserved = mmap(NULL,65536,PROT_NONE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    assert(reserved != MAP_FAILED);
#endif
    assert(mi_manage_os_memory_ex(reserved,65536,false,false,true,-1,true,&id));
    h = mi_heap_new_in_arena(id);
    p = mi_heap_zalloc(h,1234);
    assert(p && p[1233]==0);
    mi_heap_destroy(h);
    assert(mi_manage_os_memory_ex(storage,sizeof storage,true,false,true,-1,true,&id));
    assert(!mi_manage_os_memory(storage+8,1024,true,false,false,-1));
    size_t bytes=0;
    assert(mi_arena_area(id,&bytes)==storage && bytes==sizeof storage);
    h=mi_heap_new_in_arena(id);
    assert(h && !mi_heap_new_in_arena(-1));
    p=mi_heap_malloc_aligned(h,2048,4096);
    assert(p && p>=storage && p+2048<=storage+sizeof storage && (uintptr_t)p%4096==0);
    assert(mi_is_in_heap_region(p));
    memset(p, 42, 2048);
    assert(!mi_heap_malloc(h,sizeof storage));
    mi_free(p);
    q=mi_heap_malloc_aligned(h,2048,4096);
    assert(q==p);
    for(int i=0;i<100;i++) assert(mi_heap_zalloc(h,16));
    mi_heap_destroy(h);
    h=mi_heap_new_in_arena(id);
    assert(mi_heap_malloc(h,sizeof storage-256));
    mi_heap_destroy(h);
    assert(mi_manage_os_memory(shared,sizeof shared,true,false,true,-1));
    p=mi_malloc(33);
    assert(p && p>=shared && p+33<=shared+sizeof shared);
    mi_free(p);
    return 0;
}

