# qb-rs Compactation Notes

This document is for the next agent/Claude session. It summarizes the current state of the `qb-rs` experiment, the benchmark problem, what was changed, and what still needs attention.

## Goal

`qb-rs` is intended to be a Rust wrapper over the real C++ `qb::lockfree::mpsc::ringbuffer`, not a qbrust-compatible semantic layer.

The purpose is to answer:

> Is `qb-rs` close enough to raw qb C++ that it can be used as the qb reference when comparing with other Rust MPSC queues?

Important consequence: `qb-rs` should preserve qb's explicit producer-index model. It should not emulate qbrust's implicit thread-local lane assignment.

## Current Workspace Layout

Workspace root:

- `qbrust/`: Rust MPSC implementation.
- `cached-qbrust/`: cached facade over qbrust.
- `qb-rs/`: Rust wrapper over C++ qb.
- `qb/`: root copy of C++ qb for standalone C++ benchmarks.
- `qb-rs/qb/`: vendored copy of C++ qb used by `qb-rs` itself.
- `benches/qb_mpsc_bench.cpp`: raw C++ qb benchmark.
- `benches/build_qb_bench.sh`: builds raw C++ qb benchmark.
- `benches/qb_rs_mpsc.rs`: Rust Criterion benchmark for `qb-rs`, mirroring `qb_mpsc_bench.cpp`.
- `benches/qbrust_mpsc.rs`: qbrust Criterion benchmark moved out of `qbrust/benches`.

## qb-rs API Shape

`qb-rs` now exposes explicit producers, mirroring qb C++:

```rust
let (mut consumer, producers) = qb_rs::mpsc::channel_with_producers::<u64, 4096>(num_producers);

let producer0 = producers.into_iter().next().unwrap();
producer0.enqueue(1);
producer0.enqueue_all(&[1, 2, 3]);
producer0.enqueue_batch(&[1, 2, 3]);

consumer.dequeue();
consumer.consume_all_slices(|slice| {});
```

`channel_with_producers` returns:

```rust
(Consumer<T, CAPACITY>, Vec<Producer<T, CAPACITY>>)
```

Each `Producer` owns a fixed qb producer index. There is no TLS lane cache anymore.

Removed from earlier design:

- Thread-local producer lane assignment.
- `UnsafeCell` TLS cache.
- qbrust-like implicit lane semantics.
- `Clone` for producer handles.

This was changed because `qb-rs` should be a low-level qb wrapper, not a qbrust emulation layer. A qbrust-like API can be built later on top of this explicit wrapper if needed.

## Generated C++ Bridge

`qb-rs/build.rs` generates a C++ bridge and Rust FFI bindings.

C++ queue specializations look like:

```cpp
template <std::size_t Size>
struct alignas(8) Slot {
    std::array<std::uint8_t, Size> bytes{};
};

template <std::size_t Capacity, std::size_t Size>
using Queue = qb::lockfree::mpsc::ringbuffer<Slot<Size>, Capacity, 0>;
```

Supported capacities currently include powers of two up to `524288`:

```text
16, 32, 64, 128, 256, 512, 1024, 2048, 4096,
8192, 16384, 32768, 65536, 131072, 262144, 524288
```

Supported type-size buckets:

```text
1, 2, 4, 8, 16, 32, 64, 128, 256
```

The wrapper supports `T: Copy + Send` only.

Rust rejects unsupported layout at channel construction:

- `size_of::<T>()` rounded to next power of two must be `<= 256`.
- `align_of::<T>() <= 8`.

## Direct vs Copying Paths

There are two bridge paths.

Direct path:

- Used when Rust `T` has the same storage layout as the generated C++ slot.
- Condition:

```rust
size_of::<T>() == slot_storage_size(size_bucket::<T>()) && align_of::<T>() >= 8
```

For `u64`/`usize`, this is true because `Slot<8>` has size 8 and align 8.

Direct path functions:

- `enqueue_direct`
- `enqueue_all_direct`
- `enqueue_some_direct`
- `dequeue_direct`
- `consume_all_direct`

