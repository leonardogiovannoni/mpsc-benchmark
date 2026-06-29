//! three_way — non-Criterion standalone bench: qb C++ vs qb-rs vs lanebag vs lanebag-static.
//!
//! lanebag-static uses the same SPSC ring as lanebag but with a static flat slot
//! array (MAX_LANES=1024, scans up to published_lanes high-water mark).  It is the
//! controlled registry ablation: any throughput difference vs lanebag is due to the
//! registry alone.
//!   - Constants: LANE_CAP, ITEMS_PER_PROD, SAMPLES, WARM_UP
//!   - black_box: `asm volatile("" :: "r"(v) : "memory")`
//!   - Timing scope: producer-spawn → consumer-drain (join after clock stops)
//!   - Batch sizes: {1, 8, 32}; producer counts: {1, 4, 8, 11}
//!
//! # Building
//!
//! ## qb-rs thin-LTO (default):
//! ```
//! cargo build --profile bench -p mpsc-benchmark --bin three_way
//! ./target/release/three_way
//! ```
//!
//! ## qb-rs with linker-plugin-LTO (C++ code inlined into Rust):
//! ```
//! CXX=clang++ RUSTFLAGS="-Clinker-plugin-lto -Clink-arg=-fuse-ld=lld" \
//!   cargo build --profile bench-lto -p mpsc-benchmark --bin three_way
//! ./target/bench-lto/three_way
//! ```
//!
//! ## With lanebag thin-arc feature:
//! ```
//! cargo build --profile bench -p mpsc-benchmark --bin three_way \
//!   --features thin-arc
//! ```
//!
//! The C++ column is run via the binary compiled by build.rs (path baked in as
//! QB_BENCH_CPP).  If C++ compilation failed during `cargo build`, the column
//! is skipped and a warning is printed.

#![allow(clippy::cast_precision_loss)]

use mpsc_benchmark::{
    BATCH_SIZES, LANE_CAPS, MAX_ITEMS_PER_LANE, PROD_COUNTS, lanebag_bench_cap,
    lanebag_static_bench_cap, print_header, print_row, qbrs_bench_cap,
};

fn main() {
    let cpp_bin = env!("QB_BENCH_CPP");
    let has_cpp = !cpp_bin.is_empty() && std::path::Path::new(cpp_bin).exists();

    println!();
    println!("mpsc-benchmark — comparison");
    println!(
        "  qb C++          : {}",
        if has_cpp { cpp_bin } else { "(not available)" }
    );
    println!("  qb-rs           : thin-LTO (or plugin-LTO if built with bench-lto profile)");
    println!("  lanebag         : features={}", current_features());
    println!("  lanebag-static  : same ring as lanebag, static slot array (MAX_LANES=1024)");
    println!();

    // ── qb C++ ────────────────────────────────────────────────────────────────
    if has_cpp {
        println!("── qb C++ ──────────────────────────────────────────────────────────────");
        print_header();
        let output = std::process::Command::new(cpp_bin)
            .output()
            .expect("failed to run qb C++ bench");
        print!("{}", String::from_utf8_lossy(&output.stdout));
    }

    // ── qb-rs ────────────────────────────────────────────────────────────────
    println!();
    println!("── qb-rs ───────────────────────────────────────────────────────────────");
    print_header();
    for &batch in BATCH_SIZES {
        run_qbrs_batch(batch);
    }

    // ── lanebag ──────────────────────────────────────────────────────────────
    println!();
    println!(
        "── lanebag ({}) ─────────────────────────────────────────────────────────",
        current_features()
    );
    print_header();
    for &batch in BATCH_SIZES {
        run_lanebag_batch(batch);
    }
    // ── lanebag-static ────────────────────────────────────────────
    println!();
    println!("── lanebag-static (same ring, static registry, MAX_LANES=1024) ─────────");
    print_header();
    for &batch in BATCH_SIZES {
        run_lanebag_static_batch(batch);
    }

    // ── Ring-capacity sweep (lanebag + lb-static, batch/1 and batch/8 only) ──
    println!();
    println!("── Ring-capacity sweep  (PROD_COUNTS fixed, batch/1 and batch/8) ───────");
    println!("   cap      impl                   P    time(ms)  thrpt(Melem/s)");
    println!("{}", "-".repeat(65));
    for &cap in LANE_CAPS {
        for &np in PROD_COUNTS {
            for &batch in &[1usize, 8] {
                macro_rules! run_cap {
                    ($b:literal, $impl:literal, $fn:ident) => {{
                        let (t, tot) = $fn::<$b>(np, cap);
                        let ms = t.as_secs_f64() * 1e3;
                        let tp = tot as f64 / t.as_secs_f64() / 1e6;
                        println!(
                            "  {:>6}  {:<22}  {:>2}  {:>9.3}  {:>14.2}",
                            cap, $impl, np, ms, tp
                        );
                    }};
                }
                macro_rules! run_static_cap {
                    ($b:literal, $n:literal) => {{
                        let (t, tot) = lanebag_static_bench_cap::<$b, $n>(np);
                        let ms = t.as_secs_f64() * 1e3;
                        let tp = tot as f64 / t.as_secs_f64() / 1e6;
                        println!(
                            "  {:>6}  {:<22}  {:>2}  {:>9.3}  {:>14.2}",
                            cap, "lanebag-static", np, ms, tp
                        );
                    }};
                }
                if batch == 1 {
                    run_cap!(1, "lanebag", lanebag_bench_cap);
                    match cap {
                        1024   => run_static_cap!(1, 1025),
                        4096   => run_static_cap!(1, 4097),
                        16384  => run_static_cap!(1, 16385),
                        65536  => run_static_cap!(1, 65537),
                        _      => unreachable!(),
                    }
                } else {
                    run_cap!(8, "lanebag", lanebag_bench_cap);
                    match cap {
                        1024   => run_static_cap!(8, 1025),
                        4096   => run_static_cap!(8, 4097),
                        16384  => run_static_cap!(8, 16385),
                        65536  => run_static_cap!(8, 65537),
                        _      => unreachable!(),
                    }
                }
            }
        }
        println!();
    }
}

