//! Pure-Rust Windows dynamic CRT redirection (`mimalloc-redirect` equivalent)
//! via PE32+ Import Address Table (IAT) patching across all loaded modules.

use core::ffi::{c_char, c_void, CStr};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Mutex;

use crate::{
    _mi_set_redirected, mi_calloc, mi_expand, mi_free, mi_free_size, mi_is_in_heap_region,
    mi_malloc, mi_malloc_aligned, mi_malloc_aligned_at, mi_realloc, mi_realloc_aligned,
    mi_realloc_aligned_at, mi_recalloc, mi_strdup, mi_usable_size, mi_wcsdup,
};

#[cfg(not(test))]
const DLL_PROCESS_ATTACH: u32 = 1;
const PAGE_READWRITE: u32 = 0x04;
const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn K32EnumProcessModules(
        h_process: *mut c_void,
        lph_module: *mut *mut c_void,
        cb: u32,
        lpcb_needed: *mut u32,
    ) -> i32;
    fn GetModuleHandleA(lp_module_name: *const u8) -> *mut c_void;
    fn GetModuleHandleExW(
        dw_flags: u32,
        lp_module_name: *const c_void,
        ph_module: *mut *mut c_void,
    ) -> i32;
    fn GetModuleFileNameA(h_module: *mut c_void, lp_filename: *mut u8, n_size: u32) -> u32;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
    fn VirtualProtect(
        lp_address: *mut c_void,
        dw_size: usize,
        fl_new_protect: u32,
        lpfl_old_protect: *mut u32,
    ) -> i32;
}

static REDIRECT_LOCK: Mutex<()> = Mutex::new(());
static LDR_HOOKED: AtomicBool = AtomicBool::new(false);
static SELF_MODULE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static LDR_COOKIE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

#[repr(C)]
#[derive(Copy, Clone)]
struct LdrDllLoadedData {
    flags: u32,
    full_dll_name: *const c_void,
    base_dll_name: *const c_void,
    dll_base: *mut c_void,
    size_of_image: u32,
}

#[repr(C)]
union LdrDllNotificationData {
    loaded: LdrDllLoadedData,
    reserved: [usize; 5],
}

type LdrDllNotificationFn =
    unsafe extern "system" fn(reason: u32, data: *const LdrDllNotificationData, ctx: *mut c_void);

type LdrRegisterDllNotificationFn = unsafe extern "system" fn(
    flags: u32,
    notification_function: LdrDllNotificationFn,
    context: *mut c_void,
    cookie: *mut *mut c_void,
) -> i32;

static ORIG_FREE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static ORIG_MSIZE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static ORIG_EXPAND: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static ORIG_ALIGNED_FREE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static ORIG_ALIGNED_MSIZE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

type FreeFn = unsafe extern "C" fn(*mut c_void);
type MsizeFn = unsafe extern "C" fn(*const c_void) -> usize;
type ExpandFn = unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void;
type AlignedMsizeFn = unsafe extern "C" fn(*const c_void, usize, usize) -> usize;

#[inline]
fn save_orig(slot: &AtomicPtr<c_void>, ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = slot.compare_exchange(ptr::null_mut(), ptr, Ordering::AcqRel, Ordering::Acquire);
    }
}

fn seed_orig_from_crt(dll_name: &[u8]) {
    // SAFETY: `dll_name` is a static NUL-terminated ASCII string.
    let h = unsafe { GetModuleHandleA(dll_name.as_ptr()) };
    if h.is_null() {
        return;
    }
    let resolve = |sym: &[u8], slot: &AtomicPtr<c_void>| {
        if slot.load(Ordering::Acquire).is_null() {
            // SAFETY: `h` is a valid loaded module handle and `sym` is NUL-terminated ASCII.
            let p = unsafe { GetProcAddress(h, sym.as_ptr()) };
            save_orig(slot, p);
        }
    };
    resolve(b"free\0", &ORIG_FREE);
    resolve(b"_msize\0", &ORIG_MSIZE);
    resolve(b"_expand\0", &ORIG_EXPAND);
    resolve(b"_aligned_free\0", &ORIG_ALIGNED_FREE);
    resolve(b"_aligned_msize\0", &ORIG_ALIGNED_MSIZE);
}

