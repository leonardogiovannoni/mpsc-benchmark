# mpsc-benchmark — Benchmark Strategy

This crate contains all fair, head-to-head benchmarks comparing the MPSC
implementations in this workspace.  The rules in this document are the single
source of truth for measurement methodology.

---

## 1. Implementations under test

| Identifier | Language | Description |
|------------|----------|-------------|
| `lanebag`  | Rust     | Dynamic per-thread SPSC lanes backed by `CowVec<LaneArc<T>>`. One allocation per lane. |
| `qb-rs`    | Rust+C++ | Thin Rust wrapper over `qb::lockfree::mpsc` (C++ ring-buffer). |
| `qb_cpp`   | C++      | Native `qb::lockfree::mpsc::ringbuffer` benchmark, compiled by `build.rs`. |

All three use **one SPSC ring per producer thread**.  The difference is that
`lanebag` allocates lanes dynamically and tracks them through a `CowVec`, while
`qb`/`qb-rs` allocates all lanes at construction time as a contiguous array
indexed by `producer_id`.

---

## 2. Fairness rules

Every bench in this crate must obey all of the following.

### 2.1 Identical black_box

The consumer applies the same work per item on all sides:

```cpp
// C++
__asm__ volatile("" :: "r"(v) : "memory");
```

```rust
// Rust
unsafe { core::arch::asm!("/* {0} */", in(reg) v,
                           options(nostack, preserves_flags)); }
```

This is a **register barrier** — forces the value into a register and emits a
compiler fence.  It has no memory store cost, does not vectorise, and cannot be
sunk or hoisted.

**Why not `volatile uint64_t sink = v`?**  
Block-scope `volatile` locals in C++ are vectorisable by clang -O3: the
compiler may reuse the same stack slot across iterations and merge stores into a
single VMOVDQU, inflating throughput 8× or more.  The `"r"` asm constraint
prevents this without introducing a spurious stack store.

**Why not Rust's `std::hint::black_box`?**  
`std::hint::black_box` in the Rust standard library is implemented as a
volatile memory read of a stack dummy.  It forces a stack round-trip per item
(~3-5 cycles) making the consumer heavier than the `"r"` asm variant.  Using
`std::hint::black_box` in lanebag while qb-rs uses `"r"` asm gives lanebag an
unfair penalty.

### 2.2 Timing scope

The clock measures exactly: **producer thread spawn → consumer fully drained**.

```
clock_start
  ↓ spawn producer threads
  ↓ consumer spin-drains all items
clock_stop
  ↓ join producer threads  (after stop — join latency excluded)
```

Producer joins are performed *after* the clock stop.  Joining producers adds
thread teardown latency that is unrelated to queue throughput.

### 2.3 Statistics

- **Total samples**: `SAMPLES = 20`
- **Warm-up discarded**: `WARM_UP = 1` (first sample always dropped)
- **Reported statistic**: **median** of the remaining 19 samples

The median is robust to OS scheduler jitter and CPU frequency transients.

### 2.4 Benchmark constants

All benches use these constants (defined in `src/lib.rs`):

| Constant | Value | Purpose |
|----------|-------|---------|
| `LANE_CAP` | 4 096 | Ring-buffer slots per SPSC lane |
| `ITEMS_PER_PROD` | 200 000 | Items enqueued by each producer per sample |
| `PROD_COUNTS` | {1, 4, 16} | Producer counts swept (standalone bench) |
| `BATCH_SIZES` | {1, 8, 32} | Payload sizes swept |

### 2.5 Batch payload encoding

Batch benchmarks use `[u64; BATCH]` as the queue element type.  Throughput is
always reported in total **scalar u64 items**, not in batch-array count.  This
makes all batch columns directly comparable despite different element types.

---

## 3. Build modes

### 3.1 Rust thin-LTO (default)

```bash
cargo build --profile bench -p mpsc-benchmark --bin three_way
# or
cargo bench -p mpsc-benchmark
```

Profile `bench` inherits from `release` and adds `lto = "thin"`,
`codegen-units = 1`.  Cross-crate Rust inlining works; the `qb-rs → C++` FFI
boundary does **not** inline (requires plugin-LTO).

### 3.2 Linker-plugin-LTO (qb-rs only)

```bash
CXX=clang++ RUSTFLAGS="-Clinker-plugin-lto -Clink-arg=-fuse-ld=lld" \
  cargo build --profile bench-lto -p mpsc-benchmark --bin three_way
```

Profile `bench-lto` inherits from `bench` and sets `lto = "fat"`.  Combined
with the `RUSTFLAGS` above, LLVM can inline C++ functions directly into Rust
call sites via bitcode.  At 1p scalar this gives qb-rs ~47% improvement over
thin-LTO.

