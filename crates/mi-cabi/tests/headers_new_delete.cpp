#include <cassert>
#include <cstdio>
#include <cstdint>
#include <new>

#include "mimalloc-new-delete.h"

struct Aligned64 {
    alignas(64) unsigned char data[64];
};

int main() {
    int* scalar = new int(42);
    assert(scalar != nullptr);
    assert(*scalar == 42);
    assert(mi_is_in_heap_region(scalar));
    delete scalar;

    int* arr = new int[32];
    assert(arr != nullptr);
    assert(mi_is_in_heap_region(arr));
    arr[0] = 7;
    arr[31] = 9;
    delete[] arr;

    Aligned64* al = new Aligned64();
    assert(al != nullptr);
    assert((reinterpret_cast<std::uintptr_t>(al) % 64) == 0);
    assert(mi_is_in_heap_region(al));
    delete al;

    void* nt = ::operator new(128, std::nothrow);
    assert(nt != nullptr);
    assert(mi_is_in_heap_region(nt));
    ::operator delete(nt, std::nothrow);

    std::puts("headers_new_delete ok");
    return 0;
}
