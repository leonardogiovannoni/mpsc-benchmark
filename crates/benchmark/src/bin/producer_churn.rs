//! producer_churn — Rolling producer replacement (lanebag vs lanebag-static).
//!
//! **lanebag** — dynamic registry.  C concurrent producers, each sends
//! `ITEMS_PER_WAVE` scalars, then spawns one replacement and retires its lane
//! (1-for-1 rolling replacement).  The consumer scan length tracks the number
//! of currently live lanes: exactly C lanes at any moment.
//!
//! **lanebag-static** — static registry, fixed pool of `MAX_PRODS = 8`
//! pre-registered threads.  Only `C` of the 8 workers are assigned items;
//! the other `8 − C` idle-spin.  The consumer always scans all 8 registered
//! lanes regardless of how many are active, showing the wasted-scan cost that
//! the dynamic registry avoids.
//!
//! In addition the **growing sweep** exercises lanebag's registry growth: starts
//! with 1 producer and doubles to `MAX_PRODS = 8`, then holds steady.
//!
//! Metrics:
//!   thrpt       — total scalar items transferred / total wall time
//!   ns/lifetime — wall time / total producer lifetimes (lanebag) or
//!                 wall time / TOTAL_REGISTRATIONS (lb-static, for comparability)
//!
//! Run: taskset -c 0-10 ./target/bench-lto/producer_churn

use mpsc_benchmark::black_box_reg;
use std::hint::spin_loop;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

// ── Benchmark parameters ──────────────────────────────────────────────────────

/// Scalars each producer thread sends before spawning its replacement and exiting.
const ITEMS_PER_WAVE: u64 = 100_000;
/// Total producer lifetimes (registration + send + retire cycles) per sample.
const TOTAL_REGISTRATIONS: u64 = 600;
/// Ring-buffer slot capacity per lane.
const RING_CAP: usize = 8192;
/// Measurement samples collected per configuration.
const SAMPLES: usize = 10;
/// Samples discarded as warm-up.
const WARM_UP: usize = 2;
/// Concurrent producer counts swept in the steady scenario.
const STEADY_CONCURRENT: &[usize] = &[1, 2, 4, 8];
/// Maximum concurrent producers in the growing scenario.
const MAX_PRODS: usize = 8;

// ── Steady rolling-replacement runner ─────────────────────────────────────────

/// Run one sample: `concurrent` producers replace themselves 1-for-1 for
/// exactly `TOTAL_REGISTRATIONS` total producer lifetimes.
fn steady_run(concurrent: usize) -> Duration {
    use lanebag::mpsc::channel;

    let total_items = ITEMS_PER_WAVE * TOTAL_REGISTRATIONS;
    let (mut consumer, factory) = channel::<u64>(RING_CAP);

    // Budget: replacements that can still be spawned after the initial batch.
    let remaining = Arc::new(AtomicU64::new(
        TOTAL_REGISTRATIONS.saturating_sub(concurrent as u64),
    ));

    let start = Instant::now();

    for _ in 0..concurrent {
        let p = factory.clone();
        let rem = Arc::clone(&remaining);
        thread::spawn(move || steady_producer(p, rem));
    }
    drop(factory);

    let mut consumed = 0u64;
    while consumed < total_items {
        let n = consumer.consume_all_slices(|items| {
            for &v in items {
                black_box_reg(v);
            }
        }) as u64;
        if n == 0 {
            spin_loop();
        } else {
            consumed += n;
        }
    }
    start.elapsed()
}

/// Send `ITEMS_PER_WAVE` items, atomically claim a replacement slot, spawn one
/// new producer, then drop the lane (triggering retirement in the registry).
fn steady_producer(p: lanebag::mpsc::Producer<u64>, remaining: Arc<AtomicU64>) {
    for _ in 0..ITEMS_PER_WAVE {
        while !p.enqueue(0u64) {
            spin_loop();
        }
    }
    // Claim one replacement slot; if the budget is exhausted, just exit.
    let claimed = remaining.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
        if v > 0 { Some(v - 1) } else { None }
    });
    if claimed.is_ok() {
        let new_p = p.clone();
        let rem = Arc::clone(&remaining);
        thread::spawn(move || steady_producer(new_p, rem));
    }
    // `p` drops here → lane retirement triggered in lanebag
}

// ── Growing-to-MAX_PRODS runner ───────────────────────────────────────────────