Plugin-LTO requires:
- `clang++` (same LLVM version as rustc, or compatible)
- `ld.lld` as the linker (`-fuse-ld=lld`)
- `rustup component add llvm-tools-preview`

### 3.3 lanebag feature variants

```bash
# Default (live-ptr): always loads fresh pointer from source on Deref
cargo bench -p mpsc-benchmark

# thin-arc: 8-byte ThinLane<T> pointer instead of fat 16-byte Arc<Lane<T>>
cargo bench -p mpsc-benchmark --features thin-arc

# thin-arc + live-ptr combined
cargo bench -p mpsc-benchmark --features thin-arc,live-ptr
```

---

## 4. Benchmark inventory

### 4.1 `src/bin/three_way.rs` — standalone non-Criterion

**Run**: `cargo run --profile bench -p mpsc-benchmark --bin three_way`

Runs qb C++ (via subprocess), qb-rs, and lanebag back-to-back with identical
methodology.  Prints three aligned tables, one per implementation.

No Criterion overhead; raw median-of-19 timing, same as BENCH_STRATEGY.md.

### 4.2 `benches/throughput.rs` — Criterion full sweep

**Run**: `cargo bench -p mpsc-benchmark --bench throughput`

Groups: `scalar`, `batch8`, `batch32`  
Producer counts: `{1, 4, 16}`  
Implementations: `lanebag`, `qb_rs`  
Samples: 20, warm-up 500ms, measurement 3s per group

Produces HTML reports in `target/criterion/`.

### 4.3 `benches/quick.rs` — Criterion quick check

**Run**: `cargo bench -p mpsc-benchmark --bench quick`

Groups: `quick/scalar`, `quick/batch8`  
Producer counts: `{1, 4}`  
~2 minutes total.  Used for fast feedback during development.

---

## 5. Interpreting results

### 5.1 Why lanebag matches qb-rs at 4p+

Both use per-producer SPSC lanes with zero enqueue contention.  At ≥4 producers
the ring-buffer bandwidth is the bottleneck and both implementations saturate it
similarly.

### 5.2 Plugin-LTO effect on qb-rs

Plugin-LTO eliminates the Rust→C++ FFI call overhead for `enqueue` and
`consume_all_slices`.  The improvement is most visible at 1p where the
single-threaded latency is dominated by per-call overhead rather than
ring-buffer bandwidth:

| producers | thin-LTO | plugin-LTO | delta |
|-----------|----------|------------|-------|
| 1p scalar | ~73 M/s  | ~80 M/s    | +~10% |
| 4p scalar | ~1050 M/s| ~900 M/s   | −15%  |

At 4p+ plugin-LTO can be slightly slower because fat-LTO changes register
allocation across the whole call graph.

### 5.3 lanebag `thin-arc` benefit

`thin-arc` reduces the lane handle size from 16 bytes (fat `Arc<Lane<T>>` DST
pointer) to 8 bytes (custom `ThinLane<T>` with inline ref-count).  This
benefits the consumer's `EpochSlice` scan: the lane-handle `Vec` fits in fewer
cache lines.

Measured improvement (median of 7 runs, 1M items/run, scalar):

| producers | live-ptr (16B) | thin-arc (8B) | delta |
|-----------|--------------|--------------|-------|
| 1p        | 12 M/s       | 21 M/s       | +75%  |
| 4p        | 55 M/s       | 97 M/s       | +76%  |
| 8p        | 119 M/s      | 207 M/s      | +74%  |

Note: these were measured with `consume_all(|_| {})` (closure, no black_box),
which is heavier than `consume_all_slices` + asm black_box.  The absolute
numbers are lower than the fair-bench numbers but the *relative* benefit of
`thin-arc` is representative.

---

## 6. Common pitfalls

| Pitfall | Consequence | Fix |
|---------|-------------|-----|
| `consume_all(\|_\| {})` | Closure dispatch overhead, consumer slower than black_box | Use `consume_all_slices` + `black_box_reg` |
| `volatile uint64_t sink` in C++ | Vectorised by clang, inflates C++ throughput 8× | Use `asm volatile("" :: "r"(v) : "memory")` |
| Joining producers inside timing scope | ~10–100 µs thread teardown included in measurement | Join after clock stop |
| Using `std::hint::black_box` on Rust side | Stack store per item, heavier than `"r"` asm | Use `black_box_reg` from `src/lib.rs` |
| Comparing thin-LTO lanebag vs plugin-LTO qb-rs | qb-rs gets extra inlining lanebag doesn't | Always compare same LTO tier |