#[inline]
unsafe fn call_orig_free(p: *mut c_void) {
    let f = ORIG_FREE.load(Ordering::Acquire);
    if !f.is_null() {
        // SAFETY: `f` is a valid CRT `free` function pointer saved before IAT patching.
        let func: FreeFn = unsafe { core::mem::transmute(f) };
        // SAFETY: Caller guarantees `p` is a pre-attach foreign CRT pointer.
        unsafe { func(p) };
    }
}

#[inline]
unsafe fn call_orig_aligned_free(p: *mut c_void) {
    let f = ORIG_ALIGNED_FREE.load(Ordering::Acquire);
    if !f.is_null() {
        // SAFETY: `f` is a valid CRT `_aligned_free` function pointer saved before IAT patching.
        let func: FreeFn = unsafe { core::mem::transmute(f) };
        // SAFETY: Caller guarantees `p` is a pre-attach foreign CRT aligned pointer.
        unsafe { func(p) };
    } else {
        // SAFETY: Fallback to `free` if `_aligned_free` was not resolved.
        unsafe { call_orig_free(p) };
    }
}

#[inline]
unsafe fn call_orig_msize(p: *const c_void) -> usize {
    let f = ORIG_MSIZE.load(Ordering::Acquire);
    if !f.is_null() {
        // SAFETY: `f` is a valid CRT `_msize` function pointer saved before IAT patching.
        let func: MsizeFn = unsafe { core::mem::transmute(f) };
        // SAFETY: Caller guarantees `p` is a pre-attach foreign CRT pointer.
        unsafe { func(p) }
    } else {
        0
    }
}

#[inline]
unsafe fn call_orig_aligned_msize(p: *const c_void, align: usize, offset: usize) -> usize {
    let f = ORIG_ALIGNED_MSIZE.load(Ordering::Acquire);
    if !f.is_null() {
        // SAFETY: `f` is a valid CRT `_aligned_msize` function pointer saved before IAT patching.
        let func: AlignedMsizeFn = unsafe { core::mem::transmute(f) };
        // SAFETY: Caller guarantees `p` is a pre-attach foreign CRT aligned pointer.
        unsafe { func(p, align, offset) }
    } else {
        // SAFETY: Fallback to `_msize` if `_aligned_msize` was not resolved.
        unsafe { call_orig_msize(p) }
    }
}

unsafe extern "C" fn thunk_malloc(size: usize) -> *mut c_void {
    mi_malloc(size).cast()
}

unsafe extern "C" fn thunk_calloc(count: usize, size: usize) -> *mut c_void {
    mi_calloc(count, size).cast()
}

unsafe extern "C" fn thunk_free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region and is exclusively owned for free.
        unsafe { mi_free(p.cast()) };
    } else {
        // SAFETY: `p` was allocated by the original CRT before redirection attached.
        unsafe { call_orig_free(p) };
    }
}

unsafe extern "C" fn thunk_free_sized(p: *mut c_void, size: usize) {
    if p.is_null() {
        return;
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region and is exclusively owned for free.
        unsafe { mi_free_size(p.cast(), size) };
    } else {
        // SAFETY: `p` was allocated by the original CRT before redirection attached.
        unsafe { call_orig_free(p) };
    }
}

unsafe extern "C" fn thunk_aligned_free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region and is exclusively owned for free.
        unsafe { mi_free(p.cast()) };
    } else {
        // SAFETY: `p` was allocated by the original CRT before redirection attached.
        unsafe { call_orig_aligned_free(p) };
    }
}

unsafe extern "C" fn thunk_msize(p: *const c_void) -> usize {
    if p.is_null() {
        return 0;
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region.
        unsafe { mi_usable_size(p.cast()) }
    } else {
        // SAFETY: `p` was allocated by the original CRT before redirection attached.
        unsafe { call_orig_msize(p) }
    }
}