Fallback path:

- Used for non-layout-compatible types, for example `u32` because `Slot<4>` with align 8 has stride 8.
- Copies bytes into/out of slot storage.

## Important Benchmark Bug Found

The first `qb-rs` vs qb C++ comparison was unfair because `qb-rs` was using `dequeue` in `consume_all_slices`.

Raw qb C++ benchmark uses:

```cpp
ring.consume_all(lambda)
```

That gives the callback slices/pointers into the internal qb ring storage. No copy.

Earlier `qb-rs` used:

```rust
consumer.consume_all_slices(...)
```

but internally called C++ `dequeue`, copying from the qb ring into a Rust buffer before invoking the Rust closure.

That meant the Rust wrapper measured extra consumer-side copies that the C++ benchmark did not measure.

Fix implemented:

- Added C++ bridge function `consume_all_direct`.
- It calls `qb::ringbuffer::consume_all` directly.
- The C++ lambda calls a Rust callback with the pointer/count to the internal qb slice.
- Rust creates a temporary `&[T]` valid only inside the callback.
- This is zero-copy for layout-compatible types like `u64`/`usize`.

This made `qb-rs` much closer to raw qb C++ in several batch cases.

## C ABI Inline / LTO Work

`qb-rs` has feature `cxx-lto`, enabled by default:

```toml
[features]
default = ["cxx-lto"]
cxx-lto = []
```

When enabled, `build.rs` compiles the generated C++ bridge with:

```text
clang++ -O3 -emit-llvm -fno-exceptions -fno-rtti
rust-toolchain opt -passes=default<O3>
rust-toolchain llvm-ar rc libqb_rs_bridge.a
```

Workspace `.cargo/config.toml` configures Rust for linker-plugin LTO:

```toml
[build]
rustflags = [
    "-Clinker=clang++",
    "-Clink-arg=-fuse-ld=/var/home/leonardogiovannoni/Src/Concurrency/mpsc_qs/.cargo/bin/ld.lld",
    "-Clinker-plugin-lto",
    "-Clto=fat",
    "-Ccodegen-units=1",
    "-Cembed-bitcode=yes",
    "-Ctarget-cpu=native",
    "-Zdylib-lto",
]
```

`.cargo/bin/ld.lld` is a small wrapper that invokes the `rust-lld` bundled with the active Rust toolchain. This avoids the host system `lld` version mismatch.

Why this was necessary:

- `rustc` uses LLVM 22.1.2.
- System `clang++/lld` is LLVM 21.1.8.
- Direct use of system `lld` failed with an LLVM bitcode mismatch.
- Using Rust's bundled `rust-lld` works.

Generated C ABI wrappers were marked:

```cpp
#define QBRS_ALWAYS_INLINE __attribute__((always_inline, used)) inline
```

The first attempt used only `always_inline inline`, but debug/test links failed because symbols were not emitted. Adding `used` fixed symbol emission.

The main LTO blocker was C++ EH metadata: `qb/system/lockfree/spinlock.h` includes `qb/system/timestamp.h`, which contains `try`/`catch`. Clang attached `personality ptr @__gxx_personality_v0` to every generated bridge function, blocking Rust/C++ inlining.

Current fix:

- The generated bridge defines a minimal `qb::lockfree::SpinLock` behind `QB_SPINLOCK_H` before including `mpsc.h`.
- This avoids pulling in `timestamp.h` in the bridge TU.
- The bridge now compiles with `-fno-exceptions -fno-rtti`.
- `llvm-dis target/.../qb_rs_bridge.bc` shows zero `personality ptr` and zero `__gxx_personality_v0`.
- `nm -C target/release/bench_qb_rs` shows hot symbols like `qbrs_mpsc_enqueue_all_direct_c4096_s8` and `qbrs_mpsc_consume_all_blackbox_c4096_s8` are not present in the final binary.
- `consume_all_blackbox` now loads a scalar before the inline asm sink, matching the raw C++ benchmark. The previous memory-only asm operand acted as a barrier but did not force per-item loads after LTO.
- Rust uses `-Ctarget-cpu=native` to match raw `clang++ -march=native`; this makes the single-item producer path use BMI2 `mulx` like the raw C++ build.

