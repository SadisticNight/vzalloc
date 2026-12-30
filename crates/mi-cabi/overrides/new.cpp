// C++17 replacement operators. All policy and storage are provided by vzalloc.
#include "mimalloc.h"
#include <new>

static void *allocate_or_throw(size_t n, size_t alignment) {
    for (;;) {
        if (void *p = mi_malloc_aligned(n, alignment)) return p;
        auto handler = std::get_new_handler();
        if (!handler) throw std::bad_alloc();
        handler();
    }
}
void *operator new(size_t n) { return allocate_or_throw(n, __STDCPP_DEFAULT_NEW_ALIGNMENT__); }
void *operator new(size_t n, std::align_val_t a) { return allocate_or_throw(n, size_t(a)); }
void *operator new(size_t n, const std::nothrow_t &) noexcept {
    try { return ::operator new(n); } catch (...) { return nullptr; }
}
void *operator new(size_t n, std::align_val_t a, const std::nothrow_t &) noexcept {
    try { return ::operator new(n, a); } catch (...) { return nullptr; }
}
void operator delete(void *p) noexcept { mi_free(p); }
void operator delete(void *p, size_t) noexcept { mi_free(p); }
void operator delete(void *p, std::align_val_t) noexcept { mi_free(p); }
void operator delete(void *p, size_t, std::align_val_t) noexcept { mi_free(p); }
void operator delete(void *p, const std::nothrow_t &) noexcept { mi_free(p); }
void operator delete(void *p, std::align_val_t, const std::nothrow_t &) noexcept { mi_free(p); }
void *operator new[](size_t n) { return allocate_or_throw(n, __STDCPP_DEFAULT_NEW_ALIGNMENT__); }
void *operator new[](size_t n, std::align_val_t a) { return allocate_or_throw(n, size_t(a)); }
void *operator new[](size_t n, const std::nothrow_t &) noexcept {
    try { return ::operator new[](n); } catch (...) { return nullptr; }
}
void *operator new[](size_t n, std::align_val_t a, const std::nothrow_t &) noexcept {
    try { return ::operator new[](n, a); } catch (...) { return nullptr; }
}
void operator delete[](void *p) noexcept { mi_free(p); }
void operator delete[](void *p, size_t) noexcept { mi_free(p); }
void operator delete[](void *p, std::align_val_t) noexcept { mi_free(p); }
void operator delete[](void *p, size_t, std::align_val_t) noexcept { mi_free(p); }
void operator delete[](void *p, const std::nothrow_t &) noexcept { mi_free(p); }
void operator delete[](void *p, std::align_val_t, const std::nothrow_t &) noexcept { mi_free(p); }
