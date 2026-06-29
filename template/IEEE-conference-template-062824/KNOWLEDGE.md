# KNOWLEDGE — Paper Writing Reference

This file records everything that must be kept in mind while writing and
editing `paper2.tex`. It covers technical facts about the codebase, scope
constraints, architectural considerations, and the writing-style guidelines
agreed upon for this paper.

---

## 1. Scope, Design Rationale, and Role of Each Implementation

### 1.1 lanebag — the production-grade implementation

`lanebag` is the primary subject of the paper.  It is designed to be **safe,
ergonomic, and dynamic**:

- **Dynamic registry**: producers join and leave at any time; the lane table
  grows and shrinks without any preallocated maximum.
- **Safe API**: the `Producer<T>` and `Consumer<T>` handles enforce correct
  thread ownership and prevent data races at the type level.
- **Epoch-based memory safety**: old lane-table snapshots are reclaimed via
  the `seize` epoch reclaimer, ensuring the consumer never reads freed memory
  even when the registry evolves concurrently.
- **Ergonomic**: producers are obtained by cloning a single handle; lane
  assignment is automatic via thread-local state; no explicit producer IDs.

The safety and ergonomics come at a measurable cost: every drain call enters
and exits the epoch guard (see §2.6).  This cost is the main subject of the
controlled ablation against lanebag-static.

### 1.2 lanebag-static — raw-performance reference only

`lanebag-static` was created **solely as a controlled performance reference**.
It shares the same SPSC ring implementation, element layout, drain callback,
and compiler as lanebag, but replaces the dynamic clone-on-write registry with a
static flat slot array (dense-prefix, `MAX_LANES = 1024`).

**It is not intended as a general-purpose implementation.**  It makes no
attempt at a safe or ergonomic API — there is no protection against misuse
(e.g. using a producer handle after the channel is dropped, or accessing a
lane from the wrong thread).  It exposes none of the ownership-transfer
semantics that motivate the paper.  A user would need to understand its
internal layout to use it safely, which is an unreasonable burden for
application code.

Its sole purpose in this study is as an **ablation instrument**: by
eliminating the reclamation guard and clone-on-write vector snapshot from
the consumer path, it isolates the overhead attributable to the registry
mechanism.  Any
throughput difference between lanebag and lanebag-static, measured with
the same ring and same harness, is attributable to the registry alone.

**Do not present lanebag-static as an alternative implementation or as an
option a user would choose.**  It is a measurement tool.

### 1.3 qb-rs — independent static-registry data point

`qb-rs` is a Rust binding to the C++ `qb::lockfree::mpsc` ring.  It also uses
a static registry (`Pmax = 256`), but its ring is fundamentally different
(flat contiguous `std::array<Producer, P>` with inline data arrays, compiled
by clang++ and linked via plugin-LTO).  It is used as an **independent
comparison point** — not as part of the controlled ablation — to show that
the batch/8 anomaly is localised to the qb-rs ring layout, not to the static
registry strategy in general.

### 1.4 rtrb — SPSC ceiling reference

`rtrb` is a state-of-the-art SPSC ring buffer crate (v0.3.4), widely used in
the Rust ecosystem as a high-performance baseline.  It has no MPSC machinery.
Its throughput ceiling is used to:

1. Establish the **hardware SPSC limit** for this ring size and core pair.
2. Quantify the overhead added by the MPSC control path (reclamation guard,
   snapshot traversal) relative to a minimal SPSC implementation.
3. Provide a consumer-saturation test: when MPSC throughput at P producers
   approaches or exceeds P × (rtrb ceiling), the consumer is definitively
   **not** the bottleneck; the ring is producer-saturated.

rtrb is **not** compared directly in paper2.tex tables.  It appears only in
the SPSC_REPORT.md analysis and in Discussion or Methodology paragraphs that
reason about consumer saturation.

---

## 2. Architectural Facts

### 2.1 Lane alignment and cache isolation

Each `Lane<T>` struct is `#[repr(C, align(64))]`.
This means each lane header is aligned to a 64-byte cache-line boundary.
The write and read sequence counters (`Padded64`) are each padded to their
own 64-byte cache line, so producer writes do not invalidate the consumer's
cache line and vice versa.

### 2.2 Clone-on-write vector stores references, not inline values

The dynamic registry uses a clone-on-write vector of
**reference-counted pointers** to lanes (`LaneArc<T>` = `ThinLane<T>`).

