#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif

#include <cassert>
#include <cerrno>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <dlfcn.h>
#include <malloc.h>
#include <new>
#include <string>
#include <thread>
#include <unistd.h>
#include <vector>

struct alignas(4096) PageAligned {
    int value;
};

int main() {
    using InHeapFn = bool (*)(const void *);
    auto in_heap = reinterpret_cast<InHeapFn>(dlsym(RTLD_DEFAULT, "mi_is_in_heap_region"));
    assert(in_heap != nullptr);

    void *m = std::malloc(64);
    assert(m != nullptr && in_heap(m));
    assert(malloc_usable_size(m) >= 64);
    std::memset(m, 0xA5, 64);
    std::free(m);

    auto *c = static_cast<unsigned char *>(std::calloc(8, 16));
    assert(c != nullptr && in_heap(c));
    for (size_t i = 0; i < 128; ++i) {
        assert(c[i] == 0);
    }
    c[0] = 77;
    c = static_cast<unsigned char *>(std::realloc(c, 4096));
    assert(c != nullptr && in_heap(c) && c[0] == 77);
    c = static_cast<unsigned char *>(reallocarray(c, 4, 2048));
    assert(c != nullptr && in_heap(c) && c[0] == 77);
    std::free(c);

    void *aa = aligned_alloc(256, 512);
    assert(aa != nullptr && in_heap(aa) && (reinterpret_cast<uintptr_t>(aa) % 256) == 0);
    std::free(aa);

    errno = 0;
    assert(aligned_alloc(3, 64) == nullptr && errno == EINVAL);

    void *pm = nullptr;
    assert(posix_memalign(&pm, 512, 1024) == 0 && pm != nullptr && in_heap(pm));
    assert((reinterpret_cast<uintptr_t>(pm) % 512) == 0);
    std::free(pm);
    assert(posix_memalign(&pm, 3, 64) == EINVAL);

    void *ma = memalign(128, 256);
    assert(ma != nullptr && in_heap(ma) && (reinterpret_cast<uintptr_t>(ma) % 128) == 0);
    std::free(ma);

    long page_sz = sysconf(_SC_PAGESIZE);
    assert(page_sz > 0);
    void *va = valloc(100);
    assert(va != nullptr && in_heap(va) && (reinterpret_cast<uintptr_t>(va) % static_cast<size_t>(page_sz)) == 0);
    std::free(va);

    void *pva = pvalloc(100);
    assert(pva != nullptr && in_heap(pva) && (reinterpret_cast<uintptr_t>(pva) % static_cast<size_t>(page_sz)) == 0);
    std::free(pva);

    char *s1 = strdup("vzalloc-preload");
    assert(s1 != nullptr && in_heap(s1) && std::strcmp(s1, "vzalloc-preload") == 0);
    char *s2 = strndup(s1, 7);
    assert(s2 != nullptr && in_heap(s2) && std::strcmp(s2, "vzalloc") == 0);
    std::free(s1);
    std::free(s2);

    int *scalar = new int(42);
    assert(scalar != nullptr && in_heap(scalar) && *scalar == 42);
    delete scalar;

    int *arr = new (std::nothrow) int[32];
    assert(arr != nullptr && in_heap(arr));
    delete[] arr;

    auto *aligned_obj = new PageAligned{99};
    assert(aligned_obj != nullptr && in_heap(aligned_obj));
    assert((reinterpret_cast<uintptr_t>(aligned_obj) % 4096) == 0 && aligned_obj->value == 99);
    delete aligned_obj;

    auto *aligned_arr = new PageAligned[4];
    assert(aligned_arr != nullptr && in_heap(aligned_arr));
    assert((reinterpret_cast<uintptr_t>(aligned_arr) % 4096) == 0);
    delete[] aligned_arr;

    std::vector<int> vec(256, 7);
    assert(in_heap(vec.data()) && vec[255] == 7);

    std::string str(128, 'z');
    assert(in_heap(str.data()) && str.size() == 128);

    void *cross = std::malloc(128);
    assert(cross != nullptr && in_heap(cross));
    std::thread worker([cross] { std::free(cross); });
    worker.join();

    return 0;
}
