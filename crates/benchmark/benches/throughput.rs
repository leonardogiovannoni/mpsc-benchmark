//! Criterion throughput benchmark: qb-rs vs lanebag.
//!
//! Groups: `scalar`, `batch8`, `batch16`, `batch32`
//! Producer counts: 1, 2, 4, 8, 16
//! Implementations: lanebag (all active features), qb-rs
//!
//! Run:
//! ```
//! # thin-LTO (default)
//! cargo bench -p mpsc-benchmark --bench throughput
//!
//! # with thin-arc feature
//! cargo bench -p mpsc-benchmark --bench throughput --features thin-arc
//!
//! # with plugin-LTO for qb-rs
//! CXX=clang++ RUSTFLAGS="-Clinker-plugin-lto -Clink-arg=-fuse-ld=lld" \
//!   cargo bench --profile bench-lto -p mpsc-benchmark --bench throughput
//! ```

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use std::hint::spin_loop;
use std::thread;
use std::time::Duration;

use mpsc_benchmark::{ITEMS_PER_PROD, LANE_CAP, PROD_COUNTS, black_box_reg};

fn lanebag_iter<const BATCH: usize>(nb_prods: usize) {
    use lanebag::mpsc::channel;
    let batches = ITEMS_PER_PROD / BATCH as u64;
    let total   = batches * BATCH as u64 * nb_prods as u64;
    let (mut consumer, producer) = channel::<[u64; BATCH]>(LANE_CAP);
    let handles: Vec<_> = (0..nb_prods).map(|_| {
        let p = producer.clone();
        thread::spawn(move || {
            let item = [0u64; BATCH];
            for _ in 0..batches { while !p.enqueue(item) { spin_loop(); } }
        })
    }).collect();
    let mut got = 0u64;
    while got < total {
        let n = consumer.consume_all_slices(|items| {
            for item in items { for &v in item { black_box_reg(v); } }
        }) as u64;
        if n == 0 { spin_loop(); } else { got += n * BATCH as u64; }
    }
    for h in handles { h.join().unwrap(); }
}

// ── qb-rs helpers ─────────────────────────────────────────────────────────────

fn qbrs_iter<const BATCH: usize>(nb_prods: usize) {
    use qb_rs::mpsc::channel_with_producers;
    let batches = ITEMS_PER_PROD / BATCH as u64;
    let total   = batches * BATCH as u64 * nb_prods as u64;
    let (mut consumer, producers) = channel_with_producers::<[u64; BATCH], LANE_CAP>(nb_prods);
    let handles: Vec<_> = producers.into_iter().map(|prod| {
        thread::spawn(move || {
            let item = [0u64; BATCH];
            for _ in 0..batches { while !prod.enqueue(item) { spin_loop(); } }
        })
    }).collect();
    let mut got = 0u64;
    while got < total {
        let n = consumer.consume_all_slices(|items| {
            for item in items { for &v in item { black_box_reg(v); } }
        }) as u64;
        if n == 0 { spin_loop(); } else { got += n * BATCH as u64; }
    }
    for h in handles { h.join().unwrap(); }
}

// ── bench groups ─────────────────────────────────────────────────────────────

fn bench_scalar(c: &mut Criterion) {
    let mut g = c.benchmark_group("scalar");
    g.warm_up_time(Duration::from_millis(500));
    g.measurement_time(Duration::from_secs(3));
    g.sample_size(20);

    for &np in PROD_COUNTS {
        let total = ITEMS_PER_PROD * np as u64;
        g.throughput(Throughput::Elements(total));

        g.bench_with_input(BenchmarkId::new("lanebag", np), &np, |b, &np| {
            b.iter(|| lanebag_iter::<1>(np));
        });
        g.bench_with_input(BenchmarkId::new("qb_rs", np), &np, |b, &np| {
            b.iter(|| qbrs_iter::<1>(np));
        });
    }
    g.finish();
}

fn bench_batch8(c: &mut Criterion) {
    let mut g = c.benchmark_group("batch8");
    g.warm_up_time(Duration::from_millis(500));
    g.measurement_time(Duration::from_secs(3));
    g.sample_size(20);

    for &np in PROD_COUNTS {
        let total = ITEMS_PER_PROD * np as u64;
        g.throughput(Throughput::Elements(total));

        g.bench_with_input(BenchmarkId::new("lanebag", np), &np, |b, &np| {
            b.iter(|| lanebag_iter::<8>(np));
        });
        g.bench_with_input(BenchmarkId::new("qb_rs", np), &np, |b, &np| {
            b.iter(|| qbrs_iter::<8>(np));
        });
    }
    g.finish();
}

fn bench_batch16(c: &mut Criterion) {
    let mut g = c.benchmark_group("batch16");
    g.warm_up_time(Duration::from_millis(500));
    g.measurement_time(Duration::from_secs(3));
    g.sample_size(20);

    for &np in PROD_COUNTS {
        let total = ITEMS_PER_PROD * np as u64;
        g.throughput(Throughput::Elements(total));

        g.bench_with_input(BenchmarkId::new("lanebag", np), &np, |b, &np| {
            b.iter(|| lanebag_iter::<16>(np));
        });
        g.bench_with_input(BenchmarkId::new("qb_rs", np), &np, |b, &np| {
            b.iter(|| qbrs_iter::<16>(np));
        });
    }
    g.finish();
}

fn bench_batch32(c: &mut Criterion) {
    let mut g = c.benchmark_group("batch32");
    g.warm_up_time(Duration::from_millis(500));
    g.measurement_time(Duration::from_secs(3));
    g.sample_size(20);

    for &np in PROD_COUNTS {
        let total = ITEMS_PER_PROD * np as u64;
        g.throughput(Throughput::Elements(total));

        g.bench_with_input(BenchmarkId::new("lanebag", np), &np, |b, &np| {
            b.iter(|| lanebag_iter::<32>(np));
        });
        g.bench_with_input(BenchmarkId::new("qb_rs", np), &np, |b, &np| {
            b.iter(|| qbrs_iter::<32>(np));
        });
    }
    g.finish();
}

criterion_group!(benches, bench_scalar, bench_batch8, bench_batch16, bench_batch32);
criterion_main!(benches);
