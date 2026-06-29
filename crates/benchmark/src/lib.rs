//! Shared benchmark primitives for `mpsc-benchmark`.
//!
//! All standalone and Criterion benchmarks in this crate use the types and
//! functions defined here to ensure a consistent, fair measurement methodology.
//!
//! # Fairness contract
//!
//! Every bench in this crate obeys the following rules:
//!
//! 1. **Same black_box on all sides.**  
//!    Consumer code calls [`black_box_reg`] on every dequeued `u64`.  This
//!    emits `asm volatile("" :: "r"(v) : "memory")`, forcing the value into a
//!    register and issuing a compiler fence.  It is a load barrier only — no
//!    actual memory write — so it does not artificially inflate or deflate
//!    throughput.
//!
//! 2. **Same constants everywhere.**  
//!    [`LANE_CAP`], [`ITEMS_PER_PROD`], [`SAMPLES`], [`WARM_UP`],
//!    [`PROD_COUNTS`] are the single source of truth for all bench configurations.
//!
//! 3. **Timing scope: spawn → drain → join.**  
//!    The clock starts before producer threads are spawned and stops after the
//!    consumer has drained all items.  Producer joins happen *after* the stop
//!    so they do not distort throughput numbers.
//!
//! 4. **Batch payload encoding.**  
//!    Batch modes use `[u64; BATCH]` as the queue element type.  Throughput is
//!    reported in total *scalar* items (batch × item‑count), matching the C++
//!    side.
//!
//! 5. **Median of N samples after warm-up.**
//!    The first `WARM_UP` samples are discarded.  Each runner collects
//!    `SAMPLES - WARM_UP` measurements and returns the median of those.

#![allow(dead_code)]

use std::hint::spin_loop;
use std::thread;
use std::time::{Duration, Instant};

// ── Constants ─────────────────────────────────────────────────────────────────

/// Ring-buffer capacity per producer lane used by the Criterion benchmarks
/// (`throughput.rs`, `quick.rs`, `spsc_ceiling.rs`).  These benchmarks do not
/// invoke the C++ subprocess, so this value does not need to match the C++ bench.
pub const LANE_CAP: usize = 4096;

/// Items each producer thread enqueues per sample.
pub const ITEMS_PER_PROD: u64 = 10_000_000;

/// Total samples collected per benchmark point (first N are warm-up).
pub const SAMPLES: usize = 20;

/// Number of samples discarded as warm-up at the start.
pub const WARM_UP: usize = 3;

/// Producer counts swept by the standalone three-way bench.
pub const PROD_COUNTS: &[usize] = &[1, 4, 8, 10];

/// Ring sizes swept in the ring-capacity experiment.
pub const LANE_CAPS: &[usize] = &[1024, 4096, 16384, 65536];

/// Fixed scalar-item capacity per lane used in the paper bench.
/// Ring slot count = MAX_ITEMS_PER_LANE / BATCH so the byte footprint
/// per lane is constant across batch sizes.
pub const MAX_ITEMS_PER_LANE: usize = 65536;

/// Batch sizes (number of `u64` per enqueue call) swept in the full bench.
pub const BATCH_SIZES: &[usize] = &[1, 8, 16, 32];

// ── Black-box ─────────────────────────────────────────────────────────────────

