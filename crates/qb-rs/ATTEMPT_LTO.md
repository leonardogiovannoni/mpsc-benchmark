# Cross-Language LTO Attempt: Rust wrapper ↔ C++ qb MPSC

Goal: match the performance of the raw C++ `qb/mpsc` benchmark from Rust by having the
LLVM LTO inliner eliminate the FFI call overhead across the language boundary.

Status: the cross-language LTO blocker described below has been fixed. The generated
bridge now avoids qb's exception-using timestamp header, compiles with
`-fno-exceptions -fno-rtti`, and the final `qb-rs` binaries no longer expose the hot
`qbrs_mpsc_*_c4096_s8` bridge symbols.

---

## Baseline Numbers

**C++ (`target/qb_mpsc_bench`)**

| config        | batch_1 (Melem/s) | batch_8 | batch_32 |
|---------------|:-----------------:|:-------:|:--------:|
| 1p            | 140               | 634     | 1365     |
| 2p            | 337               | 1451    | 1791     |
| 4p            | 1198              | 1867    | 1942     |
| 8p            | 1206              | 1415    | 1465     |

**Rust wrapper (`target/release/bench_qb_rs`)** — older numbers before the fix

| config        | batch_1 (Melem/s) | batch_8 | batch_32 |
|---------------|:-----------------:|:-------:|:--------:|
| 1p            | 53                | 491     | 931      |
| 2p            | 106               | 909     | 1088     |
| 4p            | 265               | 1071    | 1129     |
| 8p            | 580               | 816     | 865      |

Those older numbers mixed an uninlined Rust wrapper with stale raw C++ results. The
primary comparison for this project is raw qb built with `clang++` versus `qb-rs`, since
`qb-rs` uses clang/LLVM bitcode for cross-language LTO. GCC raw C++ results are useful
secondary compiler context only, not the target baseline for wrapper overhead.

---

## Root Cause Analysis

### Why the FFI boundary isn't being inlined

1. **LLVM version mismatch (original root cause)**  
   System clang++ is LLVM 21. rustc embeds LLVM 22. ThinLTO cannot inline across
   different LLVM bitcode versions. Confirmed via `llvm-dis` / `nm` showing symbols
   as unresolved `W` (weak) in the final binary.

2. **`personality ptr @__gxx_personality_v0` on every C++ bridge function**  
   Even after fixing the version mismatch, every `define` in the C++ bitcode has
   `personality ptr @__gxx_personality_v0`. This is emitted by clang because the
   bridge TU transitively includes `qb/system/timestamp.h` (via `spinlock.h`), which
   contains `try`/`catch` blocks inside `noexcept` methods. The LLVM LTO inliner
   refuses to inline a function with a personality pointer into a Rust frame (which
   has none), because merging personality pointers requires EH infrastructure on the
   caller side.  
   - The function bodies themselves are **clean** — no `invoke`, no `landingpad` — but
     the `personality ptr` on the `define` line is sufficient to block inlining.

---

## What Was Tried

### 1. ThinLTO → Fat LTO (`.cargo/config.toml`)

Changed from `-Clto=thin` to `-Clto=fat` with `-Ccodegen-units=1`.  
Fat LTO includes bitcode from linked archives in the main optimization pass.  
**Result:** Did not fix inlining because the LLVM version mismatch still existed at
the time.

### 2. LLVM 21 → LLVM 22 bitcode upgrade (`build_with_lto_upgrade`)

Added a custom build pipeline in `build.rs` (`cxx-lto` feature):

```
clang++-21 -c -emit-llvm -O3 → qb_rs_bridge_native.bc (LLVM 21)
  opt-22 -O3                  → qb_rs_bridge.bc        (LLVM 22)
  llvm-ar-22 rc               → libqb_rs_bridge.a
```

`opt` and `llvm-ar` are found via `rustup show active-toolchain` → rustup toolchain
`lib/rustlib/<target>/bin/`.  
**Result:** LLVM 22 bitcode confirmed in the archive. Inlining still did not happen
because of the `personality ptr` issue (root cause 2 above).

### 3. `-fno-exceptions -fno-rtti` on the C++ compilation

