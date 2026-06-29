# NEXT_STEPS — Revision Strategy for paper2.tex

Reviewer estimated score: **~4.5/10 — weak reject**.  
The primary data-integrity issues are now resolved.  Remaining blockers and future work below.

## Status as of 2026-06-23

### DONE
- ✅ Controlled registry ablation: lanebag-static shares same ring as lanebag
- ✅ Related Work is a proper `\section{}` (was missing the command)
- ✅ All four tables consistent with all four figures (same dataset)
- ✅ All figure titles say "55 samples" (not stale "37")
- ✅ PROD_COUNTS = {1,4,8,10}; P=11 removed; cpu11 left as housekeeping
- ✅ Thread pinning: consumer→cpu0, producer i→cpu i+1 (core_affinity crate)
- ✅ Revision-based guard refresh (XCHG only on lane-table change)
- ✅ Timing section: all three implementations, startup costs not isolated
- ✅ qb-rs causal language: "specific to combined implementation, not reproducible by registry swap alone"
- ✅ Unused bibitems removed; Vyukov URL uses `\url{}`
- ✅ lb-static allocation explicitly stated as same as lanebag (only registry differs)

### IMMEDIATE (needed before workshop submission)

#### 1. Multiple independent executions
**Problem**: one process run, no cross-run confidence intervals, no error bars.
Differences of 3–10% are not interpretable under these conditions.

**Action**: run `three_way` 5 times; report median-of-medians and IQR per cell.
Script:
```bash
for i in $(seq 5); do
    taskset -c 0-10 ./target/bench-lto/three_way >> /tmp/runs.txt
done
# aggregate with scripts/aggregate_runs.py
```

#### 2. Consumer-only prefilled benchmark
**Problem**: title says "consumer-side cost" but metric is end-to-end throughput
(includes thread creation, producer spinning, initial registration).

**Action**: run `./target/bench/consumer_cost` which prefills lanes and measures drain-only.
Report alongside the main tables as a supplementary column.

#### 3. Reproducibility metadata
Add to paper: exact CPU model (AMD Ryzen AI 9 HX 370), L1d=48KB/core,
L2=1MB/core, L3=24MB, kernel version, Rust/clang versions, `bench-lto` profile flags.

### MEDIUM TERM

#### 4. Fixed-byte-capacity grain experiment
Run `./target/bench/grain_fixed_capacity` to vary B while holding total
ring payload constant.  Separates publication frequency from cache footprint.

#### 5. Churn experiment
Run `./target/bench/producer_churn` to exercise the dynamic registry under
the ownership-transfer workload that motivates the design.

#### 6. Hardware counters
`perf stat -e L1-dcache-load-misses,LLC-load-misses,stalled-cycles-backend`
on the qb-rs P=4 scalar vs batch/8 to test the cache-capacity hypothesis.

---

## Priority ordering (updated)

| # | Effort | Blocker? | Action |
|---|---|---|---|
| 1 | Low | YES | 5 independent runs + IQR |
| 2 | Low | YES | Add CPU/kernel metadata to paper |
| 3 | Medium | Recommended | Consumer-only prefilled bench |
| 4 | Medium | No | Fixed-byte-capacity grain |
| 5 | Low | No | Churn experiment |
| 6 | Medium | No | Hardware counters for qb-rs hypothesis |
   - `DynRegistry<T>`: CowVec + epoch reclamation, exactly as lanebag does today.
   - `StatRegistry<T, const PMAX: usize>`: flat `[Option<Arc<Ring<T>>>; PMAX]`, consumer
     scans all PMAX slots.  Evaluate at `PMAX = P` (tight) and `PMAX = 256` (as qb-rs)
     as separate sub-configurations.

3. **Keep everything else identical**: same `black_box_reg`, same timing scope, same
   `mpsc-benchmark` harness, same `taskset -c 0-11` invocation.

4. **Run the existing benchmark grid** `{P=1,4,8,11} × {batch=1,8,16,32}` with all
   three configurations.  The tight static and the dynamic registry now differ only
   in the registry implementation; any remaining difference is causal.