unsafe extern "C" fn thunk_aligned_msize(
    p: *const c_void,
    align: usize,
    offset: usize,
) -> usize {
    if p.is_null() {
        return 0;
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region.
        unsafe { mi_usable_size(p.cast()) }
    } else {
        // SAFETY: `p` was allocated by the original CRT before redirection attached.
        unsafe { call_orig_aligned_msize(p, align, offset) }
    }
}

unsafe extern "C" fn thunk_expand(p: *mut c_void, newsize: usize) -> *mut c_void {
    if p.is_null() {
        return ptr::null_mut();
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region.
        unsafe { mi_expand(p.cast(), newsize).cast() }
    } else {
        let f = ORIG_EXPAND.load(Ordering::Acquire);
        if !f.is_null() {
            // SAFETY: `f` is a valid CRT `_expand` function pointer saved before IAT patching.
            let func: ExpandFn = unsafe { core::mem::transmute(f) };
            // SAFETY: `p` is a pre-attach foreign CRT pointer.
            unsafe { func(p, newsize) }
        } else {
            ptr::null_mut()
        }
    }
}

unsafe extern "C" fn migrate_foreign_realloc(
    p: *mut c_void,
    newsize: usize,
    align: usize,
    offset: usize,
    zero: bool,
    aligned_origin: bool,
) -> *mut c_void {
    // SAFETY: `p` is a pre-attach foreign CRT pointer.
    let old = unsafe {
        if aligned_origin {
            call_orig_aligned_msize(p, align, offset)
        } else {
            call_orig_msize(p)
        }
    };
    let q = if offset != 0 {
        mi_malloc_aligned_at(newsize, align, offset)
    } else if align > 16 {
        mi_malloc_aligned(newsize, align)
    } else {
        mi_malloc(newsize)
    };
    if q.is_null() {
        return ptr::null_mut();
    }
    if zero {
        // SAFETY: `q` is freshly allocated with at least `newsize` writable bytes.
        unsafe { ptr::write_bytes(q, 0, newsize) };
    }
    let copy_len = old.min(newsize);
    if copy_len > 0 {
        // SAFETY: `p` is readable for `old` bytes and `q` is disjoint and writable for `newsize` bytes.
        unsafe { ptr::copy_nonoverlapping(p.cast::<u8>(), q, copy_len) };
    }
    // SAFETY: `p` was allocated by the original CRT and has now been copied to `q`.
    unsafe {
        if aligned_origin {
            call_orig_aligned_free(p);
        } else {
            call_orig_free(p);
        }
    }
    q.cast()
}

unsafe extern "C" fn thunk_realloc(p: *mut c_void, newsize: usize) -> *mut c_void {
    if p.is_null() {
        return mi_malloc(newsize).cast();
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region.
        unsafe { mi_realloc(p.cast(), newsize).cast() }
    } else {
        // SAFETY: `p` is a pre-attach foreign CRT pointer.
        unsafe { migrate_foreign_realloc(p, newsize, 16, 0, false, false) }
    }
}

unsafe extern "C" fn thunk_recalloc(
    p: *mut c_void,
    count: usize,
    size: usize,
) -> *mut c_void {
    if p.is_null() {
        return mi_calloc(count, size).cast();
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region.
        unsafe { mi_recalloc(p.cast(), count, size).cast() }
    } else {
        let Some(newsize) = count.checked_mul(size) else {
            return ptr::null_mut();
        };
        // SAFETY: `p` is a pre-attach foreign CRT pointer.
        unsafe { migrate_foreign_realloc(p, newsize, 16, 0, true, false) }
    }
}

unsafe extern "C" fn thunk_aligned_malloc(size: usize, align: usize) -> *mut c_void {
    mi_malloc_aligned(size, align).cast()
}

unsafe extern "C" fn thunk_aligned_realloc(
    p: *mut c_void,
    newsize: usize,
    align: usize,
) -> *mut c_void {
    if p.is_null() {
        return mi_malloc_aligned(newsize, align).cast();
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region.
        unsafe { mi_realloc_aligned(p.cast(), newsize, align).cast() }
    } else {
        // SAFETY: `p` is a pre-attach foreign CRT aligned pointer.
        unsafe { migrate_foreign_realloc(p, newsize, align, 0, false, true) }
    }
}