Added to remove all EH infrastructure from the TU.  
**Initial result:** Immediate build failure — `qb/system/timestamp.h:707` uses a `try`
block inside a `noexcept` function. Cannot disable exceptions while that header is
included.

**Final result:** Fixed by generating a minimal `qb::lockfree::SpinLock` in the bridge
TU before including `qb/system/lockfree/mpsc.h`, guarded by `QB_SPINLOCK_H`. That avoids
including `qb/system/lockfree/spinlock.h`, which avoids `qb/system/timestamp.h` and its
`try`/`catch` blocks. With that shim in place, `-fno-exceptions -fno-rtti` works.

### 4. `noexcept` on bridge template functions

Added `noexcept` to all five hot-path template functions (`enqueue_one_direct`,
`enqueue_all_direct`, `enqueue_some_direct`, `dequeue_direct`,
`consume_all_blackbox`) and to their corresponding extern "C" wrapper instantiations.  
`llvm-dis` confirmed `nounwind` appears in attribute set `#1`.  
**Result:** `nounwind` attribute is present in the IR. However the `personality ptr
@__gxx_personality_v0` clause remains on the `define` line (clang does not strip it
even for `noexcept` functions when the TU contains other exception-throwing code).
Inlining still blocked.

### 5. Strip `personality ptr` via `llvm-dis` text editing

In `build_with_lto_upgrade`, disassemble the native BC with `llvm-dis`, then do a
string-replace to remove ` personality ptr @__gxx_personality_v0` from `define`
lines.  
**Result:** `opt` rejected the modified `.ll` with `input module is broken!`. The
`define` line can reference `personality ptr` even if no `landingpad` exists; removing
it while other blocks still structurally reference it produces invalid IR.  
**Status:** Reverted.

### 6. `-passes=default<O3>` in `opt` (hoping simplifycfg strips personality)

Switched opt invocation from `-O3` to `-passes=default<O3>` in the hope that the
new-PM pipeline's `function-attrs` and `simplifycfg` passes would automatically
remove the personality pointer from `nounwind` functions with no `invoke`.  
**Result:** `personality ptr` still present in the upgraded BC. No change in inlining
behaviour. Binary identical to previous build.  
**Status:** Change kept (new-PM syntax is more correct) but had no effect on the
blocker.

---

## Current State

| component | file | state |
|-----------|------|-------|
| Build pipeline | `build.rs` | `cxx-lto` feature: clang→BC → rust-toolchain `opt` → `llvm-ar` |
| Cargo flags | `.cargo/config.toml` | `-Clto=fat -Ccodegen-units=1 -Clinker-plugin-lto -Ctarget-cpu=native -Zdylib-lto` |
| Bridge headers | `generate_cpp()` in `build.rs` | minimal `SpinLock` shim avoids `timestamp.h` |
| Bridge compile flags | `build_with_lto_upgrade()` | `-fno-exceptions -fno-rtti` now enabled |
| Bitcode quality | `qb_rs_bridge.bc` | zero `personality ptr`, zero `__gxx_personality_v0` |
| Inlining | final binary | hot `qbrs_mpsc_*_c4096_s8` symbols are not present in `nm` output |
| Benchmark sink | `consume_all_blackbox` | scalar load plus `asm("" :: "r,m")`, matching raw C++ load shape |

---

## Remaining Benchmark Question

The original LTO blocker is resolved. The remaining question is compiler parity:

- The target comparison is raw qb built with `clang++` versus `qb-rs`.
- In that comparison, `qb-rs` is now close to raw qb and faster in several rows, but not
  uniformly faster/slower across the sweep.
- GCC raw C++ may still be faster in many configurations, but that is compiler/codegen
  context rather than the wrapper-overhead baseline.

---

## Possible Next Steps

1. Compare `bench_qb_rs` against raw qb built with `CXX=clang++` side-by-side.

2. Inspect final assembly for a standalone `bench_qb_rs` binary if further proof is
   needed. `nm` already shows the hot bridge symbols are gone.

3. If individual clang rows still diverge, inspect assembly for those exact cases before
   changing wrapper code.

4. Keep `bench_qb_rs` as the apples-to-apples Rust harness; Criterion results are still
   useful but mix in different statistics and callback shape.