/// Run one sample: 1 initial producer; each on exit spawns 2 replacements until
/// `MAX_PRODS` concurrent producers are active, then 1-for-1 steady state.
fn grow_run() -> Duration {
    use lanebag::mpsc::channel;

    let total_items = ITEMS_PER_WAVE * TOTAL_REGISTRATIONS;
    let (mut consumer, factory) = channel::<u64>(RING_CAP);

    let remaining = Arc::new(AtomicU64::new(TOTAL_REGISTRATIONS - 1));
    let active = Arc::new(AtomicUsize::new(1));

    let start = Instant::now();

    {
        let p = factory.clone();
        let rem = Arc::clone(&remaining);
        let act = Arc::clone(&active);
        thread::spawn(move || grow_producer(p, rem, act));
    }
    drop(factory);

    let mut consumed = 0u64;
    while consumed < total_items {
        let n = consumer.consume_all_slices(|items| {
            for &v in items {
                black_box_reg(v);
            }
        }) as u64;
        if n == 0 {
            spin_loop();
        } else {
            consumed += n;
        }
    }
    start.elapsed()
}

/// Producer for the growing scenario.  Spawns 2 replacements while below
/// `MAX_PRODS`, then 1 replacement once at capacity.
fn grow_producer(
    p: lanebag::mpsc::Producer<u64>,
    remaining: Arc<AtomicU64>,
    active: Arc<AtomicUsize>,
) {
    for _ in 0..ITEMS_PER_WAVE {
        while !p.enqueue(0u64) {
            spin_loop();
        }
    }

    let cur_active = active.load(Ordering::Relaxed);
    let want = if cur_active < MAX_PRODS { 2usize } else { 1 };
    let mut spawned = 0usize;

    for _ in 0..want {
        let claimed = remaining.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            if v > 0 { Some(v - 1) } else { None }
        });
        if claimed.is_ok() {
            let new_p = p.clone();
            let rem = Arc::clone(&remaining);
            let act = Arc::clone(&active);
            thread::spawn(move || grow_producer(new_p, rem, act));
            spawned += 1;
        }
    }

    // Net change in active: +spawned (new threads) − 1 (self exits).
    match spawned.cmp(&1) {
        std::cmp::Ordering::Greater => {
            active.fetch_add(spawned - 1, Ordering::Relaxed);
        }
        std::cmp::Ordering::Less => {
            active.fetch_sub(1, Ordering::Relaxed);
        }
        std::cmp::Ordering::Equal => { /* net zero */ }
    }
    // `p` drops here → lane retirement
}

// ── lanebag-static fixed-pool runner ─────────────────────────────────────────
//
// Exactly MAX_PRODS=8 threads are spawned and each registers its lane on the
// first enqueue call.  The consumer therefore always scans 8 lanes.
// Only `concurrent` of the 8 workers are pre-loaded with items; the rest
// idle-spin until shutdown.  Total items transferred equals the lanebag case
// so throughput is directly comparable.

fn lb_static_steady_run(concurrent: usize) -> Duration {
    use lanebag_static::mpsc::channel;

    let total_items = ITEMS_PER_WAVE * TOTAL_REGISTRATIONS;
    let (mut consumer, factory) = channel::<u64, 8193>(); // RING_CAP=8192, N=CAP+1

    // Per-worker item budgets: set upfront, workers drain to zero then idle.
    // `concurrent` workers share total_items evenly; the rest get 0.
    let items_per_active = total_items / concurrent as u64;
    let remainder = total_items - items_per_active * concurrent as u64;

    let budgets: Vec<Arc<AtomicU64>> = (0..MAX_PRODS)
        .map(|i| {
            let v = if i < concurrent {
                items_per_active + if i == concurrent - 1 { remainder } else { 0 }
            } else {
                0
            };
            Arc::new(AtomicU64::new(v))
        })
        .collect();

    let shutdown = Arc::new(AtomicBool::new(false));

    // Spawn exactly MAX_PRODS threads — each registers its own static lane.
    let handles: Vec<_> = budgets
        .iter()
        .map(|budget| {
            let p = factory.clone();
            let b = Arc::clone(budget);
            let s = Arc::clone(&shutdown);
            thread::spawn(move || {
                let n = b.load(Ordering::Acquire);
                // Send pre-assigned items (may be 0 for idle workers).
                for _ in 0..n {
                    while !p.enqueue(0u64) {
                        spin_loop();
                    }
                }
                // Idle until the consumer is done.
                while !s.load(Ordering::Relaxed) {
                    spin_loop();
                }
                // `p` drops here — but lanebag-static never removes the lane.
            })
        })
        .collect();
    drop(factory);

    let start = Instant::now();
    let mut consumed = 0u64;
    while consumed < total_items {
        // Consumer always visits all MAX_PRODS registered lanes.
        let n = consumer.consume_all_slices(|items| {
            for &v in items {
                black_box_reg(v);
            }
        }) as u64;
        if n == 0 {
            spin_loop();
        } else {
            consumed += n;
        }
    }
    let elapsed = start.elapsed();

    shutdown.store(true, Ordering::Release);
    for h in handles {
        h.join().unwrap();
    }
    elapsed
}

