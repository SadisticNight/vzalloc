#include "mimalloc.h"
#include <cassert>
#include <cstdlib>
#include <new>
#include <thread>
#include <vector>
struct alignas(4096) Item { int x; };
int main() {
    assert(mi_is_redirected());
    auto *p = static_cast<unsigned char *>(std::calloc(3, 17));
    assert(p && !p[50] && mi_is_in_heap_region(p));
    p[0] = 7;
    p = static_cast<unsigned char *>(std::realloc(p, 4096));
    assert(p && p[0] == 7 && mi_usable_size(p) >= 4096);
    std::free(p);
    void *m = std::malloc(32);
    assert(m && mi_is_in_heap_region(m));
    std::free(m);
    auto *items = new(std::nothrow) Item[3];
    assert(items && mi_is_in_heap_region(items));
    delete[] items;
    int *v = new int(9);
    assert(*v == 9 && mi_is_in_heap_region(v));
    delete v;
    auto *h = mi_heap_new();
    void *block = mi_heap_malloc(h, 25);
    std::thread remote([block]{ mi_free(block); });
    remote.join();
    assert(!mi_heap_contains_block(h, block));
    mi_heap_destroy(h);

    std::vector<int, mi_stl_allocator<int>> v1;
    for (int i = 0; i < 64; ++i) v1.push_back(i);
    assert(v1.size() == 64 && v1[63] == 63);

    auto *h2 = mi_heap_new();
    {
        std::vector<int, mi_heap_stl_allocator<int>> v2((mi_heap_stl_allocator<int>(h2)));
        for (int i = 0; i < 32; ++i) v2.push_back(i * 2);
        assert(v2.size() == 32 && v2[31] == 62);
        assert(mi_heap_contains_block(h2, v2.data()));
    }
    mi_heap_destroy(h2);

    auto *h3 = mi_heap_new();
    {
        std::vector<int, mi_heap_destroy_stl_allocator<int>> v3((mi_heap_destroy_stl_allocator<int>(h3)));
        for (int i = 0; i < 32; ++i) v3.push_back(i * 3);
        assert(v3.size() == 32 && v3[31] == 93);
    }
    mi_heap_destroy(h3);

    void *np = mi_new(48);
    void *na = mi_new_aligned(64, 64);
    void *nn = mi_new_n(4, 16);
    assert(np && na && nn);
    mi_free(np);
    mi_free(na);
    mi_free(nn);

    auto *h4 = mi_heap_new();
    void *hnp = mi_heap_alloc_new(h4, 48);
    void *hnn = mi_heap_alloc_new_n(h4, 4, 16);
    assert(hnp && mi_heap_contains_block(h4, hnp));
    assert(hnn && mi_heap_contains_block(h4, hnn));
    mi_heap_destroy(h4);
}