fn run_qbrs_batch(batch: usize) {
    for &np in PROD_COUNTS {
        let name = format!("qb_rs/batch/{}/{}", batch, np);
        // CAP = MAX_ITEMS_PER_LANE / BATCH so byte footprint is constant.
        // qb-rs ring cap is a const generic; each batch size needs its own instantiation.
        let (elapsed, total) = match batch {
            1 => qbrs_bench_cap::<1, 65536>(np),
            8 => qbrs_bench_cap::<8, 8192>(np),
            16 => qbrs_bench_cap::<16, 4096>(np),
            32 => qbrs_bench_cap::<32, 2048>(np),
            _ => unreachable!(),
        };
        print_row(&name, elapsed, total);
    }
}

fn run_lanebag_batch(batch: usize) {
    for &np in PROD_COUNTS {
        let name = format!("lanebag/batch/{}/{}", batch, np);
        let cap = MAX_ITEMS_PER_LANE / batch;
        let (elapsed, total) = match batch {
            1 => lanebag_bench_cap::<1>(np, cap),
            8 => lanebag_bench_cap::<8>(np, cap),
            16 => lanebag_bench_cap::<16>(np, cap),
            32 => lanebag_bench_cap::<32>(np, cap),
            _ => unreachable!(),
        };
        print_row(&name, elapsed, total);
    }
}

fn run_lanebag_static_batch(batch: usize) {
    for &np in PROD_COUNTS {
        let name = format!("lanebag_static/batch/{}/{}", batch, np);
        // N = MAX_ITEMS_PER_LANE / BATCH + 1 so the ring footprint matches lanebag.
        let (elapsed, total) = match batch {
            1 => lanebag_static_bench_cap::<1, 65537>(np),
            8 => lanebag_static_bench_cap::<8, 8193>(np),
            16 => lanebag_static_bench_cap::<16, 4097>(np),
            32 => lanebag_static_bench_cap::<32, 2049>(np),
            _ => unreachable!(),
        };
        print_row(&name, elapsed, total);
    }
}

fn current_features() -> &'static str {
    match (cfg!(feature = "thin-arc"), cfg!(feature = "live-ptr")) {
        (true, true) => "thin-arc+live-ptr",
        (true, false) => "thin-arc",
        (false, true) => "live-ptr",
        (false, false) => "default",
    }
}