unsafe extern "C" fn thunk_aligned_recalloc(
    p: *mut c_void,
    count: usize,
    size: usize,
    align: usize,
) -> *mut c_void {
    let Some(newsize) = count.checked_mul(size) else {
        return ptr::null_mut();
    };
    if p.is_null() {
        let q = mi_malloc_aligned(newsize, align);
        if !q.is_null() {
            // SAFETY: `q` is freshly allocated for `newsize` bytes.
            unsafe { ptr::write_bytes(q, 0, newsize) };
        }
        return q.cast();
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region.
        unsafe { super::mi_aligned_recalloc(p.cast(), count, size, align).cast() }
    } else {
        // SAFETY: `p` is a pre-attach foreign CRT aligned pointer.
        unsafe { migrate_foreign_realloc(p, newsize, align, 0, true, true) }
    }
}

unsafe extern "C" fn thunk_aligned_offset_malloc(
    size: usize,
    align: usize,
    offset: usize,
) -> *mut c_void {
    mi_malloc_aligned_at(size, align, offset).cast()
}

unsafe extern "C" fn thunk_aligned_offset_realloc(
    p: *mut c_void,
    newsize: usize,
    align: usize,
    offset: usize,
) -> *mut c_void {
    if p.is_null() {
        return mi_malloc_aligned_at(newsize, align, offset).cast();
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region.
        unsafe { mi_realloc_aligned_at(p.cast(), newsize, align, offset).cast() }
    } else {
        // SAFETY: `p` is a pre-attach foreign CRT aligned-offset pointer.
        unsafe { migrate_foreign_realloc(p, newsize, align, offset, false, true) }
    }
}

unsafe extern "C" fn thunk_aligned_offset_recalloc(
    p: *mut c_void,
    count: usize,
    size: usize,
    align: usize,
    offset: usize,
) -> *mut c_void {
    let Some(newsize) = count.checked_mul(size) else {
        return ptr::null_mut();
    };
    if p.is_null() {
        let q = mi_malloc_aligned_at(newsize, align, offset);
        if !q.is_null() {
            // SAFETY: `q` is freshly allocated for `newsize` bytes.
            unsafe { ptr::write_bytes(q, 0, newsize) };
        }
        return q.cast();
    }
    if mi_is_in_heap_region(p.cast()) {
        // SAFETY: `p` belongs to a vzalloc heap region.
        unsafe { super::mi_aligned_offset_recalloc(p.cast(), count, size, align, offset).cast() }
    } else {
        // SAFETY: `p` is a pre-attach foreign CRT aligned-offset pointer.
        unsafe { migrate_foreign_realloc(p, newsize, align, offset, true, true) }
    }
}

unsafe extern "C" fn thunk_strdup(s: *const c_char) -> *mut c_char {
    // SAFETY: Caller guarantees `s` is null or a NUL-terminated C string.
    unsafe { mi_strdup(s) }
}

unsafe extern "C" fn thunk_wcsdup(s: *const u16) -> *mut u16 {
    // SAFETY: Caller guarantees `s` is null or a NUL-terminated UTF-16 string.
    unsafe { mi_wcsdup(s) }
}