fn run_lb_static_steady(concurrent: usize) -> Duration {
    let _ = lb_static_steady_run(concurrent); // extra warm-up
    let mut samples: Vec<Duration> = (0..SAMPLES - WARM_UP)
        .map(|_| lb_static_steady_run(concurrent))
        .collect();
    samples.sort();
    samples[samples.len() / 2]
}

// ── Bench harness ─────────────────────────────────────────────────────────────

fn run_steady(concurrent: usize) -> Duration {
    let _ = steady_run(concurrent); // extra warm-up
    let mut samples: Vec<Duration> = (0..SAMPLES - WARM_UP)
        .map(|_| steady_run(concurrent))
        .collect();
    samples.sort();
    samples[samples.len() / 2]
}

fn run_grow() -> Duration {
    let _ = grow_run();
    let mut samples: Vec<Duration> = (0..SAMPLES - WARM_UP).map(|_| grow_run()).collect();
    samples.sort();
    samples[samples.len() / 2]
}

fn print_row(name: &str, med: Duration) {
    let total_items = ITEMS_PER_WAVE * TOTAL_REGISTRATIONS;
    let thrpt = total_items as f64 / med.as_secs_f64() / 1e6;
    let ns_per_lifetime = med.as_nanos() as f64 / TOTAL_REGISTRATIONS as f64;
    println!(
        "{:<52} {:>10.3}  {:>14.2}  {:>12.0}",
        name,
        med.as_secs_f64() * 1e3,
        thrpt,
        ns_per_lifetime,
    );
}

fn main() {
    println!("producer_churn — lanebag (dynamic registry) vs lanebag-static (fixed pool)");
    println!(
        "  ITEMS_PER_WAVE={ITEMS_PER_WAVE}  TOTAL_REGISTRATIONS={TOTAL_REGISTRATIONS}  \
         RING_CAP={RING_CAP}  MAX_PRODS={MAX_PRODS}"
    );
    println!(
        "  lanebag:        C active producers, 1-for-1 rolling replacement — consumer scans C lanes"
    );
    println!(
        "  lanebag-static: {MAX_PRODS} pre-registered threads, C active — consumer always scans {MAX_PRODS} lanes"
    );
    println!(
        "  median of {} samples ({} warm-up discarded)\n",
        SAMPLES - WARM_UP,
        WARM_UP
    );

    println!(
        "{:<52} {:>10}  {:>14}  {:>12}",
        "benchmark", "time (ms)", "thrpt (Melem/s)", "ns/lifetime"
    );
    println!("{}", "-".repeat(92));

    println!("── lanebag (dynamic, rolls lanes, consumer scans C lanes) ──");
    for &c in STEADY_CONCURRENT {
        let med = run_steady(c);
        print_row(&format!("churn/lanebag/steady/{c}p"), med);
    }

    println!();
    println!(
        "── lanebag-static (fixed pool of {MAX_PRODS} lanes, consumer always scans {MAX_PRODS}) ──"
    );
    for &c in STEADY_CONCURRENT {
        let med = run_lb_static_steady(c);
        print_row(
            &format!("churn/lb-static/{c}active_of_{MAX_PRODS}lanes"),
            med,
        );
    }

    println!();
    println!("── lanebag grow 1→{MAX_PRODS} (dynamic, consumer scan grows with live lanes) ──");
    let med = run_grow();
    print_row(&format!("churn/lanebag/grow_to_{MAX_PRODS}"), med);

    println!();
    println!("thrpt:       total scalars / wall time (all churn overhead included).");
    println!(
        "ns/lifetime: wall time / {TOTAL_REGISTRATIONS} (lanebag: per register+send+retire cycle)."
    );
    println!("lanebag-static thrpt at C<{MAX_PRODS} reflects wasted scans over idle lanes.");
}
