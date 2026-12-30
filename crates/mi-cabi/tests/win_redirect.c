#include <assert.h>
#include <malloc.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>

#include "mimalloc.h"

int main(void) {
    assert(mi_is_redirected());

    void* p = malloc(128);
    assert(p != NULL);
    assert(mi_is_in_heap_region(p));
    assert(_msize(p) >= 128);
    memset(p, 0x5C, 128);

    p = realloc(p, 512);
    assert(p != NULL);
    assert(mi_is_in_heap_region(p));
    assert(((unsigned char*)p)[0] == 0x5C);
    free(p);

    void* c = calloc(8, 32);
    assert(c != NULL);
    assert(mi_is_in_heap_region(c));
    for (int i = 0; i < 8 * 32; ++i) {
        assert(((unsigned char*)c)[i] == 0);
    }
    free(c);

    void* al = _aligned_malloc(256, 64);
    assert(al != NULL);
    assert(((uintptr_t)al % 64) == 0);
    assert(mi_is_in_heap_region(al));
    _aligned_free(al);

    // Late-loaded DLL after vzalloc.dll is already attached (LdrRegisterDllNotification).
    HMODULE late = LoadLibraryA("late_helper.dll");
    assert(late != NULL);
    typedef void* (*late_alloc_fn)(size_t);
    typedef void (*late_free_fn)(void*);
    late_alloc_fn p_late_alloc = (late_alloc_fn)(void*)GetProcAddress(late, "late_alloc");
    late_free_fn p_late_free = (late_free_fn)(void*)GetProcAddress(late, "late_free");
    assert(p_late_alloc != NULL && p_late_free != NULL);
    void* lp = p_late_alloc(128);
    assert(lp != NULL);
    assert(mi_is_in_heap_region(lp));
    p_late_free(lp);
    FreeLibrary(late);

    puts("win_redirect ok");
    return 0;
}