fn match_symbol(name: &str) -> Option<(*mut c_void, Option<&'static AtomicPtr<c_void>>)> {
    match name {
        "malloc" => Some((thunk_malloc as *const () as *mut c_void, None)),
        "calloc" => Some((thunk_calloc as *const () as *mut c_void, None)),
        "realloc" => Some((thunk_realloc as *const () as *mut c_void, None)),
        "free" => Some((thunk_free as *const () as *mut c_void, Some(&ORIG_FREE))),
        "_msize" => Some((thunk_msize as *const () as *mut c_void, Some(&ORIG_MSIZE))),
        "_expand" => Some((thunk_expand as *const () as *mut c_void, Some(&ORIG_EXPAND))),
        "_recalloc" => Some((thunk_recalloc as *const () as *mut c_void, None)),
        "_aligned_malloc" => Some((thunk_aligned_malloc as *const () as *mut c_void, None)),
        "_aligned_realloc" => Some((thunk_aligned_realloc as *const () as *mut c_void, None)),
        "_aligned_recalloc" => Some((thunk_aligned_recalloc as *const () as *mut c_void, None)),
        "_aligned_free" => Some((
            thunk_aligned_free as *const () as *mut c_void,
            Some(&ORIG_ALIGNED_FREE),
        )),
        "_aligned_msize" => Some((
            thunk_aligned_msize as *const () as *mut c_void,
            Some(&ORIG_ALIGNED_MSIZE),
        )),
        "_aligned_offset_malloc" => {
            Some((thunk_aligned_offset_malloc as *const () as *mut c_void, None))
        }
        "_aligned_offset_realloc" => Some((
            thunk_aligned_offset_realloc as *const () as *mut c_void,
            None,
        )),
        "_aligned_offset_recalloc" => Some((
            thunk_aligned_offset_recalloc as *const () as *mut c_void,
            None,
        )),
        "_strdup" | "strdup" => Some((thunk_strdup as *const () as *mut c_void, None)),
        "_wcsdup" | "wcsdup" => Some((thunk_wcsdup as *const () as *mut c_void, None)),
        // MSVC C++ operator new / operator delete (x64 & x86 mangled names)
        "??2@YAPEAX_K@Z" | "??_U@YAPEAX_K@Z" | "??2@YAPAXI@Z" | "??_U@YAPAXI@Z" => {
            Some((thunk_malloc as *const () as *mut c_void, None))
        }
        "??3@YAXPEAX@Z" | "??_V@YAXPEAX@Z" | "??3@YAXPAX@Z" | "??_V@YAXPAX@Z" => {
            Some((thunk_free as *const () as *mut c_void, Some(&ORIG_FREE)))
        }
        "??3@YAXPEAX_K@Z" | "??_V@YAXPEAX_K@Z" | "??3@YAXPAXI@Z" | "??_V@YAXPAXI@Z" => {
            Some((thunk_free_sized as *const () as *mut c_void, Some(&ORIG_FREE)))
        }
        _ => None,
    }
}

fn is_target_crt_dll(name: &str) -> bool {
    let mut lower = [0u8; 64];
    let bytes = name.as_bytes();
    if bytes.len() > lower.len() {
        return false;
    }
    for (dst, &src) in lower.iter_mut().zip(bytes.iter()) {
        *dst = src.to_ascii_lowercase();
    }
    let s = core::str::from_utf8(&lower[..bytes.len()]).unwrap_or("");
    matches!(
        s,
        "ucrtbase.dll" | "ucrtbased.dll" | "msvcrt.dll"
    ) || s.starts_with("msvcr")
        || s.starts_with("api-ms-win-crt-heap-")
        || s.starts_with("api-ms-win-crt-string-")
        || s.starts_with("api-ms-win-crt-runtime-")
        || s.starts_with("vcruntime140")
}

fn is_system_skip_module(h_module: *mut c_void) -> bool {
    let mut path = [0u8; 512];
    // SAFETY: `h_module` is a valid module handle from `K32EnumProcessModules`, and `path` is 512 bytes.
    let len = unsafe { GetModuleFileNameA(h_module, path.as_mut_ptr(), path.len() as u32) } as usize;
    if len == 0 || len >= path.len() {
        return false;
    }
    let full = core::str::from_utf8(&path[..len]).unwrap_or("");
    let base = full.rsplit(['\\', '/']).next().unwrap_or(full);
    base.eq_ignore_ascii_case("kernel32.dll")
        || base.eq_ignore_ascii_case("kernelbase.dll")
        || base.eq_ignore_ascii_case("ntdll.dll")
}

