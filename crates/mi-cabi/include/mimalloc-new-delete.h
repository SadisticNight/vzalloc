/* ----------------------------------------------------------------------------
Copyright (c) 2018-2025, Microsoft Research, Daan Leijen
This is free software; you can redistribute it and/or modify it under the
terms of the MIT license. A copy of the license can be found in the file
"LICENSE" at the root of this distribution.
-----------------------------------------------------------------------------*/
#pragma once
#ifndef MIMALLOC_NEW_DELETE_H
#define MIMALLOC_NEW_DELETE_H

#if defined(__cplusplus)
#include <new>
#include "mimalloc.h"

#if defined(_MSC_VER) && defined(_Ret_notnull_) && defined(_Post_writable_byte_size_)
  // stay consistent with VCRT definitions
  #define mi_decl_new(n)          mi_decl_nodiscard _Ret_notnull_ _Post_writable_byte_size_(n)
  #define mi_decl_new_nothrow(n)  mi_decl_nodiscard _Ret_maybenull_ _Success_(return != NULL) _Post_writable_byte_size_(n)
#else
  #define mi_decl_new(n)          mi_decl_nodiscard
  #define mi_decl_new_nothrow(n)  mi_decl_nodiscard
#endif

static inline void* _mi_new_alloc_or_throw(std::size_t n, std::size_t align) {
  for (;;) {
    void* p = (align == 0) ? mi_malloc(n) : mi_malloc_aligned(n, align);
    if (p != nullptr) {
      return p;
    }
    std::new_handler handler = std::get_new_handler();
    if (handler == nullptr) {
      throw std::bad_alloc();
    }
    handler();
  }
}

static inline void* _mi_new_alloc_nothrow(std::size_t n, std::size_t align) mi_attr_noexcept {
  for (;;) {
    void* p = (align == 0) ? mi_malloc(n) : mi_malloc_aligned(n, align);
    if (p != nullptr) {
      return p;
    }
    std::new_handler handler = std::get_new_handler();
    if (handler == nullptr) {
      return nullptr;
    }
    try {
      handler();
    } catch (...) {
      return nullptr;
    }
  }
}

void operator delete(void* p) mi_attr_noexcept                              { mi_free(p); }
void operator delete[](void* p) mi_attr_noexcept                            { mi_free(p); }

void operator delete(void* p, const std::nothrow_t&) mi_attr_noexcept       { mi_free(p); }
void operator delete[](void* p, const std::nothrow_t&) mi_attr_noexcept     { mi_free(p); }

mi_decl_new(n) void* operator new(std::size_t n)                            { return _mi_new_alloc_or_throw(n, 0); }
mi_decl_new(n) void* operator new[](std::size_t n)                          { return _mi_new_alloc_or_throw(n, 0); }

mi_decl_new_nothrow(n) void* operator new(std::size_t n, const std::nothrow_t&) mi_attr_noexcept   { return _mi_new_alloc_nothrow(n, 0); }
mi_decl_new_nothrow(n) void* operator new[](std::size_t n, const std::nothrow_t&) mi_attr_noexcept { return _mi_new_alloc_nothrow(n, 0); }

#if (__cplusplus >= 201402L || _MSC_VER >= 1916)
void operator delete(void* p, std::size_t n) mi_attr_noexcept               { mi_free_size(p, n); }
void operator delete[](void* p, std::size_t n) mi_attr_noexcept             { mi_free_size(p, n); }
#endif

#if (__cplusplus > 201402L || defined(__cpp_aligned_new))
void operator delete(void* p, std::align_val_t al) mi_attr_noexcept                         { mi_free_aligned(p, static_cast<size_t>(al)); }
void operator delete[](void* p, std::align_val_t al) mi_attr_noexcept                       { mi_free_aligned(p, static_cast<size_t>(al)); }
void operator delete(void* p, std::size_t n, std::align_val_t al) mi_attr_noexcept          { mi_free_size_aligned(p, n, static_cast<size_t>(al)); }
void operator delete[](void* p, std::size_t n, std::align_val_t al) mi_attr_noexcept        { mi_free_size_aligned(p, n, static_cast<size_t>(al)); }
void operator delete(void* p, std::align_val_t al, const std::nothrow_t&) mi_attr_noexcept  { mi_free_aligned(p, static_cast<size_t>(al)); }
void operator delete[](void* p, std::align_val_t al, const std::nothrow_t&) mi_attr_noexcept{ mi_free_aligned(p, static_cast<size_t>(al)); }

mi_decl_new(n) void* operator new(std::size_t n, std::align_val_t al)                       { return _mi_new_alloc_or_throw(n, static_cast<size_t>(al)); }
mi_decl_new(n) void* operator new[](std::size_t n, std::align_val_t al)                     { return _mi_new_alloc_or_throw(n, static_cast<size_t>(al)); }
mi_decl_new_nothrow(n) void* operator new(std::size_t n, std::align_val_t al, const std::nothrow_t&) mi_attr_noexcept   { return _mi_new_alloc_nothrow(n, static_cast<size_t>(al)); }
mi_decl_new_nothrow(n) void* operator new[](std::size_t n, std::align_val_t al, const std::nothrow_t&) mi_attr_noexcept { return _mi_new_alloc_nothrow(n, static_cast<size_t>(al)); }
#endif

#endif // __cplusplus

#endif
