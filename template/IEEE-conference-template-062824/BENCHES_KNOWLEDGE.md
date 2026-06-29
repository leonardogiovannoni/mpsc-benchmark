# BENCHES_KNOWLEDGE — Three-Way Benchmark Record

This file is the single authoritative record of benchmark methodology and raw results
for `paper2.tex`.  All numbers in the paper's tables must be traceable here.

---

## 1. Machine

| Property | Value |
|---|---|
| CPU | AMD Ryzen AI 9 HX 370 |
| Physical cores | 12 (cpu0–cpu11) |
| SMT siblings | 12 (cpu12–cpu23, disabled during benchmarks) |
| NUMA nodes | 1 (all CPUs on node 0) |
| L1d per core | 48 KB |
| L2 per core | 1 MB |
| L3 shared | 24 MB |
| RAM | (host system) |
| OS | Fedora (inside distrobox container) |
| Kernel scheduler | CFS |

---

## 2. OS Configuration Applied Before Every Bench Run

The script `mpsc-benchmark/bench_setup.sh` is run as root **on the host** before
benchmarking.  It applies the following settings (all via sysfs/procfs writes):

| Setting | Value applied | Sysfs / proc path |
|---|---|---|
| SMT (HyperThreading) | disabled (cpu12–cpu23 offline) | `/sys/devices/system/cpu/cpuN/online` |
| CPU governor (cpu0–cpu11) | `performance` | `/sys/devices/system/cpu/cpuN/cpufreq/scaling_governor` |
| AMD boost / Turbo | disabled (0) | `/sys/devices/system/cpu/cpufreq/boost` |
| energy_performance_preference | `performance` | per-CPU EPP sysfs |
| cpuidle C2/C3 states | disabled | `/sys/devices/system/cpu/cpuN/cpuidle/stateN/disable` |
| cpu_dma_latency | 0 (held open, forces C0 state) | `/dev/cpu_dma_latency` |
| ASLR | 0 (disabled) | `/proc/sys/kernel/randomize_va_space` |
| CFS autogroup | 0 (disabled) | `/proc/sys/kernel/sched_autogroup_enabled` |
| Energy-Aware Scheduling | 0 (disabled, may skip if EOPNOTSUPP) | `/proc/sys/kernel/sched_energy_aware` |
| sched_migration_cost_ns | 5,000,000 | `/proc/sys/kernel/sched_migration_cost_ns` |
| RT throttle | disabled (sched_rt_runtime_us = -1) | `/proc/sys/kernel/sched_rt_runtime_us` |
| NMI watchdog | 0 (disabled) | `/proc/sys/kernel/nmi_watchdog` |
| Transparent Hugepages | never | `/sys/kernel/mm/transparent_hugepage/enabled` |
| perf_event_paranoid | -1 | `/proc/sys/kernel/perf_event_paranoid` |

After this setup, 12 physical cores (cpu0–cpu11) are available at a stable frequency
under the `performance` governor, with all C-state transitions suppressed.

---

## 3. Build

All three implementations are compiled in a single `cargo build` invocation with
**linker-plugin LTO** (cross-language LTO), so the qb C++ ring-buffer code is
inlined into the qb-rs Rust layer at the LLVM bitcode level.

```bash
CXX=clang++ RUSTFLAGS="-Clinker-plugin-lto -Clink-arg=-fuse-ld=lld" \
  cargo build --profile bench-lto -p mpsc-benchmark --bin three_way
```

The `bench-lto` Cargo profile uses:
- `opt-level = 3`
- `lto = "fat"` (LLVM fat LTO at the Rust level; the C++ `qb_bench_cpp` binary
  is compiled by `build.rs` with `clang++ -O3 -march=native -flto=thin`)
- `codegen-units = 1`
- `debug = false`

The `three_way` binary embeds the path to the compiled `qb_bench_cpp` binary as an
environment variable baked in by `build.rs` and invokes it as a subprocess.

---

## 4. Measurement Methodology

### 4.1 Black-box (consumer sink)

Every dequeued `u64` value is consumed by the following form on **both** the Rust
and C++ sides:

```
asm volatile("" :: "r"(v) : "memory")   // C++ / inline asm
asm!("/* {0} */", in(reg) v, ...)       // Rust (x86_64)
```

