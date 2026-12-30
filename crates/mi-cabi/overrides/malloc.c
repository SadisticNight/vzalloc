/* Link once into the application. Keep CRT-owned and vzalloc objects separate. */
#include "mimalloc.h"
#include <errno.h>

extern void _mi_set_redirected(void);
static int _vz_redirect_marked = 0;

static void mark_redirected(void) {
    if (!_vz_redirect_marked) {
        _vz_redirect_marked = 1;
        _mi_set_redirected();
    }
}

#if defined(__GNUC__) || defined(__clang__)
__attribute__((constructor)) static void _vz_ctor_redirected(void) {
    mark_redirected();
}
#endif

static void *checked(void *p) {
    if (!p) errno = ENOMEM;
    return p;
}
void *malloc(size_t n) { mark_redirected(); return checked(mi_malloc(n)); }
void *calloc(size_t count, size_t n) { mark_redirected(); return checked(mi_calloc(count, n)); }
void *realloc(void *p, size_t n) { mark_redirected(); return checked(mi_realloc(p, n)); }
void free(void *p) { mi_free(p); }
#if !defined(_WIN32)
void *aligned_alloc(size_t a, size_t n) {
    if (!a || (a & (a-1)) || n % a) { errno = EINVAL; return NULL; }
    return checked(mi_malloc_aligned(n, a));
}
int posix_memalign(void **out, size_t a, size_t n) {
    if (a < sizeof(void *) || (a & (a-1))) return EINVAL;
    void *p = mi_malloc_aligned(n, a);
    if (!p) return ENOMEM;
    *out = p;
    return 0;
}
size_t malloc_usable_size(void *p) { return mi_usable_size(p); }
#endif
