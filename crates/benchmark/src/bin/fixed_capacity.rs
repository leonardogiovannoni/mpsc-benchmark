//! fixed_capacity — bench with ring_size = MAX_ITEMS_PER_LANE / BATCH.
//!
//! This is a fresh variant of three_way that fixes the total scalar buffering
//! capacity per lane at MAX_ITEMS_PER_LANE = 65536, then derives the ring slot
//! count as:
//!
//!   ring_slots = MAX_ITEMS_PER_LANE / BATCH
//!
//! so that:
//!   batch/1  → ring = 65536 slots  (× 8 B = 512 KiB per lane)
//!   batch/8  → ring = 8192 slots   (× 64 B = 512 KiB per lane)
//!   batch/16 → ring = 4096 slots   (× 128 B = 512 KiB per lane)
//!   batch/32 → ring = 2048 slots   (× 256 B = 512 KiB per lane)
//!
//! This isolates publication frequency (fewer Ring slots per scalar item at
//! larger batches) from ring byte footprint (which is held constant).
//! Compare with three_way where LANE_CAP=4096 is fixed and footprint varies.
//!
//! Only the Rust implementations (lanebag + lanebag-static) are swept here;
//! the C++ bench does not support a runtime ring-size parameter.
//!
//! Build:
//!   CXX=clang++ RUSTFLAGS="-Clinker-plugin-lto -Clink-arg=-fuse-ld=lld" \
//!     cargo build --profile bench-lto -p mpsc-benchmark --bin fixed_capacity
//!   taskset -c 0-10 ./target/bench-lto/fixed_capacity

#![allow(clippy::cast_precision_loss)]

use mpsc_benchmark::{
    BATCH_SIZES, PROD_COUNTS, SAMPLES, WARM_UP,
    lanebag_bench_cap, lanebag_static_bench_cap, print_row,
};

/// Total scalar items buffered per lane, constant across all batch sizes.
const MAX_ITEMS_PER_LANE: usize = 65536;

fn header() {
    println!(
        "{:<52} {:>10}  {:>14}",
        "benchmark", "time (ms)", "thrpt (Melem/s)"
    );
    println!("{}", "-".repeat(80));
}

fn main() {
    println!();
    println!("fixed_capacity — ring_slots = MAX_ITEMS_PER_LANE / BATCH");
    println!("  MAX_ITEMS_PER_LANE = {MAX_ITEMS_PER_LANE}  (65536 scalar items per lane, always)");
    println!("  Samples: {}  Warm-up: {}  Items/producer: {} M",
        SAMPLES, WARM_UP, mpsc_benchmark::ITEMS_PER_PROD / 1_000_000);
    println!();

    for &batch in BATCH_SIZES {
        let ring_slots = MAX_ITEMS_PER_LANE / batch;
        let footprint_kib = ring_slots * batch * 8 / 1024;
        println!(
            "── batch/{batch}  (ring_slots={ring_slots}, {footprint_kib} KiB/lane) ────────────────────"
        );
        header();

        macro_rules! run {
            ($b:literal, $n:literal) => {{
                for &np in PROD_COUNTS {
                    let lb_name = format!("lanebag/batch/{}/{}", $b, np);
                    let (t, tot) = lanebag_bench_cap::<$b>(np, ring_slots);
                    print_row(&lb_name, t, tot);

                    let lbs_name = format!("lb_static/batch/{}/{}", $b, np);
                    let (t, tot) = lanebag_static_bench_cap::<$b, $n>(np);
                    print_row(&lbs_name, t, tot);
                }
            }};
        }

        match batch {
            1  => run!(1, 65537),
            8  => run!(8, 8193),
            16 => run!(16, 4097),
            32 => run!(32, 2049),
            _  => unreachable!(),
        }

        println!();
    }
}