#[repr(C)]
struct ImageImportDescriptor {
    original_first_thunk: u32,
    time_date_stamp: u32,
    forwarder_chain: u32,
    name: u32,
    first_thunk: u32,
}

unsafe fn patch_module_iat(module_base: *mut u8) -> usize {
    // SAFETY: `module_base` is a loaded PE module handle in the current process.
    unsafe {
        if module_base.is_null() {
            return 0;
        }
        let dos_magic = ptr::read_unaligned(module_base.cast::<u16>());
        if dos_magic != 0x5A4D {
            return 0;
        }
        let e_lfanew = ptr::read_unaligned(module_base.add(0x3C).cast::<i32>());
        if e_lfanew <= 0 || e_lfanew > 0x1_0000 {
            return 0;
        }
        let nt = module_base.add(e_lfanew as usize);
        let nt_sig = ptr::read_unaligned(nt.cast::<u32>());
        if nt_sig != 0x0000_4550 {
            return 0;
        }
        let opt = nt.add(24);
        let opt_magic = ptr::read_unaligned(opt.cast::<u16>());
        let (is_64, rva_count_off, data_dir_off) = match opt_magic {
            0x020B => (true, 108usize, 112usize),  // PE32+
            0x010B => (false, 92usize, 96usize),   // PE32
            _ => return 0,
        };
        let num_rva = ptr::read_unaligned(opt.add(rva_count_off).cast::<u32>());
        if num_rva < 2 {
            return 0;
        }
        let import_rva = ptr::read_unaligned(opt.add(data_dir_off + 8).cast::<u32>());
        let import_size = ptr::read_unaligned(opt.add(data_dir_off + 12).cast::<u32>());
        if import_rva == 0 || import_size == 0 {
            return 0;
        }

        let mut patched = 0usize;
        let mut desc = module_base
            .add(import_rva as usize)
            .cast::<ImageImportDescriptor>();
        loop {
            let name_rva = (*desc).name;
            let first_thunk = (*desc).first_thunk;
            let orig_first_thunk = (*desc).original_first_thunk;
            if name_rva == 0 && first_thunk == 0 {
                break;
            }
            if name_rva != 0 && first_thunk != 0 && orig_first_thunk != 0 {
                let dll_cstr = CStr::from_ptr(module_base.add(name_rva as usize).cast());
                if let Ok(dll_name) = dll_cstr.to_str() {
                    if is_target_crt_dll(dll_name) {
                        let mut int_off = orig_first_thunk as usize;
                        let mut iat_ptr = module_base.add(first_thunk as usize).cast::<usize>();
                        let step = if is_64 { 8usize } else { 4usize };
                        loop {
                            let (is_end, is_ordinal, name_rva_val) = if is_64 {
                                let v = ptr::read_unaligned(module_base.add(int_off).cast::<u64>());
                                (v == 0, (v & (1u64 << 63)) != 0, v as usize)
                            } else {
                                let v = ptr::read_unaligned(module_base.add(int_off).cast::<u32>());
                                (v == 0, (v & (1u32 << 31)) != 0, v as usize)
                            };
                            if is_end {
                                break;
                            }
                            if !is_ordinal {
                                let name_ptr = module_base
                                    .add(name_rva_val + 2)
                                    .cast::<c_char>();
                                if let Ok(sym) = CStr::from_ptr(name_ptr).to_str() {
                                    if let Some((thunk, orig_slot)) = match_symbol(sym) {
                                        let cur = *iat_ptr as *mut c_void;
                                        if cur != thunk {
                                            if let Some(slot) = orig_slot {
                                                save_orig(slot, cur);
                                            }
                                            let mut old_prot = 0u32;
                                            if VirtualProtect(
                                                iat_ptr.cast(),
                                                core::mem::size_of::<usize>(),
                                                PAGE_READWRITE,
                                                &raw mut old_prot,
                                            ) != 0
                                            {
                                                *iat_ptr = thunk as usize;
                                                let _ = VirtualProtect(
                                                    iat_ptr.cast(),
                                                    core::mem::size_of::<usize>(),
                                                    old_prot,
                                                    &raw mut old_prot,
                                                );
                                                patched += 1;
                                            }
                                        }
                                    }
                                }
                            }
                            int_off += step;
                            iat_ptr = iat_ptr.add(1);
                        }
                    }
                }
            }
            desc = desc.add(1);
        }
        patched
    }
}

