//! consumer_cost — Consumer-side microbenchmarks.
//!
//! Measures consumer scan cost in isolation, independent of concurrent producers.
//!
//! Experiments:
//!   1. empty_scan  — Consumer calls drain repeatedly on lanes with nothing in them.
//!      Reports ns/scan as a function of P (active lanes).
//!
//!   2. prefilled_drain — Producers fill their lanes to 50% capacity, then stop.
//!      Consumer drains the pre-filled items with no concurrency.
//!      Reports ns/item and Melem/s as a function of P and BATCH.
//!
//! Run: taskset -c 0-11 ./target/bench-lto/consumer_cost

use mpsc_benchmark::{black_box_reg, LANE_CAP, PROD_COUNTS, SAMPLES, WARM_UP};
use std::hint::spin_loop;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

// ── Empty-scan experiment ─────────────────────────────────────────────────────

const EMPTY_SCANS: u64 = 100_000;

fn lanebag_empty_scan(nb_prods: usize) -> Duration {
    use lanebag::mpsc::channel;

    // Create channel and register all lanes by doing one enqueue + drain cycle.
    let (mut consumer, producer) = channel::<u64>(LANE_CAP);
    let producers: Vec<_> = (0..nb_prods).map(|_| producer.clone()).collect();
    // Force lane registration by enqueuing once per producer
    for p in &producers {
        while !p.enqueue(0u64) { spin_loop(); }
    }
    while consumer.consume_all_slices(|s| { for &v in s { black_box_reg(v); } }) > 0 {}

    // Now measure empty scans — no producers are enqueuing
    let start = Instant::now();
    for _ in 0..EMPTY_SCANS {
        consumer.consume_all_slices(|s| {
            for &v in s { black_box_reg(v); }
        });
    }
    start.elapsed()
}

// ── Prefilled-drain experiment ────────────────────────────────────────────────

const PREFILL_FRACTION: usize = 2; // fill to 1/PREFILL_FRACTION capacity

fn lanebag_prefilled_drain<const BATCH: usize>(nb_prods: usize) -> (Duration, u64) {
    use lanebag::mpsc::channel;

    let fill_per_prod = LANE_CAP / PREFILL_FRACTION;
    let total_scalars = fill_per_prod as u64 * BATCH as u64 * nb_prods as u64;

    let (mut consumer, producer) = channel::<[u64; BATCH]>(LANE_CAP);

    // Fill lanes from worker threads using a barrier to synchronize completion
    let barrier = Arc::new(Barrier::new(nb_prods + 1));
    let handles: Vec<_> = (0..nb_prods).map(|_| {
        let p = producer.clone();
        let b = barrier.clone();
        thread::spawn(move || {
            let item = [0u64; BATCH];
            for _ in 0..fill_per_prod {
                while !p.enqueue(item) { spin_loop(); }
            }
            b.wait(); // signal filled
        })
    }).collect();
    barrier.wait(); // wait until all producers have filled

    // Drain with no concurrent producers
    let start = Instant::now();
    let mut consumed = 0u64;
    while consumed < total_scalars {
        let n = consumer.consume_all_slices(|items| {
            for item in items {
                for &v in item { black_box_reg(v); }
            }
        }) as u64;
        if n == 0 { break; } // ring is empty
        consumed += n * BATCH as u64;
    }
    let elapsed = start.elapsed();

    for h in handles { h.join().unwrap(); }
    (elapsed, consumed)
}

fn median_duration(samples: &mut Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn print_header() {
    println!(
        "{:<52} {:>10}  {:>14}",
        "benchmark", "time (ms)", "value"
    );
    println!("{}", "-".repeat(80));
}

fn main() {
    println!("consumer_cost — isolated consumer-scan microbenchmarks");
    println!("  LANE_CAP={LANE_CAP}  EMPTY_SCANS={EMPTY_SCANS}  PREFILL=50%");
    println!();

    // ── 1. Empty-scan cost ──────────────────────────────────────────────────
    println!("── Empty scan (ns / scan call, lanebag) ─────────────────────────");
    print_header();

    for &np in PROD_COUNTS {
        // warm-up
        lanebag_empty_scan(np);
        let mut s: Vec<Duration> = (0..SAMPLES - WARM_UP)
            .map(|_| lanebag_empty_scan(np))
            .collect();
        let med = median_duration(&mut s);
        let ns_per_scan = med.as_nanos() as f64 / EMPTY_SCANS as f64;
        println!(
            "{:<52} {:>10.3}  {:>11.1} ns/scan",
            format!("empty_scan/{}p", np),
            med.as_secs_f64() * 1e3,
            ns_per_scan
        );
    }

    println!();

    // ── 2. Prefilled drain ──────────────────────────────────────────────────
    println!("── Prefilled drain (Melem/s, no concurrent producers, lanebag) ──");
    print_header();

    macro_rules! run_prefill {
        ($b:literal, $np:expr) => {{
            let mut s: Vec<(Duration, u64)> = (0..SAMPLES - WARM_UP)
                .map(|_| lanebag_prefilled_drain::<$b>($np))
                .collect();
            s.sort_by_key(|(d, _)| *d);
            let (med_d, med_n) = s[(SAMPLES - WARM_UP) / 2];
            let thrpt = med_n as f64 / med_d.as_secs_f64() / 1e6;
            println!(
                "{:<52} {:>10.3}  {:>11.2} Melem/s",
                format!("prefill/batch{}/{}", $b, $np),
                med_d.as_secs_f64() * 1e3,
                thrpt
            );
        }};
    }

    for &np in PROD_COUNTS {
        // warm-up for each np
        lanebag_prefilled_drain::<1>(np);
        run_prefill!(1, np);
        run_prefill!(8, np);
        run_prefill!(16, np);
        run_prefill!(32, np);
    }

    println!();
    println!("NOTE:");
    println!("  empty_scan measures overhead of visiting P lane handles with nothing to drain.");
    println!("  prefilled_drain measures peak per-item drain throughput with zero producer contention.");
    println!("  Comparing prefilled to three_way throughput shows how much of the gap is");
    println!("  producer-side (ring full / spinning) vs consumer-side (scan + copy cost).");
}