## Benchmarks

Raw qb C++ benchmark:

```bash
bash benches/build_qb_bench.sh --build-only
./target/qb_mpsc_bench
```

`qb-rs` benchmark:

```bash
cargo bench -p qb-rs --bench mpsc -- qb_rs/mpsc/sweep --warm-up-time 1 --measurement-time 1 --sample-size 10
```

Standalone `qb-rs` benchmark with the same median-of-10 methodology and C++ asm sink as `qb_mpsc_bench.cpp`. It uses `pthread_create` directly for producer workers to avoid measuring Rust `std::thread` setup/drop overhead in the timed region:

```bash
cargo build --release -p qb-rs --bin bench_qb_rs
./target/release/bench_qb_rs
```

Raw qb built with clang/LLVM. This is the primary comparison for `qb-rs`:

```bash
CXX=clang++ bash benches/build_qb_bench.sh --build-only
./target/qb_mpsc_bench
```

Both benchmarks use:

- `ITEMS_PER_PROD = 200000`
- `LANE_CAP = 4096`
- thread counts: `1, 2, 4, 8`
- batch sizes: `1, 4, 8, 16, 32`

The raw C++ benchmark and `bench_qb_rs` both report median over a fixed sample loop. The Criterion benchmark is still useful for Rust-side tracking, but its statistics and callback shape are not identical to the raw C++ harness. `bench_qb_rs` intentionally uses a lower-level pthread harness; it is better for queue-wrapper parity, while Rust `std::thread` is better for end-to-end Rust runtime cost.

Recent raw qb C++ results after rebuild with default `c++`/GCC, kept only as secondary compiler context:

```text
qb/mpsc/1p/batch_1      134.00 Melem/s
qb/mpsc/1p/batch_4      220.94 Melem/s
qb/mpsc/1p/batch_8      662.87 Melem/s
qb/mpsc/1p/batch_16     1.31093 Gelem/s
qb/mpsc/1p/batch_32     1.42531 Gelem/s
qb/mpsc/2p/batch_16     1.76984 Gelem/s
qb/mpsc/4p/batch_16     1.96515 Gelem/s
qb/mpsc/8p/batch_16     1.47835 Gelem/s
```

Recent raw qb C++ results with `CXX=clang++`:

```text
qb/mpsc/1p/batch_1       48.14 Melem/s
qb/mpsc/1p/batch_4       94.68 Melem/s
qb/mpsc/1p/batch_8      125.54 Melem/s
qb/mpsc/1p/batch_16     379.86 Melem/s
qb/mpsc/1p/batch_32     566.63 Melem/s
qb/mpsc/2p/batch_16     920.87 Melem/s
qb/mpsc/4p/batch_16       1.05878 Gelem/s
qb/mpsc/8p/batch_16     892.74 Melem/s
```

Recent `qb-rs` results after zero-copy consume fix:

```text
qb_rs/mpsc/sweep/1p/batch_1     44.789 Melem/s
qb_rs/mpsc/sweep/1p/batch_4     124.80 Melem/s
qb_rs/mpsc/sweep/1p/batch_8     121.82 Melem/s
qb_rs/mpsc/sweep/1p/batch_16    281.35 Melem/s
qb_rs/mpsc/sweep/1p/batch_32    612.05 Melem/s
qb_rs/mpsc/sweep/2p/batch_16    1.2409 Gelem/s
qb_rs/mpsc/sweep/4p/batch_16    1.5140 Gelem/s
qb_rs/mpsc/sweep/8p/batch_16    1.2690 Gelem/s
```

Recent standalone `qb-rs` results after the no-personality LTO fix, scalar-load blackbox, `-Ctarget-cpu=native`, and pthread harness:

