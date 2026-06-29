//! grain_fixed_capacity — Communication-grain experiment with fixed scalar ring capacity.
//!
//! Standard grid (in `three_way`) varies batch size with LANE_CAP=4096 slots fixed,
//! so batch/32 has 32× more byte footprint per ring than scalar.
//!
//! This binary holds the *total scalar capacity* constant at 4096 scalars per lane
//! regardless of batch size:
//!   LANE_CAP(B) = 4096 / B  (rounded down)
//!
//! This means every batch mode transfers the same number of scalars per ring
//! before the ring fills, making the Publication-Frequency effect (fewer Release
//! stores at larger B) the dominant variable while keeping buffering capacity
//! and per-lane byte footprint roughly constant.
//!
//! Run: taskset -c 0-11 ./target/bench-lto/grain_fixed_capacity

use mpsc_benchmark::{
    ITEMS_PER_PROD, PROD_COUNTS, SAMPLES, WARM_UP,
    black_box_reg,
};
use std::hint::spin_loop;
use std::thread;
use std::time::{Duration, Instant};

// Batch sizes to sweep
const BATCH_SIZES: &[usize] = &[1, 8, 16, 32];

fn lanebag_run_once_cap<const BATCH: usize>(nb_prods: usize, lane_cap: usize) -> Duration {
    use lanebag::mpsc::channel;

    let batches_per_prod = ITEMS_PER_PROD / BATCH as u64;
    let total_scalars = batches_per_prod * BATCH as u64 * nb_prods as u64;

    let (mut consumer, producer) = channel::<[u64; BATCH]>(lane_cap);

    let start = Instant::now();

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
    for h in handles { h.join().unwrap(); }
    elapsed
}

fn run_lanebag<const BATCH: usize>(nb_prods: usize) -> (Duration, u64) {
    let lane_cap = (4096 / BATCH).max(4);
    let total = (ITEMS_PER_PROD / BATCH as u64) * BATCH as u64 * nb_prods as u64;
    // warm-up
    lanebag_run_once_cap::<BATCH>(nb_prods, lane_cap);
    let mut s: Vec<Duration> = (0..SAMPLES - WARM_UP)
        .map(|_| lanebag_run_once_cap::<BATCH>(nb_prods, lane_cap))
        .collect();
    s.sort();
    (s[(SAMPLES - WARM_UP) / 2], total)
}

fn print_row(name: &str, elapsed: Duration, total: u64) {
    let ms = elapsed.as_secs_f64() * 1e3;
    let thrpt = total as f64 / elapsed.as_secs_f64() / 1e6;
    println!("{:<48} {:>10.3}  {:>14.2}", name, ms, thrpt);
}

fn header() {
    println!(
        "{:<48} {:>10}  {:>14}",
        "benchmark", "time (ms)", "thrpt (Melem/s)"
    );
    println!("{}", "-".repeat(76));
}

fn main() {
    println!("grain_fixed_capacity — LANE_CAP = 4096 / BATCH (fixed scalar capacity)");
    println!("  Items/producer: {ITEMS_PER_PROD}  |  Samples: {SAMPLES}  |  WarmUp: {WARM_UP}");
    println!(
        "  Effective LANE_CAP: scalar=4096  batch/8=512  batch/16=256  batch/32=128"
    );
    println!();

    println!("── lanebag (fixed-scalar-cap) ────────────────────────────────────");
    header();

    for &np in PROD_COUNTS {
        macro_rules! run_b {
            ($b:literal) => {{
                let (t, tot) = run_lanebag::<$b>(np);
                print_row(&format!("lanebag_fixcap/batch/{}/{}", $b, np), t, tot);
            }};
        }
        run_b!(1);
        run_b!(8);
        run_b!(16);
        run_b!(32);
    }

    println!();
    println!("NOTE: Compare with three_way standard output (LANE_CAP=4096 slots fixed).");
    println!("      If batch/8 advantage persists here, publication frequency is");
    println!("      the cause.  If it disappears, ring byte-footprint is the cause.");
}
