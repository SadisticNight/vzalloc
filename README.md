# vzalloc

**Pure-Rust memory allocator with Microsoft `mimalloc` v3.7.3 API/ABI parity (`MI_MALLOC_VERSION = 373`), formally verified with Verus + Z3 and audited under Miri.**

> `vzalloc` itself is **100% pure Rust** — it has zero C runtime dependencies and does not compile or depend on any `.h` files. The headers under `crates/mi-cabi/include/` (`mimalloc.h`, `mimalloc-override.h`, `mimalloc-new-delete.h`, `mimalloc-stats.h`) are strictly external SDK headers provided for C/C++ consumers linking against `vzalloc`.

---

## `unsafe` Boundary & Formal Verification Architecture

A system allocator (`GlobalAlloc` / `malloc`) cannot avoid `unsafe` at the OS virtual-memory syscall boundary and raw pointer free-lists, so `vzalloc` isolates **all** allocator math, invariants, and state machines inside safe, formally verified Rust:

| Crate | `unsafe` Policy | Responsibility | Verification |
| --- | --- | --- | --- |
| **`crates/mi-core`** | **`#![forbid(unsafe_code)]`** (`0` `unsafe` blocks) | `#![no_std]` pure logic: size classes (`bin_from_size`, `block_size`), `align_up`, `aligned_at` interior offsets, segment/slice bitmaps, page state machine, anti-overflow layout arithmetic | **Verus + Z3** (`119 verified, 0 errors`, zero runtime cost) |
| **`crates/mi-sys`** | `#![deny(unsafe_op_in_unsafe_fn)]` | Minimal OS virtual memory (`VirtualAlloc`/`VirtualFree`/NUMA on Windows; `mmap`/`munmap`/`madvise`/THP on Linux/macOS/Android/iOS) + deterministic mock backend | Miri mock tests + native OS tests |
| **`crates/mi-alloc`** | `#![deny(unsafe_op_in_unsafe_fn)]` | `GlobalAlloc`, lock-free TLS, intrusive free-lists, arenas/subprocs, abandoned page reclamation, high-water-mark delayed purge, `Strict Provenance` | **Miri** (`cargo +nightly miri test`), `zero_growth_after_warmup`, multi-threaded stress |
| **`crates/mi-cabi`** | `#![deny(unsafe_op_in_unsafe_fn)]` | `mimalloc` v3.7.3 C/C++ ABI (`vzalloc.dll` / `libvzalloc.so` / `libvzalloc.dylib`), Windows PE IAT + `LdrRegisterDllNotification` dynamic CRT override, `LD_PRELOAD` | Strict C11/C++17 (`-Wall -Wextra -Wpedantic -Wconversion -Wsign-conversion -Wshadow -Werror`), `clang --analyze`, UBSan |

### `unsafe` Audit Rules
1. **`crates/mi-core` contains zero `unsafe`**: enforced by `#![forbid(unsafe_code)]` and verified in CI (`grep -rn "unsafe" crates/mi-core/`).
2. **Every `unsafe` block outside `mi-core` requires a `// SAFETY:` justification** immediately above it, citing the specific `mi-core` invariant or OS precondition that makes it sound.
3. **No C-style pointer UB**: pointer arithmetic uses `Strict Provenance` (`NonNull`, `UnsafeCell`, `MaybeUninit`, `AtomicPtr` with minimal justified memory orderings), checked under `cargo +nightly miri test`.

---

## Quickstart

### Rust (`#[global_allocator]`)
```rust
use mi_alloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;
```

### C / C++ (`mi-cabi`)
Build the shared/static library with `x86-64-v2` (or `x86-64-v3`):
```bash
RUSTFLAGS="-C target-cpu=x86-64-v2" cargo build -p mi-cabi --release
# Optional drop-in malloc/new override:
RUSTFLAGS="-C target-cpu=x86-64-v2" cargo build -p mi-cabi --release --features override
```
- **Explicit API**: `#include "mimalloc.h"` (and `"mimalloc-stats.h"`) and link `-lvzalloc`.
- **Linux `LD_PRELOAD`**: `LD_PRELOAD=/path/to/libvzalloc.so ./your_app` (built with `--features override`).
- **Windows dynamic CRT override**: link `vzalloc.dll` built with `--features override` (patches loaded PE IATs and hooks late-loaded DLLs via `LdrRegisterDllNotification`).

---

## Verification & Testing

```bash
# Formal verification (Verus + Z3)
./scripts/verify-verus.sh          # Linux/macOS
.\scripts\verify-verus.ps1         # Windows

# Miri UB check (Strict Provenance + lock-free/arena paths)
cargo +nightly miri test -p mi-alloc --lib
cargo +nightly miri test -p mi-alloc --features std --lib explicit::tests

# Clippy & full Rust test suite
cargo clippy --workspace --all-targets --release -- -D warnings
cargo test --workspace --release
```

CI (`.github/workflows/build-and-verify.yml`) runs Verus + Z3, Miri, Linux (`clang --analyze` + UBSan + `stress_cabi` + `LD_PRELOAD`), macOS (`clang --analyze` + UBSan + `stress_cabi`), Android ARM64, and iOS device/simulator builds.

---

## Measured Windows `x86-64-v2` Benchmark vs Microsoft `mimalloc` C

| Workload | `vzalloc` | `mimalloc` C |
| --- | --- | --- |
| `single 64B` | **88.73 M ops/s** | 27.19 M ops/s |
| `mixed` | **60.92 M ops/s** | 16.05 M ops/s |
| `mt-4x64B` | **147.05 M ops/s** | 51.04 M ops/s |
| `xthread-64B` | **16.81 M ops/s** | 11.82 M ops/s |
| `rss-64MiB` resting RSS | **7.11 MiB** | 8.30 MiB |