```text
qb_rs/mpsc/1p/batch_1       64.86 Melem/s
qb_rs/mpsc/1p/batch_4      115.16 Melem/s
qb_rs/mpsc/1p/batch_8      171.46 Melem/s
qb_rs/mpsc/1p/batch_16     611.55 Melem/s
qb_rs/mpsc/1p/batch_32     832.45 Melem/s
qb_rs/mpsc/2p/batch_16       1.03051 Gelem/s
qb_rs/mpsc/4p/batch_16       1.11673 Gelem/s
qb_rs/mpsc/8p/batch_16     847.52 Melem/s
```

The zero-copy consume fix improved many cases substantially, e.g.:

- `2p batch16`: from roughly 537 Melem/s to roughly 1.24 Gelem/s.
- `4p batch8`: from roughly 390 Melem/s to roughly 1.41 Gelem/s.
- `4p batch16`: from roughly 799 Melem/s to roughly 1.51 Gelem/s.

## Remaining Benchmark Gap / Suspected Issues

The target comparison is raw qb built with `clang++` versus `qb-rs`, because `qb-rs` uses clang/LLVM bitcode for cross-language LTO. With the pthread benchmark harness, `qb-rs` is at parity or faster on recent local runs. GCC raw C++ results are useful secondary compiler context only.

Possible contributors:

1. C callback boundary in `consume_all_direct`.
   Even with LTO, the C++ `consume_all` lambda calls a Rust callback function pointer. This may prevent inlining of the consumer callback loop into the qb traversal. Raw C++ has the callback lambda fully in C++ and inlineable.

2. C ABI dispatch/match layer.
   Rust calls generated dispatch functions selected by `(capacity, size)`. These should constant-fold for monomorphized `T, CAPACITY`, but verify generated assembly if needed.

3. `Producer` API used to cross a C ABI symbol per batch/single enqueue.
   After the no-personality LTO fix, `nm` no longer shows the hot bridge symbols in final benchmark binaries. Inspect assembly if stronger proof is needed.

4. Benchmark statistics differ.
   C++ reports median from its own loop. Criterion uses its own sampling/statistics. Use `bench_qb_rs` for exact median-loop comparisons.

5. Thread harness differs between raw C++ and standalone `qb-rs`.
   Raw C++ uses `std::thread`; standalone `qb-rs` uses `pthread_create` directly to avoid Rust runtime overhead. This is intentional for queue-wrapper parity, but should be called out when presenting results.

## Suggested Next Steps

1. Compare `bench_qb_rs` and raw qb with `CXX=clang++` side-by-side before attributing any row-level gap to Rust.

2. Inspect final assembly for `bench_qb_rs` if needed.
   `nm` confirms the hot `qbrs_mpsc_*_c4096_s8` symbols are gone, but assembly can show whether all Rust dispatch branches constant-folded as expected.

3. Consider a Rust-side consumer callback specialized to just count/black-box pointer, or C++ bridge variants that consume internally for benchmark purposes.
   But be careful: if the goal is measuring the wrapper API, the callback boundary is part of the wrapper cost.

4. If we want `qb-rs` to be a pure qb reference with minimal overhead, add lower-level unsafe functions that expose raw internal slice callback semantics more directly.

5. If we later want qbrust-like API, build it as a separate layer on top of this explicit producer-index `qb-rs`, not inside `qb-rs` itself.

## Useful Commands

```bash
cargo test -p qb-rs
cargo build --release -p qb-rs --bin bench_qb_rs && ./target/release/bench_qb_rs
cargo bench -p qb-rs --bench mpsc -- qb_rs/mpsc/sweep --warm-up-time 1 --measurement-time 1 --sample-size 10
bash benches/build_qb_bench.sh --build-only
./target/qb_mpsc_bench
CXX=clang++ bash benches/build_qb_bench.sh --build-only && ./target/qb_mpsc_bench
cargo bench -p cached-qbrust --bench fair_compare -- mpsc/fair_compare_batch16 --warm-up-time 1 --measurement-time 1 --sample-size 10
```

## Known Warnings

Workspace builds still print warnings from vendored `cached-qbrust/third-party/mpsc` and its nested crates because Cargo treats path dependencies under the workspace tree in an awkward way. These warnings are unrelated to `qb-rs`.
