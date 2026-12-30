#include <stddef.h>
#include <stdlib.h>

__declspec(dllexport) void* late_alloc(size_t n) {
    return malloc(n);
}

__declspec(dllexport) void late_free(void* p) {
    free(p);
}