/// Register-barrier black_box: forces `v` into a register + compiler fence.
///
/// Matches `asm volatile("" :: "r"(v) : "memory")` used in the C++ bench and
/// `consume_all_blackbox()` in qb-rs.  On non-x86 targets falls back to
/// `std::hint::black_box`.
#[inline(always)]
pub fn black_box_reg(v: u64) {
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    unsafe {
        core::arch::asm!("/* {0} */", in(reg) v, options(nostack, preserves_flags));
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
    {
        std::hint::black_box(v);
    }
}

// ── Statistics ────────────────────────────────────────────────────────────────

/// Compute the median of a slice (sorts in place).
pub fn median(samples: &mut [Duration]) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

// ── Lanebag runner ────────────────────────────────────────────────────────────

/// Run one lanebag transfer of `ITEMS_PER_PROD` `[u64; BATCH]` per producer.
///
/// Returns wall-clock time from spawn to consumer-fully-drained.
pub fn lanebag_run_once<const BATCH: usize>(nb_prods: usize) -> Duration {
    use lanebag::mpsc::channel;

    let batches_per_prod = ITEMS_PER_PROD / BATCH as u64;
    let total_scalars = batches_per_prod * BATCH as u64 * nb_prods as u64;

    let (mut consumer, producer) = channel::<[u64; BATCH]>(LANE_CAP);

    let handles: Vec<_> = (0..nb_prods)
        .map(|_| {
            let p = producer.clone();
            thread::spawn(move || {
                let item = [0u64; BATCH];
                for _ in 0..batches_per_prod {
                    while !p.enqueue(item) {
                        spin_loop();
                    }
                }
            })
        })
        .collect();
    // Drop the factory handle so only the per-thread clones remain.
    drop(producer);

    let start = Instant::now();
    let mut consumed = 0u64;
    while consumed < total_scalars {
        let n = consumer.consume_all_slices(|items| {
            for item in items {
                for &v in item {
                    black_box_reg(v);
                }
            }
        }) as u64;
        if n == 0 {
            spin_loop();
        } else {
            consumed += n * BATCH as u64;
        }
    }
    let elapsed = start.elapsed();

    for h in handles {
        h.join().unwrap();
    }
    elapsed
}

/// Collect `SAMPLES` measurements and return (median_duration, total_scalars).
pub fn lanebag_bench<const BATCH: usize>(nb_prods: usize) -> (Duration, u64) {
    let total = (ITEMS_PER_PROD / BATCH as u64) * BATCH as u64 * nb_prods as u64;

    // warm-up
    lanebag_run_once::<BATCH>(nb_prods);

    let mut s: Vec<Duration> = (0..SAMPLES - WARM_UP)
        .map(|_| lanebag_run_once::<BATCH>(nb_prods))
        .collect();
    s.sort();
    (s[(SAMPLES - WARM_UP) / 2], total)
}

// ── qb-rs runner ─────────────────────────────────────────────────────────────

/// Run one qb-rs transfer of `ITEMS_PER_PROD` `[u64; BATCH]` per producer.
pub fn qbrs_run_once<const BATCH: usize>(nb_prods: usize) -> Duration {
    use qb_rs::mpsc::channel_with_producers;

    let batches_per_prod = ITEMS_PER_PROD / BATCH as u64;
    let total_scalars = batches_per_prod * BATCH as u64 * nb_prods as u64;

    let (mut consumer, producers) = channel_with_producers::<[u64; BATCH], LANE_CAP>(nb_prods);

    let start = Instant::now();

    let handles: Vec<_> = producers
        .into_iter()
        .map(|prod| {
            thread::spawn(move || {
                let item = [0u64; BATCH];
                for _ in 0..batches_per_prod {
                    while !prod.enqueue(item) {
                        spin_loop();
                    }
                }
            })
        })
        .collect();

    let mut consumed = 0u64;
    while consumed < total_scalars {
        let n = consumer.consume_all_slices(|items| {
            for item in items {
                for &v in item {
                    black_box_reg(v);
                }
            }
        }) as u64;
        if n == 0 {
            spin_loop();
        } else {
            consumed += n * BATCH as u64;
        }
    }

    let elapsed = start.elapsed();

    for h in handles {
        h.join().unwrap();
    }

    elapsed
}

/// Collect `SAMPLES` measurements for qb-rs and return (median, total_scalars).
pub fn qbrs_bench<const BATCH: usize>(nb_prods: usize) -> (Duration, u64) {
    let total = (ITEMS_PER_PROD / BATCH as u64) * BATCH as u64 * nb_prods as u64;

    qbrs_run_once::<BATCH>(nb_prods);

    let mut s: Vec<Duration> = (0..SAMPLES - WARM_UP)
        .map(|_| qbrs_run_once::<BATCH>(nb_prods))
        .collect();
    s.sort();
    (s[(SAMPLES - WARM_UP) / 2], total)
}

/// Run one qb-rs transfer with a compile-time ring capacity.
/// Used for the fixed-capacity paper bench where CAP = MAX_ITEMS_PER_LANE / BATCH.
pub fn qbrs_run_once_cap<const BATCH: usize, const CAP: usize>(nb_prods: usize) -> Duration {
    use qb_rs::mpsc::channel_with_producers;

    let batches_per_prod = ITEMS_PER_PROD / BATCH as u64;
    let total_scalars = batches_per_prod * BATCH as u64 * nb_prods as u64;

    let (mut consumer, producers) = channel_with_producers::<[u64; BATCH], CAP>(nb_prods);

    let handles: Vec<_> = producers
        .into_iter()
        .map(|prod| {
            thread::spawn(move || {
                let item = [0u64; BATCH];
                for _ in 0..batches_per_prod {
                    while !prod.enqueue(item) {
                        spin_loop();
                    }
                }
            })
        })
        .collect();

    let start = Instant::now();
    let mut consumed = 0u64;
    while consumed < total_scalars {
        let n = consumer.consume_all_slices(|items| {
            for item in items {
                for &v in item {
                    black_box_reg(v);
                }
            }
        }) as u64;
        if n == 0 {
            spin_loop();
        } else {
            consumed += n * BATCH as u64;
        }
    }
    let elapsed = start.elapsed();
    for h in handles {
        h.join().unwrap();
    }
    elapsed
}

pub fn qbrs_bench_cap<const BATCH: usize, const CAP: usize>(nb_prods: usize) -> (Duration, u64) {
    let total = (ITEMS_PER_PROD / BATCH as u64) * BATCH as u64 * nb_prods as u64;
    qbrs_run_once_cap::<BATCH, CAP>(nb_prods);
    let mut s: Vec<Duration> = (0..SAMPLES - WARM_UP)
        .map(|_| qbrs_run_once_cap::<BATCH, CAP>(nb_prods))
        .collect();
    s.sort();
    (s[(SAMPLES - WARM_UP) / 2], total)
}

// ── lanebag-static runner ─────────────────────────────────────────────────────

/// Run one lanebag-static transfer of `ITEMS_PER_PROD` `[u64; BATCH]` per producer.
///
/// lanebag-static uses the same SPSC ring primitive as lanebag but with a flat
/// static slot array (up to MAX_LANES=1024) instead of a CowVec snapshot.
/// The consumer scans `published_lanes` slots (high-water mark), not the full
/// static array, so the scan length matches the number of ever-registered producers.
pub fn lanebag_static_run_once<const BATCH: usize>(nb_prods: usize) -> Duration {
    use lanebag_static::mpsc::channel;

    let batches_per_prod = ITEMS_PER_PROD / BATCH as u64;
    let total_scalars = batches_per_prod * BATCH as u64 * nb_prods as u64;

    let (mut consumer, producer) = channel::<[u64; BATCH], 4097>();

    let start = std::time::Instant::now();

    let handles: Vec<_> = (0..nb_prods)
        .map(|i| {
            let p = producer.clone();
            std::thread::spawn(move || {
                let item = [0u64; BATCH];
                for _ in 0..batches_per_prod {
                    while !p.enqueue(item) {
                        std::hint::spin_loop();
                    }
                }
            })
        })
        .collect();

    let mut consumed = 0u64;
    while consumed < total_scalars {
        let n = consumer.consume_all_slices(|items| {
            for item in items {
                for &v in item {
                    black_box_reg(v);
                }
            }
        }) as u64;
        if n == 0 {
            std::hint::spin_loop();
        } else {
            consumed += n * BATCH as u64;
        }
    }

    let elapsed = start.elapsed();
    for h in handles {
        h.join().unwrap();
    }
    elapsed
}

/// Collect `SAMPLES` measurements for lanebag-static and return (median, total_scalars).
pub fn lanebag_static_bench<const BATCH: usize>(nb_prods: usize) -> (Duration, u64) {
    let total = (ITEMS_PER_PROD / BATCH as u64) * BATCH as u64 * nb_prods as u64;

    lanebag_static_run_once::<BATCH>(nb_prods);

    let mut s: Vec<Duration> = (0..SAMPLES - WARM_UP)
        .map(|_| lanebag_static_run_once::<BATCH>(nb_prods))
        .collect();
    s.sort();
    (s[(SAMPLES - WARM_UP) / 2], total)
}

// ── Parametric-cap runners ────────────────────────────────────────────────────
// Same as above but accept `cap` at runtime; used for the ring-size sweep.

pub fn lanebag_run_once_cap<const BATCH: usize>(nb_prods: usize, cap: usize) -> Duration {
    use lanebag::mpsc::channel;

    let batches_per_prod = ITEMS_PER_PROD / BATCH as u64;
    let total_scalars = batches_per_prod * BATCH as u64 * nb_prods as u64;

    let (mut consumer, producer) = channel::<[u64; BATCH]>(cap);

    let start = Instant::now();

    let handles: Vec<_> = (0..nb_prods)
        .map(|i| {
            let p = producer.clone();
            thread::spawn(move || {
                let item = [0u64; BATCH];
                for _ in 0..batches_per_prod {
                    while !p.enqueue(item) {
                        spin_loop();
                    }
                }
            })
        })
        .collect();

    let mut consumed = 0u64;
    while consumed < total_scalars {
        let n = consumer.consume_all_slices(|items| {
            for item in items {
                for &v in item {
                    black_box_reg(v);
                }
            }
        }) as u64;
        if n == 0 {
            spin_loop();
        } else {
            consumed += n * BATCH as u64;
        }
    }

    let elapsed = start.elapsed();
    for h in handles {
        h.join().unwrap();
    }
    elapsed
}

pub fn lanebag_bench_cap<const BATCH: usize>(nb_prods: usize, cap: usize) -> (Duration, u64) {
    let total = (ITEMS_PER_PROD / BATCH as u64) * BATCH as u64 * nb_prods as u64;
    lanebag_run_once_cap::<BATCH>(nb_prods, cap);
    let mut s: Vec<Duration> = (0..SAMPLES - WARM_UP)
        .map(|_| lanebag_run_once_cap::<BATCH>(nb_prods, cap))
        .collect();
    s.sort();
    (s[(SAMPLES - WARM_UP) / 2], total)
}

/// Run one lanebag-static transfer with ring storage size `N` (= `cap + 1`).
/// `N` must be supplied as a const generic so the lane type is known at compile time.
pub fn lanebag_static_run_once_cap<const BATCH: usize, const N: usize>(
    nb_prods: usize,
) -> Duration {
    use lanebag_static::mpsc::channel;

    let batches_per_prod = ITEMS_PER_PROD / BATCH as u64;
    let total_scalars = batches_per_prod * BATCH as u64 * nb_prods as u64;

    let (mut consumer, producer) = channel::<[u64; BATCH], N>();

    let start = std::time::Instant::now();

    let handles: Vec<_> = (0..nb_prods)
        .map(|i| {
            let p = producer.clone();
            std::thread::spawn(move || {
                let item = [0u64; BATCH];
                for _ in 0..batches_per_prod {
                    while !p.enqueue(item) {
                        std::hint::spin_loop();
                    }
                }
            })
        })
        .collect();

    let mut consumed = 0u64;
    while consumed < total_scalars {
        let n = consumer.consume_all_slices(|items| {
            for item in items {
                for &v in item {
                    black_box_reg(v);
                }
            }
        }) as u64;
        if n == 0 {
            std::hint::spin_loop();
        } else {
            consumed += n * BATCH as u64;
        }
    }

    let elapsed = start.elapsed();
    for h in handles {
        h.join().unwrap();
    }
    elapsed
}

pub fn lanebag_static_bench_cap<const BATCH: usize, const N: usize>(
    nb_prods: usize,
) -> (Duration, u64) {
    let total = (ITEMS_PER_PROD / BATCH as u64) * BATCH as u64 * nb_prods as u64;
    lanebag_static_run_once_cap::<BATCH, N>(nb_prods);
    let mut s: Vec<Duration> = (0..SAMPLES - WARM_UP)
        .map(|_| lanebag_static_run_once_cap::<BATCH, N>(nb_prods))
        .collect();
    s.sort();
    (s[(SAMPLES - WARM_UP) / 2], total)
}

// ── Formatting helpers ────────────────────────────────────────────────────────

/// Print a bench row: `name  time_ms  thrpt_melem_s`.
pub fn print_row(name: &str, elapsed: Duration, total_scalars: u64) {
    let ms = elapsed.as_secs_f64() * 1e3;
    let thrpt = total_scalars as f64 / elapsed.as_secs_f64() / 1e6;
    println!("{:<46}  {:>10.3}  {:>14.2}", name, ms, thrpt);
}

/// Print the standard table header.
pub fn print_header() {
    println!(
        "{:<46}  {:>10}  {:>14}",
        "benchmark", "time (ms)", "thrpt (Melem/s)"
    );
    println!("{}", "-".repeat(74));
}