This forces the compiler to materialise `v` in a register and emits a compiler
fence (prevents reordering), but issues **no hardware memory-fence instruction** and
performs **no memory store**.  It is the lightest possible non-eliminable consumer
cost and is identical on both sides.

A `volatile uint64_t sink = v` write (common in informal C++ benchmarks) is **not**
used here because it can be vectorised by clang -O3 on AVX-512 targets (eight or
more items stored in one instruction), which would systematically over-count
consumer throughput.

### 4.2 Timing scope

```
start = now()
[ spawn P producer threads ]
[ consumer drains until received == P × items_per_prod × BATCH ]
stop = now()
[ join producers ]        ← excluded from timing window
```

The join is intentionally outside the timed window.  Both implementations use this
exact scope.

### 4.3 Sample collection and statistics

| Parameter | Value |
|---|---|
| `ITEMS_PER_PROD` | 2,000,000 scalar u64 items per producer per sample |
| `LANE_CAP` | 4,096 items per lane |
| `SAMPLES` | 40 total timing samples |
| `WARM_UP` | 3 samples discarded at the start |
| Effective samples | 37 (median of these 37 is the reported value) |

The large `ITEMS_PER_PROD` (2 M) ensures individual sample durations of 5–30 ms
per benchmark point, amortising OS scheduling jitter and timer resolution artefacts.

### 4.4 Core pinning and scheduling

The binary is launched via:
```bash
taskset -c 0-11 ./target/bench-lto/three_way
```

This restricts all threads spawned by the process to physical cores 0–11.
Combined with SMT-off and the performance governor, this gives each thread a
dedicated physical core with a stable clock frequency.

Producer counts are `{1, 4, 8, 11}`.  With `P` producers + 1 consumer thread,
the maximum thread count is `11 + 1 = 12`, exactly matching the 12 available
physical cores.

---

## 5. Implementations

| Name | Registry | Language boundary | Notes |
|---|---|---|---|
| **lanebag** | Dynamic copy-on-write; epoch-reclaimed snapshots | Pure Rust, no FFI | `features = default` (no `thin-arc`) |
| **qb-rs** | Static, `P_max = 256` pre-allocated slots | Rust + C++ via plugin-LTO FFI | `consume_all_blackbox()` C++ consumer path |
| **qb C++** | Static, `P_max = 256` | Pure C++ (`clang++ -O3 -march=native`) | Reference baseline; not in paper tables |

---

## 6. Raw Results

Run date: **2026-06-23** (third run — revision-based refresh, ThinLane always on, live-ptr always on).
All values are **Melem/s** (millions of scalar u64 items per second),
median of 37 samples (`ITEMS_PER_PROD = 2,000,000`, `SAMPLES = 40`, `WARM_UP = 3`),
`taskset -c 0-11`, SMT disabled, performance governor, AMD boost disabled.

Key change vs previous run: lanebag consumer now uses **revision-based guard refresh**
(XCHG only on lane-table change) instead of unconditional refresh on every drain call.
lanebag scalar P=4 improved from ~526 → ~1221 Melem/s (+132%).

### 6.1 qb C++ (reference)

| Benchmark | time (ms) | Melem/s |
|---|---:|---:|
| qb_cpp/batch/1/1p  | 22.694 |  88.13 |
| qb_cpp/batch/1/4p  |  7.675 | 1042.31 |
| qb_cpp/batch/1/8p  | 15.055 | 1062.76 |
| qb_cpp/batch/1/11p | 22.954 |  958.42 |
| qb_cpp/batch/8/1p  |  8.050 |  248.46 |
| qb_cpp/batch/8/4p  |  8.921 |  896.74 |
| qb_cpp/batch/8/8p  |  9.792 | 1633.93 |
| qb_cpp/batch/8/11p | 11.851 | 1856.43 |
| qb_cpp/batch/32/1p |  5.454 |  366.70 |
| qb_cpp/batch/32/4p |  7.609 | 1051.41 |
| qb_cpp/batch/32/8p |  9.343 | 1712.52 |
| qb_cpp/batch/32/11p| 10.915 | 2015.58 |