5. **Update the paper**: retitle the registry section as a controlled comparison; replace
   the "we cannot attribute this to registry strategy" caveats with actual conclusions.

---

## 2. Investigate the qb-rs batch/8 collapse at P=4 (Concern 6 — Critical)

**Problem**: qb-rs at P=4 goes scalar 1045 → batch/8 595 → batch/16 875 → batch/32 1347.
Batch/8 is 43% slower than scalar — this is the dominant driver of the 2.06× headline for
lanebag. Without an explanation, the result looks like a benchmark artifact.

### Steps

1. **Inspect generated assembly** for the qb-rs batch/8 consumer drain path at P=4.
   ```bash
   cargo asm --profile bench-lto -p mpsc-benchmark --bin three_way \
     -- "qb_rs::consume_batch8" 2>&1 | head -80
   ```
   Look for: loop unrolling, vectorization, branch structure, slot-load patterns.

2. **Compare with batch/1 and batch/32 assembly** to find what changes at batch/8.
   Specifically check whether the 64-byte payload (exactly one cache line) triggers any
   loop structure or alignment issue absent in other sizes.

3. **Run `perf stat`** on the qb-rs P=4 scalar vs. batch/8 case:
   ```bash
   perf stat -e cycles,instructions,cache-misses,L1-dcache-load-misses,\
   LLC-load-misses,branch-misses,stalled-cycles-frontend,stalled-cycles-backend \
     taskset -c 0-11 ./target/bench-lto/three_way 2>&1 | grep qb_rs
   ```
   Compare IPC, L1/LLC miss rates, and stall breakdown between the two modes.

4. **Hypothesis to test**: 64-byte slots at batch/8 may cause producer–consumer
   false sharing on the ring data array if slots are not individually aligned to 64 bytes.
   Add a padding-only experiment: `[u64; 8]` with `repr(align(64))` vs. without.

5. **Document finding in the paper** as the concrete explanation of the crossover.
   If it is a benchmark artifact (e.g. misalignment), fix the benchmark.
   If it is a genuine structural difference, it becomes a key result.

---

## 3. Fix timing scope — persistent threads + barrier synchronization (Concern 4)

**Problem**: timing begins at thread spawn; lazy lane allocation and registration (for
lanebag) occur inside the timed window while static preallocation occurs before it.
Thread-creation cost is also included.

**Goal**: measure only the steady-state message-passing episode.

### Steps

1. **Pre-warm inside `run_case`**:
   - Spawn threads once; keep them alive across samples using a barrier.
   - Before the first timed sample, perform one un-timed pass so lanes are allocated,
     registered, and thread-local caches are populated.
   - For each sample: barrier-start → producers enqueue → consumer drains → barrier-stop.

2. **Concrete harness change** in `mpsc-benchmark/src/lib.rs`:
   ```
   // Instead of:
   let start = Instant::now();
   let handles = spawn_producers(...);
   drain_consumer(...);
   let elapsed = start.elapsed();
   join(handles);

   // Use:
   let (ready_tx, ready_rx) = channel();   // or a spinbarrier
   let handles = spawn_producers_parked(...);
   // warm-up: signal start, drain, reset
   for _ in 0..WARM_UP { fire_barrier(); drain_consumer(); reset_queues(); }
   // timed samples
   for s in 0..SAMPLES {
       fire_barrier();
       let t0 = Instant::now();
       drain_consumer();
       samples[s] = t0.elapsed();
       reset_queues();
   }
   stop_threads();
   ```

3. **Add a "registration latency" micro-bench** (separate binary) that times only the
   first-enqueue path so it can be reported and excluded from throughput claims.

4. **Update the paper** methodology section: document the barrier protocol,
   replace "timing begins when threads are spawned" with the new exact scope.

---

## 4. Communication-grain confound — three complementary experiments (Concern 2)

**Problem**: changing batch size simultaneously changes publication frequency, total
buffering capacity (×32 for batch/32 vs. scalar), payload bytes per slot, and
cache-line geometry.  The paper cannot attribute gains to fewer Release stores alone.