In concrete terms, the snapshot that the consumer scans looks like:

```
[ThinLane<T>, ThinLane<T>, ThinLane<T>, ...]
   (8 bytes each, thin one-word pointer to the actual lane allocation)
```

This is different from what lanebag-static uses: a flat pre-allocated array
of lane pointers indexed by a sequential counter.

### 2.3 Does the pointer-vs-inline distinction matter for cache behaviour?

This is an important consideration that should be understood precisely before
being stated in the paper.

**The short answer: it is less of a concern than it first appears, because
of the 64-byte alignment of Lane<T>.**

Here is the full reasoning:

If we had `[Lane<T>; N]` inline, and each `Lane<T>` is at least 192 bytes
(3 cache lines: id/storage_size, write_index, read_index), then adjacent
lanes in the inline array already sit on different cache lines. Scanning
`[Lane<T>; N]` with N = 4 would touch at least 12 cache lines
(4 lanes × 3 lines each) for the lane header alone, regardless of the data.

If we have `[Arc<Lane<T>>; N]` (the CowVec snapshot), scanning the snapshot
array reads N pointer-sized entries (8 or 16 bytes each, depending on whether
`ThinLane` is used). For N = 4:
- With 16-byte fat pointers: 64 bytes = 1 cache line for the pointer array.
- With 8-byte thin pointers: 32 bytes = half a cache line.

Then, accessing each lane via its pointer requires one pointer chase per
lane, which loads the lane's first cache line (containing id and
write_index).

**Net result:** The pointer-based layout requires one extra pointer chase
per lane compared to inline, but this is mitigated by two factors:
1. Each lane is already a separate allocation due to alignment, so "inline"
   would not save cache lines on the lane headers themselves.
2. The pointer array fits in one or half a cache line for small P, so the
   traversal overhead of the pointer array itself is minimal.

**The practical difference** between `[Arc<Lane>; N]` and `[Lane; N]` is
primarily in the pointer-chase cost (one extra load per lane in the
pointer-based version), not in the number of cache lines touched for the
lane data itself.

**When writing the paper**, this should be stated as: the clone-on-write
vector snapshot holds one reference-counted pointer per active lane; because
each lane is cache-line aligned, the pointer chase adds at most one additional
cache-miss per lane visit.

### 2.4 ThinLane vs Arc<Lane<T>>

Two lane-handle representations exist:

- **Fat pointer (16 bytes)**: standard `Arc<Lane<T>>` — a fat two-word
  pointer (address + DST length metadata).
- **Thin pointer (8 bytes)**: `ThinLane<T>` — a custom single-word pointer
  backed by an inline reference count and a `storage_size` field in the
  header, removing the DST metadata from the pointer.

The footprint experiment in the paper measures this difference. The
reduction matters most when the snapshot array crosses a cache-line
boundary: a 4-entry × 16-byte table spans one full cache line; a 4-entry ×
8-byte table spans half. At 8 producers (8 × 16 = 128 bytes = 2 cache
lines vs 8 × 8 = 64 bytes = 1 cache line) the savings are even more
significant.

The footprint experiment used a **different build configuration** from the
main benchmark (lower absolute throughput numbers). Numbers in that table
are **not directly comparable** to the main throughput tables. Only the
ratio between the two entry sizes at a given producer count is meaningful.

### 2.5 Static registry scan length (qb-rs)

`qb-rs` uses `Pmax = 256` pre-allocated slots. At P active producers:
- The consumer scans all 256 entries every drain.
- Empty entries are skipped with a single comparison, but they are still
  visited.
- At P = 4: 252 empty entries are touched per drain.
- At P = 16: 240 empty entries are touched per drain.

**The claim "all slots are active at 16 producers" is wrong.** At 16
producers with Pmax = 256, only 6.25% of slots are active. This must never
appear in the paper.

### 2.6 The reclamation guard: atomic operations and cost model

Every drain call **may** execute the XCHG if the lane-table revision has
changed since the previous drain call (revision-based approach).
In steady state (no producer registrations or exits), the revision does not
change and the XCHG is never issued.  The per-drain overhead reduces to a
single Acquire load of the revision counter.

**On a lane-table change** (new producer or producer exit):
1. The registry increments its `revision` counter (Release store) after
   every structural CowVec mutation (lane added or removed).