unsafe extern "system" fn dll_load_notify(
    reason: u32,
    data: *const LdrDllNotificationData,
    _ctx: *mut c_void,
) {
    if reason != 1 || data.is_null() {
        return;
    }
    // SAFETY: `reason == 1` (`LDR_DLL_NOTIFICATION_REASON_LOADED`) guarantees `data.loaded` is active.
    let dll_base = unsafe { (*data).loaded.dll_base };
    let self_mod = SELF_MODULE.load(Ordering::Acquire);
    if dll_base.is_null() || dll_base == self_mod || is_system_skip_module(dll_base) {
        return;
    }
    // SAFETY: `dll_base` is a newly loaded PE module in the current process.
    if unsafe { patch_module_iat(dll_base.cast::<u8>()) } > 0 {
        _mi_set_redirected();
    }
}

fn register_late_dll_hook() {
    if LDR_HOOKED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    // SAFETY: Static ASCII module/symbol names for `ntdll.dll!LdrRegisterDllNotification`.
    unsafe {
        let h_nt = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
        if h_nt.is_null() {
            return;
        }
        let proc = GetProcAddress(h_nt, c"LdrRegisterDllNotification".as_ptr().cast());
        if proc.is_null() {
            return;
        }
        let reg: LdrRegisterDllNotificationFn = core::mem::transmute(proc);
        let mut cookie = ptr::null_mut();
        if reg(0, dll_load_notify, ptr::null_mut(), &raw mut cookie) == 0 {
            LDR_COOKIE.store(cookie, Ordering::Release);
        }
    }
}

pub(crate) fn install_redirect(self_module: *mut c_void) -> bool {
    let _guard = REDIRECT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !self_module.is_null() {
        SELF_MODULE.store(self_module, Ordering::Release);
    }
    seed_orig_from_crt(b"ucrtbase.dll\0");
    seed_orig_from_crt(b"ucrtbased.dll\0");
    seed_orig_from_crt(b"msvcrt.dll\0");
    register_late_dll_hook();

    let mut modules = [ptr::null_mut::<c_void>(); 512];
    let mut needed = 0u32;
    // SAFETY: `GetCurrentProcess()` is a valid pseudo-handle and `modules` holds 512 pointers.
    let ok = unsafe {
        K32EnumProcessModules(
            GetCurrentProcess(),
            modules.as_mut_ptr(),
            core::mem::size_of_val(&modules) as u32,
            &raw mut needed,
        )
    };
    if ok == 0 {
        return false;
    }
    let count = ((needed as usize) / core::mem::size_of::<*mut c_void>()).min(modules.len());
    let mut total_patched = 0usize;
    for &m in &modules[..count] {
        if m.is_null() || m == self_module || is_system_skip_module(m) {
            continue;
        }
        // SAFETY: `m` is a live loaded PE module in the current process.
        total_patched += unsafe { patch_module_iat(m.cast::<u8>()) };
    }
    if total_patched > 0 {
        _mi_set_redirected();
        true
    } else {
        false
    }
}

#[no_mangle]
pub extern "C" fn mi_win_redirect_attach() -> bool {
    let mut self_mod = ptr::null_mut::<c_void>();
    // SAFETY: `mi_win_redirect_attach` is a valid code address inside this module.
    unsafe {
        let _ = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            mi_win_redirect_attach as *const c_void,
            &raw mut self_mod,
        );
    }
    install_redirect(self_mod)
}

/// # Safety
/// Standard Windows `DllMain` entrypoint invoked by the OS loader.
#[cfg(not(test))]
#[no_mangle]
pub unsafe extern "system" fn DllMain(
    hinst: *mut c_void,
    reason: u32,
    _reserved: *mut c_void,
) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        let _ = install_redirect(hinst);
    }
    1
}