### Experiments to add

#### 4a. Fixed slot count (current — already implemented; label it explicitly)
Current setup: 4096 slots × BATCH bytes.  Label this "fixed slot count" in the paper.

#### 4b. Fixed scalar capacity
Keep total scalars buffered constant: `LANE_CAP(B) = 4096 / B` slots.
- batch/8:  512 slots × 64 B = 32 KiB  (same as current scalar ring footprint)
- batch/32: 128 slots × 256 B = 32 KiB
This isolates publication frequency from buffering capacity.

#### 4c. Padded scalar (no batching, varying element size)
Element type `struct Padded { val: u64, _pad: [u8; PAD] }` with PAD ∈ {0,56,120,248}.
This keeps enqueue count equal to scalar mode but changes slot size to 8, 64, 128, 256 bytes.
Separates cache-line geometry from synchronisation count.

Run all three variants across P={1,4,8,11} and report in a new subsection.
The three variants together bound what fraction of the batch gain is attributable to
(a) fewer Release stores, (b) larger buffering, and (c) larger payload footprint.

---

## 5. Per-thread affinity + multi-run statistical treatment (Concern 5)

**Problem**: `taskset -c 0-11` restricts the CPU set but does not pin individual threads.
One execution with 37 samples is not statistically sufficient.

### Steps

1. **Explicit per-thread pinning** in the harness:
   ```rust
   // After spawning thread i:
   let cpu = i % 12;  // consumer on cpu 0, producer i on cpu i+1
   nix::sched::sched_setaffinity(pid, &CpuSet::from([cpu]))?;
   ```
   Document the mapping (consumer → cpu0, producer k → cpu k+1) in the paper.

2. **Multiple independent runs**: run the binary 10 times from a shell script,
   collect per-run medians, report mean ± standard deviation across runs.
   ```bash
   for i in $(seq 10); do
       taskset -c 0-11 ./target/bench-lto/three_way >> /tmp/runs.txt
   done
   python3 scripts/aggregate_runs.py /tmp/runs.txt
   ```

3. **Add error bars** to all four throughput figures (±1 std dev across runs).

4. **Report benchmark-order randomization**: either shuffle configuration order or
   explicitly state it is not randomized and discuss the implication.

5. **Report OS-level validation** during the run:
   ```bash
   # Before and after each run:
   cat /proc/interrupts | grep -v "^CPU"    # interrupt delta
   perf stat -e context-switches,migrations ./three_way
   ```
   Include the context-switch and migration counts in the paper.

---

## 6. Consumer microbenchmarks (Concern 3)

**Problem**: end-to-end timing mixes producer work, consumer scan, spinning, and OS effects.
The paper's title refers to consumer-side cost but never measures it in isolation.

### Experiments to add

1. **Empty-scan cost**: pre-fill no items; measure time per drain call as a function of
   active lane count P ∈ {1,4,8,11,32,64,128,256} and PMAX for static registry.
   Reports: cycles/scan, cache misses/scan.

2. **Prefilled drain**: stop producers after filling lanes to 50% capacity; measure
   consumer drain time for exactly N items already in the ring.
   Reports: cycles/item, LLC misses/item.

3. **Mixed scan**: P active lanes + K empty lanes (varies K with P fixed).
   Isolates empty-entry iteration cost in the static registry.

These are standalone binaries in `mpsc-benchmark/src/bin/`, using `perf_event_open`
or `std::arch::x86_64` TSC for cycle-accurate timing.

---

## 7. Dynamic registry churn experiment (Concern 7)

**Problem**: the dynamic registry's key differentiators (lazy allocation, retirement,
epoch reclamation, O(P) snapshot copying) are never exercised.  The paper motivates
ownership transfer and changing producer populations but never tests them.

### Experiment

Design a "churn" benchmark:
- N total logical producers, C active concurrently.
- Each producer enqueues K items, retires, and a new one starts.
- Vary: N, C, K, item type (scalar, batch/8).
- Metrics: throughput, registration latency (CDF), peak memory, epoch-lag.