2. On the next drain call the consumer reads the revision (Acquire load).
3. If it differs from the locally cached revision:
   - `reservation.head.swap(null_ptr, SeqCst)` — the **XCHG** on x86
     (implicit LOCK prefix, full barrier).
   - If the reservation list is non-empty: traverse it, decrement ref
     counts, free if last reference (amortised reclamation cost).
   - Update locally cached revision to the observed value.

**Fast path (steady state, no change)**:
- 1 Acquire load of `revision` counter
- 1 Acquire load of the lane-table snapshot pointer (via live-ptr Deref)
- Ring Acquire + Release per lane visited

**Slow path (lane-table changed)**:
- Above + 1 XCHG (full memory barrier) + optional reservation list traversal

This is the dominant per-drain atomic cost on the slow path.  The 3.3×
SPSC gap vs rtrb at scalar grain was measured with the XCHG firing
**unconditionally** on every call (old code).  After switching to
revision-based refresh, the scalar P=4 throughput improved from ~526 to
~1201 Melem/s — the XCHG is now rare in steady-state operation.

### 2.7 Memory usage: reclamation guard and lane allocations

**Per-channel memory**

The Hyaline reclamation infrastructure allocates two thread-local maps:
- `batches`: one lazy batch slot per thread (~256 bytes cache-line padded).
- `reservations`: one 64-byte `Reservation` per thread (holds the head
  pointer for the reservation list and the reentrancy counter).

**Per-lane memory (lanebag)**

Each `ThinLane<T>` allocation layout:
- 8 bytes: ref count (`AtomicUsize`)
- 8 bytes: id (`LaneId`)
- 8 bytes: storage_size (`usize`)
- 64 bytes: `write_index` padded to a full cache line
- 64 bytes: `read_index` padded to a full cache line
- `storage_size × sizeof(T)` bytes: ring data (contiguous, inline)

Total per lane with LANE_CAP=4096 and T=u64: 3×64 + 4096×8 = **~32 KiB**.
At T=[u64;8]: 192 + 4096×64 = **~256 KiB**.

**Per-snapshot (clone-on-write vector) memory**

The snapshot header contains: ref count (8 B) + capacity (8 B) + P × 8 B
(one thin pointer per active lane).  For P=4: 48 bytes — one cache line.
At most one retired snapshot is in flight at any time during steady state.

**Memory acceptability**: all memory is preallocated at lane registration
time.  No per-item allocation.  Reclamation infrastructure overhead is
O(threads × 64) bytes — negligible relative to ring data.

---

## 3. Benchmark Facts

### 3.1 What the data actually shows about batching

Batching effect at P=1 (scalar → batch/32, current run, median of 37 samples):

| Impl    | scalar | batch/8 | batch/16 | batch/32 | best batch | gain (scalar→best) |
|---------|--------|---------|----------|----------|------------|--------------------|
| lanebag | 81     | 181     | 317      | 278      | batch/16   | 3.9×               |
| qb-rs   | 94     | 123     | 176      | 321      | batch/32   | 3.4×               |

The peak batch for lanebag at P=1 is **batch/16**, not batch/32.

At P=4 (current run):

| Impl    | scalar | batch/8 | batch/16 | batch/32 |
|---------|--------|---------|----------|----------|
| lanebag | 887    | 1228    | 1300     | 1040     |
| qb-rs   | 1045   | 595     | 875      | 1347     |

Note the **qb-rs batch/8 at P=4 is 584 Melem/s — 17% below its scalar (702)**.
This is a structural effect, not noise.  lb-static at P=4 batch/8 = 924 vs 968 scalar = 4.5% reduction.
Since both use static registry, the difference is in the ring layout.

**The following claims from previous runs are WRONG and must NOT appear:**
- "static leads by 44% at P=4 scalar" — now 30%
- "static leads by 2.5× at P=1 batch/32" — now lanebag leads (391 vs 361, +8%)
- "within 10% at P≥8 scalar" — at P=8 it's 8%, roughly ok
- "qb-rs batch/8 dip is 54% below scalar" — now 17% (584 vs 702)
- "lb-static batching gain is 5.2×" — now 3.6× (101→361)
- "lanebag leads batch/16 across most producers" — FALSE: lb-static leads at P=1 and P=4
- "P=11" anywhere in the paper — max producers is now P=10
- "XCHG fires on every drain call" — NOT TRUE in current code (revision-based)
- Any mention of the old 2356 Melem/s qb-rs anomaly — not present in current data
- SPSC ceiling table (99/270/471/485 Melem/s) — measured with old unconditional-XCHG code
- "P×SPSC ceiling" consumer saturation argument — SPSC baseline is invalid for current code
- "lb-static's scalar result (968) is its highest at P=4" — lb-static peaks at batch/16 (1420)
- "lanebag's peak at P=4 is batch/8 (1389)" — batch/8=1389 and batch/16=1379 are essentially tied
- "all three within 9% at every producer" for batch/32 — at P=1, qb-rs=420 vs lb-static=361 = 16% spread

