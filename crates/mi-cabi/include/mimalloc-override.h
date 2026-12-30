/* ----------------------------------------------------------------------------
Copyright (c) 2018-2025, Microsoft Research, Daan Leijen
This is free software; you can redistribute it and/or modify it under the
terms of the MIT license. A copy of the license can be found in the file
"LICENSE" at the root of this distribution.
-----------------------------------------------------------------------------*/
#pragma once
#ifndef MIMALLOC_OVERRIDE_H
#define MIMALLOC_OVERRIDE_H

#include "mimalloc.h"

#if defined(_MSC_VER) || defined(__MINGW32__)
#include <stdlib.h>
#include <malloc.h>
#endif

// Standard C allocation
#define malloc(n)               mi_malloc(n)
#define calloc(n,c)             mi_calloc(n,c)
#define realloc(p,n)            mi_realloc(p,n)
#define free(p)                 mi_free(p)

#define strdup(s)               mi_strdup(s)
#define strndup(s,n)            mi_strndup(s,n)
#define realpath(f,n)           mi_realpath(f,n)

// Microsoft extensions
#define _expand(p,n)            mi_expand(p,n)
#define _msize(p)               mi_usable_size(p)
#define _recalloc(p,n,c)        mi_recalloc(p,n,c)

#define _strdup(s)              mi_strdup(s)
#define _strndup(s,n)           mi_strndup(s,n)
#define _wcsdup(s)              mi_wcsdup((const unsigned short*)(s))
#define _mbsdup(s)              mi_mbsdup(s)
#define _dupenv_s(b,n,v)        mi_dupenv_s(b,n,v)
#define _wdupenv_s(b,n,v)       mi_wdupenv_s((unsigned short**)(b),n,(const unsigned short*)(v))

// Various Posix and Unix variants
#define reallocf(p,n)           mi_reallocf(p,n)
#define malloc_size(p)          mi_usable_size(p)
#define malloc_usable_size(p)   mi_usable_size(p)
#define malloc_good_size(sz)    mi_malloc_good_size(sz)
#define cfree(p)                mi_free(p)

#define valloc(n)               mi_valloc(n)
#define pvalloc(n)              mi_pvalloc(n)
#define reallocarray(p,s,n)     mi_reallocarray(p,s,n)
#define reallocarr(p,s,n)       mi_reallocarr(p,s,n)
#define memalign(a,n)           mi_memalign(a,n)
#define aligned_alloc(a,n)      mi_aligned_alloc(a,n)
#define posix_memalign(p,a,n)   mi_posix_memalign(p,a,n)

#define _aligned_malloc(n,a)                  mi_malloc_aligned(n,a)
#define _aligned_realloc(p,n,a)               mi_realloc_aligned(p,n,a)
#define _aligned_recalloc(p,s,n,a)            mi_aligned_recalloc(p,s,n,a)
#define _aligned_msize(p,a,o)                 mi_usable_size(p)
#define _aligned_free(p)                      mi_free(p)
#define _aligned_offset_malloc(n,a,o)         mi_malloc_aligned_at(n,a,o)
#define _aligned_offset_realloc(p,n,a,o)      mi_realloc_aligned_at(p,n,a,o)
#define _aligned_offset_recalloc(p,s,n,a,o)   mi_aligned_offset_recalloc(p,s,n,a,o)

// Windows debug CRT overrides
#define _malloc_dbg(n,t,f,l)                        mi_malloc(n)
#define _calloc_dbg(n,c,t,f,l)                      mi_calloc(n,c)
#define _realloc_dbg(p,n,t,f,l)                     mi_realloc(p,n)
#define _free_dbg(p,t)                              mi_free(p)
#define _expand_dbg(p,n,t,f,l)                      mi_expand(p,n)
#define _msize_dbg(p,t)                             mi_usable_size(p)
#define _recalloc_dbg(p,n,c,t,f,l)                  mi_recalloc(p,n,c)
#define _strdup_dbg(s,t,f,l)                        mi_strdup(s)
#define _wcsdup_dbg(s,t,f,l)                        mi_wcsdup((const unsigned short*)(s))
#define _mbsdup_dbg(s,t,f,l)                        mi_mbsdup(s)
#define _aligned_malloc_dbg(n,a,f,l)                mi_malloc_aligned(n,a)
#define _aligned_realloc_dbg(p,n,a,f,l)             mi_realloc_aligned(p,n,a)
#define _aligned_recalloc_dbg(p,s,n,a,f,l)          mi_aligned_recalloc(p,s,n,a)
#define _aligned_msize_dbg(p,a,o)                   mi_usable_size(p)
#define _aligned_free_dbg(p)                        mi_free(p)
#define _aligned_offset_malloc_dbg(n,a,o,f,l)       mi_malloc_aligned_at(n,a,o)
#define _aligned_offset_realloc_dbg(p,n,a,o,f,l)    mi_realloc_aligned_at(p,n,a,o)
#define _aligned_offset_recalloc_dbg(p,s,n,a,o,f,l) mi_aligned_offset_recalloc(p,s,n,a,o)

#endif