Compare DynRegistry vs. StatRegistry (PMAX = N, PMAX = 256).

This experiment directly tests the use case described in the introduction and
gives the dynamic registry its chance to lead where it was designed to.

---

## 8. Correctness and progress section (Concern 8)

**Problem**: the lifecycle state machine (publish lane, retire lane, drain retired lane,
reclaim ring) is not described.  Progress claims conflate the try-operation with the
spinning wrapper.

### Steps

1. **Add a lifecycle pseudocode block** (10–15 lines) to Section 3 covering:
   - `register(lane)`: CAS loop on snapshot pointer, what happens on concurrent registration.
   - `retire(lane)`: marks slot empty; epoch-deferred ring drop.
   - `drain()`: snapshot load, iteration, what happens if a lane is retired mid-drain.

2. **Fix progress claims**:
   - "enqueue spins indefinitely if full" → the **wrapper** is blocking, not lock-free.
     The **try_enqueue** attempt is wait-free.  Distinguish them explicitly.
   - Consumer obstruction-freedom claim: clarify that "at most one re-read" is a
     best-case bound under a specific scheduling assumption, not a general wait-freedom proof.

3. **Add ABA/stale-handle note** for the static registry: when a static slot is reused,
   what prevents the consumer from using a stale pointer from a previous producer?

---

## 9. Lane-entry-size experiment cleanup (Concern 9)

**Problem**: 16-byte and 8-byte configurations differ in ring layout and allocation;
the 36–127% gains cannot be attributed to table density.  Absolute values are also
incomparable to the main tables.

### Options (choose one):

**Option A — Remove from main paper, move to appendix or future-work paragraph.**
Keep one sentence: "a preliminary experiment suggests entry-size reduction may improve
throughput; a controlled replication is left for future work."

**Option B — Redo with padding only.**
Keep the 16-byte entry type; add a `repr(align(8))` variant where the second 8 bytes
are inert padding.  Verify identical generated code for the drain loop via `cargo-asm`.
Only then is the size comparison valid.

**Recommended**: Option A for the revision (fastest to fix), Option B for the final version.

---

## Paper restructuring that follows from the above

Once experiments 1–5 are complete, the paper structure should shift:

| Current section | Revised section |
|---|---|
| "Dynamic Versus Static Registry" — concedes it cannot attribute differences | "Controlled Registry Ablation" — reports ablation results causally |
| "Effect of Communication Grain" — conflates capacity, payload, sync | "Communication Grain: Isolating Publication Frequency, Capacity, and Cache Geometry" |
| "Measurement Variability" — single run, no stats | Delete; replace with error bars and multi-run table |
| Abstract: "the relationship reverses with batch size" | Retain as headline, now with an explanation |
| Conclusions: "no causal claim" | Retract; replace with controlled findings |

The headline result — **lanebag leads at batch/8–16 for P≤8, reversal at batch/32** —
is worth publishing once it has a mechanistic explanation.
The qb-rs batch/8 collapse investigation (Step 2) is the single highest-leverage task:
if it reveals a structural difference (e.g. slot alignment), the paper becomes a
concrete architectural result rather than an unexplained observation.

---

## Estimated revision timeline

| Step | Estimated work |
|---|---|
| 1 — Controlled ablation crate | 3–5 days |
| 2 — Assembly + perf inspection | 1–2 days |
| 3 — Persistent-thread harness | 1–2 days |
| 4 — Three grain experiments | 2–3 days |
| 5 — Per-thread affinity + 10 runs | 1 day |
| 6 — Consumer microbenchmarks | 2–3 days |
| 7 — Churn experiment | 2–3 days |
| 8 — Correctness section | 1 day |
| 9 — Entry-size cleanup | 0.5 day |
| Paper rewrite | 2–3 days |
| **Total** | **~16–22 days** |

Steps 1, 2, 3, 5 are the minimum viable revision for resubmission.
Steps 4, 6, 7 elevate the paper from a benchmark report to a systems contribution.