### 3.2 Batching at P=1: correct interpretation

At one producer, there is only one active lane, so the consumer scan visits
exactly one lane regardless of batch size. Batching still helps because it
reduces per-slot publication cost (fewer atomic stores per scalar) and
delivers larger slices to the callback. The improvement is real and material
(~4× for lanebag, ~3× for qb-rs at batch/32) but sublinear — other costs
(callback, memory bandwidth, ring transactions) prevent ideal B× scaling.
Do NOT say batching has "minimal effect" at P=1.

### 3.3 Measurement conditions (current)

- **PROD_COUNTS**: `{1, 4, 8, 10}` — max 10 producers + 1 consumer = 11 threads,
  leaving cpu11 free as a housekeeping core
- **Thread pinning**: consumer on cpu0; producer `i` on cpu `i+1` (cpu1–cpu10)
  via `core_affinity::set_for_current`
- **ITEMS_PER_PROD**: 10,000,000 scalar u64 per sample
- **SAMPLES / WARM_UP**: 60 / 5 = 55 measured samples, median reported
- **OS**: SMT off (cpu12–23 offline), performance governor, boost disabled, cpuidle suppressed

### 3.4 Data table reference (long run, 55 samples, 10M items, PROD_COUNTS={1,4,8,10})

All values Melem/s.  `lb` = lanebag, `lbs` = lanebag-static, `qb` = qb-rs.

| Mode     | P=1 (lb/lbs/qb) | P=4 (lb/lbs/qb)    | P=8 (lb/lbs/qb)    | P=10 (lb/lbs/qb) |
|----------|-----------------|--------------------|--------------------|-----------------|
| scalar   | 114/101/102     | 746/968/702        | 1222/1324/1231     | TBD (next run)  |
| batch/8  | 254/170/154     | 1389/924/584       | 1900/2073/1520     | TBD             |
| batch/16 | 384/324/244     | 1379/1420/1139     | 2198/1998/1736     | TBD             |
| batch/32 | 391/361/420     | 1185/1264/1245     | 2140/1970/2007     | TBD             |

**Note**: P=11 row replaced by P=10 in next bench run (pinned, housekeeping core freed).

### 3.5 The qb-rs batch/8 collapse at P=4 — cache-capacity explanation

qb-rs uses `std::array<Producer, nb_producer>` where each `Producer` contains an
inline `spsc::ringbuffer<T, 4096>` — that is, the ring data array is embedded
directly in the flat producer array, not heap-allocated separately.

With `T = u64` (scalar, 8 bytes), each ring is 4097 × 8 = **~32 KB** → fits in L1d (48 KB).
With `T = [u64; 8]` (batch/8, 64 bytes), each ring is 4097 × 64 = **~256 KB** → fills L2 (1 MB per core).
With `T = [u64; 32]` (batch/32, 256 bytes), each ring is 4097 × 256 = **~1 MB** → spills to LLC.

At P=4:
- Scalar: 4 rings × 32 KB = 128 KB → comfortably in L2, fast drain.
- Batch/8: 4 rings × 256 KB = 1 MB → exactly fills L2; each drain walk
  replaces L2 contents, causing severe L2 thrashing between producer writes
  and consumer reads. **This explains the 43% collapse from scalar to batch/8.**
- Batch/32: 4 rings × 1 MB = 4 MB → exceeds L2, but fits in L3 (24 MB);
  hardware prefetcher at LLC level is more effective for sequential 256-byte
  strides than 64-byte strides under L2 pressure.

lanebag allocates each `Lane<T>` as a **separate heap allocation** with
`#[repr(C, align(64))]`, so the ring data arrays are scattered in virtual
address space and never form a 1 MB contiguous block per producer.
The consumer accesses them through pointer chases (CowVec snapshot), which
also prevents false sharing between the P concurrent producer ring arrays.
This layout means lanebag does NOT suffer the batch/8 L2 collapse.