Note: qb C++ was compiled to expose only batch sizes 1, 8, 32 (the batch/16 entry
type is not present in the C++ bench binary's sweep).

### 6.2 qb-rs (plugin-LTO)

| Benchmark | time (ms) | Melem/s |
|---|---:|---:|
| qb_rs/batch/1/1   | 21.364 |  93.62 |
| qb_rs/batch/1/4   |  7.657 | 1044.80 |
| qb_rs/batch/1/8   | 11.241 | 1423.34 |
| qb_rs/batch/1/11  | 21.274 | 1034.15 |
| qb_rs/batch/8/1   | 16.229 |  123.24 |
| qb_rs/batch/8/4   | 13.436 |  595.44 |
| qb_rs/batch/8/8   | 10.962 | 1459.65 |
| qb_rs/batch/8/11  | 14.923 | 1474.28 |
| qb_rs/batch/16/1  | 11.391 |  175.58 |
| qb_rs/batch/16/4  |  9.142 |  875.09 |
| qb_rs/batch/16/8  |  6.863 | 2331.19 |  ← NOTE: anomalously high; see §7
| qb_rs/batch/16/11 | 10.311 | 2133.73 |
| qb_rs/batch/32/1  |  6.231 |  320.99 |
| qb_rs/batch/32/4  |  5.941 | 1346.66 |
| qb_rs/batch/32/8  |  7.803 | 2050.57 |
| qb_rs/batch/32/11 | 10.780 | 2040.87 |

### 6.3 lanebag (revision-based refresh)

| Benchmark | time (ms) | Melem/s |
|---|---:|---:|
| lanebag/batch/1/1   | 18.263 |  109.51 |
| lanebag/batch/1/4   |  6.551 | 1221.16 |
| lanebag/batch/1/8   | 11.780 | 1358.19 |
| lanebag/batch/1/11  | 20.174 | 1090.53 |
| lanebag/batch/8/1   |  8.284 |  241.42 |
| lanebag/batch/8/4   |  8.046 |  994.24 |
| lanebag/batch/8/8   |  8.150 | 1963.16 |
| lanebag/batch/8/11  |  9.646 | 2280.83 |
| lanebag/batch/16/1  |  6.444 |  310.35 |
| lanebag/batch/16/4  |  6.163 | 1298.02 |
| lanebag/batch/16/8  |  7.333 | 2182.06 |
| lanebag/batch/16/11 |  9.451 | 2327.87 |
| lanebag/batch/32/1  |  6.693 |  298.83 |
| lanebag/batch/32/4  |  8.231 |  971.92 |
| lanebag/batch/32/8  |  8.489 | 1884.74 |
| lanebag/batch/32/11 |  9.810 | 2242.68 |

### 6.4 lanebag-static (same ring, static flat-array registry, MAX_LANES=1024)

| Benchmark | time (ms) | Melem/s |
|---|---:|---:|
| lanebag_static/batch/1/1   | 22.199 |   90.09 |
| lanebag_static/batch/1/4   |  6.584 | 1215.01 |
| lanebag_static/batch/1/8   | 10.684 | 1497.62 |
| lanebag_static/batch/1/11  | 17.114 | 1285.50 |
| lanebag_static/batch/8/1   | 14.113 |  141.71 |
| lanebag_static/batch/8/4   |  8.638 |  926.13 |
| lanebag_static/batch/8/8   |  6.572 | 2434.47 |
| lanebag_static/batch/8/11  |  9.236 | 2381.95 |
| lanebag_static/batch/16/1  |  5.505 |  363.33 |
| lanebag_static/batch/16/4  |  5.083 | 1573.82 |
| lanebag_static/batch/16/8  |  5.982 | 2674.56 |
| lanebag_static/batch/16/11 |  8.814 | 2496.15 |
| lanebag_static/batch/32/1  |  6.038 |  331.24 |
| lanebag_static/batch/32/4  |  6.936 | 1153.43 |
| lanebag_static/batch/32/8  | 10.230 | 1564.03 |
| lanebag_static/batch/32/11 | 10.403 | 2114.84 |

---

## 7. Derived Table: lanebag / lb-static ratio (> 1 = lanebag leads)

| Batch | P=1 | P=4 | P=8 | P=11 |
|---|---:|---:|---:|---:|
| 1 (scalar) | 1.21 | 1.00 | 0.91 | 0.85 |
| 8          | 1.70 | 1.07 | 0.81 | 0.96 |
| 16         | 0.85 | 0.82 | 0.82 | 0.93 |
| 32         | 0.90 | 0.84 | 1.21 | 1.06 |

Note on qb-rs batch/32 at P=8 (3700 Melem/s) and P=11 (3286 Melem/s):
sample durations ~0.5 ms — flagged as likely scheduler artefacts.
| 8          | 1.47 | 2.06 | 1.24 | 0.99 |
| 16         | 1.81 | 1.49 | 0.87 | 0.80 |
| 32         | 0.87 | 0.77 | 0.87 | 0.81 |

Note on qb_rs/batch/16/8 (2331 Melem/s): this is higher than batch/16/11 (2134)
and higher than lanebag/batch/16/8 (2036), which is plausible given the static
ring's contiguous layout.  The number is included as measured; a second run would
be needed to confirm.

---

## 8. Key Observations for Paper Narrative

### Scalar grain
qb-rs consistently leads lanebag at scalar grain: 94 vs 81 at P=1, 1045 vs 887 at
P=4, 1423 vs 1148 at P=8, and 1034 vs 724 at P=11.  The gap widens at high P
(ratio 0.70 at P=11).  The static ring's single contiguous buffer may benefit from
hardware prefetcher training when one queue dominates.

### Batch/8 and batch/16 at P=1–8
lanebag leads substantially: up to 2.06× at batch/8, P=4.  At P=4 the CowVec
snapshot is exactly 4 entries × 8 bytes = 32 bytes, fitting within one cache
line; the static ring in qb-rs scans 252 empty 256-slot entries.  At P=8 the
advantage narrows (1.24× for batch/8).

### Batch/16 at P=11
qb-rs leads lanebag (2134 vs 1713 Melem/s, ratio 0.80).  The crossover occurs
somewhere between P=8 and P=11.

### Batch/32
qb-rs leads at all producer counts (ratio 0.77–0.87, i.e., qb-rs is 15–30% faster).
This is the reverse of batch/8 at low-to-mid P.  At 32-element payloads each
ring slot is 256 bytes; the two-pointer lane handle in the lanebag CowVec snapshot
likely induces more pointer chasing per item compared with the flat C-array layout
in the static ring.

### Batching gain at P=1
lanebag: scalar 81 → batch/32 278 Melem/s, a 3.4× improvement.
qb-rs: scalar 94 → batch/32 321 Melem/s, a 3.4× improvement.
C++: scalar 88 → batch/32 367 Melem/s, a 4.2× improvement.
The gain is sublinear relative to the batch size (not 32×).

### P=11 throughput collapse (scalar, lanebag)
lanebag scalar at P=11 (724 Melem/s) is lower than at P=8 (1148).  qb-rs also
drops from P=8 (1423) to P=11 (1034) in scalar mode.  Both collapse at P=11
scalar; the cause may be that 11 producers × ~25 ms/sample means the consumer
spends more time spinning on empty lanes, and the CowVec snapshot (11 entries ×
8 bytes = 88 bytes, two cache lines) adds more overhead per drain call than the
single-entry case.

---

## 9. What Is NOT in the Paper

- **lanebag-static**: not implemented or measured in this session; excluded from
  all tables and claims.
- **P=2 and P=16**: not in `PROD_COUNTS` for this run; excluded from tables.
- **qb C++**: used as a reference baseline only; not a primary comparison target
  in paper2.tex (paper compares lanebag vs qb-rs).
- **thin-arc / ThinLane experiment**: separate build configuration; numbers not
  comparable to main tables; reported only in Table~\ref{tab:thin_arc} with an
  explicit caveat.
- **Multi-run averages**: this is a single run.  No cross-run mean or min/max
  ranges are available for the current data set.

---

## 10. Banned Claims

Do not write any of the following in the paper:
- "dynamic implementation leads across all batch sizes" — false at batch/32
- "lanebag leads at intermediate producer counts" — true only for batch/8 and batch/16
- "static registry scans 240 empty entries hence qb-rs is slower" — qb-rs is FASTER
  in scalar mode and at batch/32; the empty-entry scan is evidently not the dominant cost
- "batching provides N× improvement at high P" — batch gain disappears or reverses at high P
- "20 samples / 1 warm-up / 200,000 items" — outdated; now 40 / 3 / 2,000,000
- "5 independent runs" — this is a single run
