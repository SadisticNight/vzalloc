# vzalloc

A high-performance, pure-Rust memory allocator with Microsoft **[mimalloc](https://github.com/microsoft/mimalloc)** (v3.7.3, `MI_MALLOC_VERSION = 373`) API/ABI parity, formally verified with **Verus + Z3** and audited under **Miri**.

## Features

- **100% Pure Rust**: Zero C dependencies in the allocator itself (`crates/mi-cabi/include/` headers are strictly external SDK bindings for C/C++ consumers).
- **Formally Verified Core (`mi-core`)**: All size-class math, alignment arithmetic, segment/slice bitmaps, page state machines, and overflow bounds are `#![no_std]`, `#![forbid(unsafe_code)]`, and proven with **Verus + Z3** at zero runtime cost.
- **Lock-Free Fast Path & Concurrency**: Inlined thread-local free-lists with zero locks or atomics on the fast path, lock-free `CAS` cross-thread remote freeing, abandoned page reclamation, and subproc/arena isolation.
- **Bounded Memory & Delayed Purge**: High-water-mark tracking and OS page purging (`VirtualFree` / `madvise`) to reclaim temporary spikes without page-fault thrashing.
- **Drop-In C/C++ ABI (`mi-cabi`)**: Exposes `vzalloc.dll` / `libvzalloc.so` / `libvzalloc.dylib` with `mimalloc` v3.7.3 symbols, `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES` support, and Windows PE IAT + `LdrRegisterDllNotification` dynamic CRT redirection.

## Safety & `unsafe` Architecture

A system allocator (`GlobalAlloc` / `malloc`) requires `unsafe` only at the OS virtual-memory syscall boundary and raw pointer free-lists. `vzalloc` isolates all allocator invariants inside safe, formally verified Rust:

| Crate | `unsafe` Policy | Responsibility | Verification |
| --- | --- | --- | --- |
| `mi-core` | `#![forbid(unsafe_code)]` (`0` blocks) | Size classes, `align_up`, `aligned_at` offsets, slice bitmaps, page states, overflow safety | **Verus + Z3** (`119 verified, 0 errors`) |
| `mi-sys` | `#![deny(unsafe_op_in_unsafe_fn)]` | Minimal OS virtual memory (`VirtualAlloc`, `mmap`/`madvise`, NUMA, THP) + mock backend | Miri mock tests + native OS tests |
| `mi-alloc` | `#![deny(unsafe_op_in_unsafe_fn)]` | `GlobalAlloc`, lock-free TLS, intrusive free-lists, arenas/subprocs, `Strict Provenance` | **Miri** (`cargo +nightly miri test`) |
| `mi-cabi` | `#![deny(unsafe_op_in_unsafe_fn)]` | `mimalloc` v3.7.3 C/C++ ABI, Windows PE IAT override, `LD_PRELOAD` | Strict C11/C++17, `clang --analyze`, UBSan |

Every `unsafe` block outside `mi-core` carries an explicit `// SAFETY:` comment referencing the `mi-core` invariant or OS precondition that guarantees soundness, and pointer provenance is checked under Miri.

## Quick Start

### Rust (`#[global_allocator]`)

Add `vzalloc` to `Cargo.toml` (`vzalloc = { version = "0.1", features = ["std"] }`) and register `VzAlloc` as the global allocator (this routes all `Box`, `Vec`, `String`, and standard heap allocations through `vzalloc`):

```rust
use vzalloc::VzAlloc;

#[global_allocator]
static GLOBAL: VzAlloc = VzAlloc;

fn main() {
    let data = vec![1u64, 2, 3, 4];
    assert_eq!(data.len(), 4);
}
```

### C / C++ (`mi-cabi`)

Build the shared/static library:

```sh
RUSTFLAGS="-C target-cpu=x86-64-v2" cargo build -p mi-cabi --release
# Optional drop-in malloc/new override:
RUSTFLAGS="-C target-cpu=x86-64-v2" cargo build -p mi-cabi --release --features override
```

- **Explicit API**: `#include "mimalloc.h"` (and `"mimalloc-stats.h"`) and link `-lvzalloc`.
- **Linux (`LD_PRELOAD`)**: `LD_PRELOAD=/path/to/libvzalloc.so ./your_app` (built with `--features override`).
- **Windows (Dynamic CRT Override)**: Link `vzalloc.dll` built with `--features override` to patch loaded PE IATs and late-loaded DLLs via `LdrRegisterDllNotification`.

## Verification & Testing

```sh
# Formal verification (Verus + Z3)
sh ./scripts/verify-verus.sh       # Linux / macOS
.\scripts\verify-verus.ps1         # Windows

# Undefined Behavior & Strict Provenance checks (Miri)
cargo +nightly miri test -p vzalloc --lib
cargo +nightly miri test -p vzalloc --features std --lib explicit::tests

# Strict Clippy & full Rust test suite
cargo clippy --workspace --all-targets --release -- -D warnings
cargo test --workspace --release
```

CI runs Verus + Z3, Miri, Linux (`clang --analyze`, UBSan, `stress_cabi.c`, `LD_PRELOAD`), macOS (`clang --analyze`, UBSan, `stress_cabi.c`), Android ARM64, and iOS device/simulator builds.

## Benchmarks

Measured on Windows `x86-64-v2` (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`) comparing `vzalloc` against Microsoft `mimalloc` C:

| Workload | `vzalloc` | `mimalloc` C | Relative |
| --- | ---: | ---: | ---: |
| `single 64B` | **88.73 M ops/s** | 27.19 M ops/s | **3.26x faster** |
| `mixed` | **60.92 M ops/s** | 16.05 M ops/s | **3.80x faster** |
| `mt-4x64B` | **147.05 M ops/s** | 51.04 M ops/s | **2.88x faster** |
| `xthread-64B` | **16.81 M ops/s** | 11.82 M ops/s | **1.42x faster** |
| `rss-64MiB` resting RSS | **7.11 MiB** | 8.30 MiB | **-14.3% RSS** |

## Author

- **Luis Morinigo** — [LinkedIn](https://www.linkedin.com/in/luis-morinigo/)

## Acknowledgments

`vzalloc` is a pure-Rust implementation inspired by Microsoft Research's **[mimalloc](https://github.com/microsoft/mimalloc)** (v3.7.3) by Daan Leijen.

## License

Licensed under the [MIT License](LICENSE).