**Paper implication**: the 2.06× lanebag advantage at batch/8 P=4 is substantially
explained by qb-rs's flat inline array layout hitting an L2 capacity boundary at
the 64-byte-slot point.  This is a structural difference in ring allocation strategy,
not primarily a registry difference.  Must be stated carefully in the paper.

### 3.6 Reclamation guard cost in current code (revision-based)

The consumer does NOT enter/exit the guard on every drain call.
The guard is entered ONCE at construction and held for the Consumer lifetime.

**Steady-state per drain call (no lane-table changes):**
1. One Acquire load of `revision` counter
2. If equal to cached: return immediately. NO XCHG, NO guard entry.
3. One Acquire load of snapshot pointer (via live-ptr Deref) per lane visited
4. Normal ring Acquire/Release ops

**On lane-table change (producer registers or exits):**
1. One Acquire load of revision counter (different from cached)
2. `snap().refresh()` → `guard.refresh()` → XCHG on reservation slot
3. If reservation list non-empty: traverse + decrement ref counts
4. Update acknowledged_revision

The SPSC ceiling experiment was run with the OLD unconditional-XCHG code.
Do NOT use those numbers to reason about current consumer overhead.
Do NOT claim XCHG fires on every drain call.

**Motivation**: The paper's title refers to consumer-side cost.  To say
anything concrete about whether the consumer is the bottleneck, we need
a reference for what a single lane can sustain in isolation.

**Method**: We ran `mpsc-benchmark/benches/spsc_ceiling.rs` with two
implementations:
- `lanebag`: lanebag's own channel with one producer — structurally an SPSC
  (only one lane, steady-state path avoids all registry writes).
- `rtrb`: a widely-used, purpose-built SPSC ring chosen as a state-of-the-art
  hardware reference with no MPSC overhead.

rtrb was chosen because it is:
- Well-known and peer-reviewed in the Rust community.
- Cache-line padded on both counters (no false sharing).
- Non-blocking on the consumer side with a cached-tail optimisation (Acquire
  load only when the consumer's cache says the ring might be empty).
- Free of any epoch-guard or snapshot overhead.

The lanebag SPSC ceiling establishes the **per-lane throughput of the lanebag
ring plus its epoch guard**, which is the true single-lane ceiling for the
MPSC benchmarks.  The rtrb ceiling establishes the **hardware limit for this
ring capacity and slot size** without any MPSC overhead.

**Results (Run A, taskset -c 0-1, plugin-LTO, perf governor)**:

| Batch | lanebag SPSC | rtrb SPSC | ratio lb/rtrb |
|---|---:|---:|---:|
| scalar | 99 Melem/s | 324 Melem/s | 0.31 |
| batch/8 | 270 Melem/s | 241 Melem/s | 1.12 |
| batch/16 | 471 Melem/s | 453 Melem/s | 1.04 |
| batch/32 | 485 Melem/s | 436 Melem/s | 1.11 |

**Interpretation**:
- At scalar: rtrb 3.3× faster.  The gap is the epoch guard cost: one XCHG
  per drain call, including empty calls.  rtrb avoids all of this.
- At batch/8+: lanebag leads by ~4–12%.  The epoch guard cost is amortised
  over more items per call; lanebag issues fewer Release stores per scalar
  (batch drain vs. per-slot pop).

**Consumer saturation check** (using rtrb as the hardware ceiling):

| Config | P×rtrb | lanebag MPSC | lb-static MPSC | Bottleneck? |
|---|---:|---:|---:|---|
| scalar, P=1  | 324 | 76 | 82 | **Yes** — both ≈ lanebag SPSC (99) |
| scalar, P=4  | 1296 | 526 | 758 | No — both below 4× ceiling |
| scalar, P=8  | 2592 | 1252 | 1160 | No — both below |
| batch/8, P=1 | 241 | 109 | 191 | **Partial** — lb 45%; lb-static 79% |
| batch/8, P=4 | 964 | 1014 | 850 | No (lanebag exceeds 4× ceiling) |
| batch/32, P=1 | 436 | 172 | 425 | lb: **yes** (39%); lb-static: 97% |

At P=1: consumer is near-saturated.  At P≥4: consumer is not the bottleneck.

**Key paper claim enabled by this data**:
"At one producer the consumer approaches its single-lane throughput ceiling,
while at four or more producers the MPSC throughput exceeds or approaches the
simple per-lane ceiling times P, indicating that the consumer is not the
bottleneck at higher producer counts."

**Banned claim**: do NOT say rtrb is the SPSC baseline for the MPSC results.
rtrb has no MPSC machinery; it is a hardware reference only.  The lanebag
SPSC ceiling (which now reflects the revision-based overhead, not the old
unconditional XCHG) is the correct per-lane ceiling for the MPSC lanebag
results.  Note: the SPSC ceiling measurement was run with the old code
(unconditional XCHG per call); with revision-based refresh the steady-state
ceiling would be higher.

---

## 4. Writing Style Guidelines

### 4.1 Target style

The paper should read like a classic parallel-computing or systems technical
report, not a modern flashy systems paper. The key characteristics:

- **Explanatory, not compressed.** Introduce a mechanism, explain why it
  matters, then state what was measured.
- **Mechanism-oriented.** Discuss what the implementation does and why,
  before evaluating it.
- **Calm and precise.** Avoid aggressive claim-driven framing.
- **Connected paragraphs.** Avoid fragmented bullet-like claims in the main
  body.
- **Careful about causality.** Separate what was observed from what is
  inferred.
- **Define before using.** All terms (lane, registry, steady-state path,
  batch size, etc.) must be defined before reliance.

### 4.2 Terms to use consistently

| Preferred term       | Meaning |
|----------------------|---------|
| lane                 | one SPSC ring assigned to one producer |
| producer handle      | the application-visible object a producer uses to enqueue |
| consumer scan        | the per-drain traversal of all active lanes |
| dynamic registry     | copy-on-write snapshot-based lane table |
| static registry      | pre-allocated fixed-size slot array |
| steady-state path    | normal enqueue after lane is registered and cached |
| registration path    | first enqueue from a thread (allocates and registers the lane) |
| retirement path      | lane removal after producer exits |
| communication grain  | number of scalars per ring-buffer slot |
| batch size           | synonym for communication grain (N scalars per element) |

### 4.3 Banned phrases and claims

- "proves", "confirms", "demonstrates that X causes Y"
- "the primary throughput lever"
- "evidence-based explanation"
- "central findings"
- "controlled empirical evaluation"
- "H1", "H2", "H3" (hypothesis labels)
- "up to 20× improvement from batching"
- "all slots are active at 16 producers" (wrong — Pmax=256, P=16)
- "870 to 790 improvement at P=4" (it is a decrease)
- Any claim that the queue "protects concurrently referenced objects"
- "hot path" and "cold path" without prior definition
- "EBR" or "epoch-based reclamation" — the reclamation algorithm is Hyaline, not EBR
- "seize" crate name — do not mention the crate by name; say "Hyaline reclamation scheme" or "reclamation guard"
- "CowVec" — use "clone-on-write vector" in the paper
- `asm volatile("" :: "r"(v) : "memory")` as code — describe it as "a register-barrier black-box that forces the compiler to materialise the value in a register and prevents reordering or elimination"
- `std::vector` or any C++ standard-library type names — say "resizable array" instead
- `Ordering::SeqCst`, `Ordering::Acquire`, `Ordering::Release`, `Ordering::Relaxed` — these are Rust-centric names; use "sequentially consistent", "Acquire", "Release", "Relaxed" or "sequentially-consistent load" etc. without the Rust enum syntax
- Memory-ordering table in the paper — removed; ordering discussion belongs in the architecture section at a conceptual level only

### 4.4 Causal language

Use:
- "is consistent with"
- "may reflect"
- "suggests"
- "one possible explanation is"
- "cannot be isolated by this comparison"
- "further investigation is required"

Avoid:
- "proves", "confirms", "demonstrates that X causes Y"
- "the registry is responsible for…"
- "the cache-line hypothesis is confirmed"

### 4.5 British English

Use: behaviour, characterise, amortisation, synchronisation, optimisation,
parallelisation, vectorisation.

### 4.6 Causal confounders to mention when comparing lanebag vs qb-rs

The two implementations differ in:
- Registry strategy (dynamic vs static)
- Ring-buffer implementation details
- Memory layout
- Language (Rust vs Rust+C++)
- Presence or absence of FFI boundary
- Producer-identity mechanism (TLS vs explicit index)
- Memory reclamation mechanism
- Build toolchain

None of these is isolated in the main comparison. Attribute differences only
to "one possible explanation" level, never as proven cause.

### 4.7 Conclusion style

Written as connected prose, not a numbered bold list. Summarise what was
studied, the robust batching result (with correct numbers), the mixed
dynamic/static comparison (acknowledging confounders), the footprint result
(preliminary), limitations, and future work.

---

## 4.8 Writing constraints (from to_change.txt — authoritative list)

These rules apply to every edit of paper2.tex.  If a reviewer comment or
rewrite would violate them, do not do it.

1. **Reclamation algorithm**: it is **Hyaline**, not EBR / epoch-based
   reclamation.  Never write "epoch-based reclamation" in the paper.

2. **No memory-ordering discussion**: do not discuss memory ordering
   specifics (Acquire/Release semantics, store-load barriers, etc.) in the
   results or discussion sections.  The memory-ordering table has been
   removed.  Atomic ordering names in the design section must be
   language-agnostic (e.g. "sequentially-consistent" not `Ordering::SeqCst`).

3. **No crate names**: do not mention `seize` by name.  Use "Hyaline
   reclamation scheme" or "reclamation guard".

4. **No C++ standard-library type names**: replace `std::vector`,
   `std::array`, etc. with plain English ("resizable array", "fixed-size
   array").

5. **No inline assembly code**: the register-barrier black-box must be
   described in prose ("an inline assembly instruction that forces the
   compiler to materialise the value in a register and prevents reordering")
   rather than shown as code.

6. **CowVec → clone-on-write vector**: do not write "CowVec" in the paper.
   Use "clone-on-write vector" or "lane-table snapshot".

7. **Ordering names**: do not write Rust enum variants (`Ordering::SeqCst`,
   `Ordering::Acquire`, etc.) in the paper.  Use natural language:
   "sequentially-consistent load", "Acquire load", "Release store".

---

## 5. Motivation and API Design Justification

The introduction must frame the paper around two complementary design
requirements that arise from the **ownership-transfer use case**:

1. **Predictable steady-state data path**: each producer uses a bounded
   private ring whose layout and synchronisation behaviour do not change
   during normal operation.

2. **Flexible producer lifecycle**: the queue must permit producer handles
   to be created and retired dynamically without the application managing a
   fixed producer set.

The dynamic registry is the mechanism that reconciles these two requirements.
It separates the stable data path (individual SPSC rings) from the dynamic
control path (lane registration, discovery, and retirement). This gives the
channel "logical resizability": the number of active producers and aggregate
buffering capacity can grow or shrink without resizing any individual ring.

**Ownership-transfer examples to use (not exhaustive):**
- Packet-buffer handles submitted by network threads for recycling
- Descriptor indices returned to a pool
- Completion records from asynchronous I/O contexts
- Actor messages from dynamically created workers
- Log records from temporary threads
- Deferred destruction of thread-affine resources

**Do not claim** the queue protects objects that are still referenced
concurrently. The design applies only when producers fully relinquish access
after enqueue.

---

## 6. CowVec / Arc Design Note for Paper Framing

When discussing why the dynamic registry uses reference-counted pointers
rather than inline values, the paper should make the following argument:

The copy-on-write snapshot must hold references to lanes so that:
(a) Lanes remain alive while the consumer holds the snapshot (even if the
    producer has exited and the lane has been retired from the live table).
(b) The snapshot can be published atomically as a single pointer swap (the
    new snapshot is an immutable heap allocation; the old one is reclaimed
    when all guard references drop).

Storing lanes inline in the snapshot (`[Lane; N]`) would require copying
the entire ring-buffer allocation on every registration, which is
unacceptable.

The consequence is that the consumer scan traverses a sequence of pointers
rather than a sequence of inline structs. The concern that this introduces
an extra level of indirection per lane is real but mitigated: since `Lane<T>`
is `align(64)`, adjacent lanes in any layout occupy distinct cache lines
anyway. The pointer array (8–16 bytes per entry) fits in one or two cache
lines for small P, which is smaller than the lane data itself. The
`ThinLane` optimisation reduces the pointer size from 16 to 8 bytes, which
matters most when the snapshot array would otherwise cross a cache-line
boundary (e.g., at P = 4–8 with 16-byte entries).

This should be explained as a structural property of the dynamic design, not
as a deficiency — the pointer indirection enables the epoch-safe retirement
mechanism that makes lane lifecycle management safe without requiring
consumers to synchronise with producers on retirement.
