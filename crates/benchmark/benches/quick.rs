//! Quick Criterion bench — 20 samples, scalar + batch/8, producers {1, 4}.
//!
//! Run in ~2 minutes for fast feedback during development.
//!
//! ```
//! # default (live-ptr)
//! cargo bench -p mpsc-benchmark --bench quick
//!
//! # with thin-arc
//! cargo bench -p mpsc-benchmark --bench quick --features thin-arc
//! ```

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use std::hint::spin_loop;
use std::thread;
use std::time::Duration;

use mpsc_benchmark::{ITEMS_PER_PROD, LANE_CAP, PROD_COUNTS, black_box_reg};

fn lb_scalar(np: usize) {
    use lanebag::mpsc::channel;
    let total = ITEMS_PER_PROD * np as u64;
    let (mut consumer, producer) = channel::<u64>(LANE_CAP);
    let handles: Vec<_> = (0..np).map(|_| {
        let p = producer.clone();
        thread::spawn(move || {
            for i in 0..ITEMS_PER_PROD { while !p.enqueue(i) { spin_loop(); } }
        })
    }).collect();
    let mut got = 0u64;
    while got < total {
        let n = consumer.consume_all_slices(|s| { for &v in s { black_box_reg(v); } }) as u64;
        if n == 0 { spin_loop(); } else { got += n; }
    }
    for h in handles { h.join().unwrap(); }
}

fn qb_scalar(np: usize) {
    use qb_rs::mpsc::channel_with_producers;
    let total = ITEMS_PER_PROD * np as u64;
    let (mut consumer, producers) = channel_with_producers::<u64, LANE_CAP>(np);
    let handles: Vec<_> = producers.into_iter().map(|prod| {
        thread::spawn(move || {
            for i in 0..ITEMS_PER_PROD { while !prod.enqueue(i) { spin_loop(); } }
        })
    }).collect();
    let mut got = 0u64;
    while got < total {
        let n = consumer.consume_all_slices(|s| { for &v in s { black_box_reg(v); } }) as u64;
        if n == 0 { spin_loop(); } else { got += n; }
    }
    for h in handles { h.join().unwrap(); }
}

fn lb_batch8(np: usize) {
    use lanebag::mpsc::channel;
    let batches = ITEMS_PER_PROD / 8;
    let total   = batches * 8 * np as u64;
    let (mut consumer, producer) = channel::<[u64; 8]>(LANE_CAP);
    let handles: Vec<_> = (0..np).map(|_| {
        let p = producer.clone();
        thread::spawn(move || {
            let item = [0u64; 8];
            for _ in 0..batches { while !p.enqueue(item) { spin_loop(); } }
        })
    }).collect();
    let mut got = 0u64;
    while got < total {
        let n = consumer.consume_all_slices(|items| {
            for item in items { for &v in item { black_box_reg(v); } }
        }) as u64;
        if n == 0 { spin_loop(); } else { got += n * 8; }
    }
    for h in handles { h.join().unwrap(); }
}

fn qb_batch8(np: usize) {
    use qb_rs::mpsc::channel_with_producers;
    let batches = ITEMS_PER_PROD / 8;
    let total   = batches * 8 * np as u64;
    let (mut consumer, producers) = channel_with_producers::<[u64; 8], LANE_CAP>(np);
    let handles: Vec<_> = producers.into_iter().map(|prod| {
        thread::spawn(move || {
            let item = [0u64; 8];
            for _ in 0..batches { while !prod.enqueue(item) { spin_loop(); } }
        })
    }).collect();
    let mut got = 0u64;
    while got < total {
        let n = consumer.consume_all_slices(|items| {
            for item in items { for &v in item { black_box_reg(v); } }
        }) as u64;
        if n == 0 { spin_loop(); } else { got += n * 8; }
    }
    for h in handles { h.join().unwrap(); }
}

fn quick_scalar(c: &mut Criterion) {
    let mut g = c.benchmark_group("quick/scalar");
    g.sample_size(20);
    g.warm_up_time(Duration::from_millis(500));
    g.measurement_time(Duration::from_millis(1500));
    for &np in PROD_COUNTS {
        g.throughput(Throughput::Elements(ITEMS_PER_PROD * np as u64));
        g.bench_with_input(BenchmarkId::new("lanebag", np), &np, |b, &np| b.iter(|| lb_scalar(np)));
        g.bench_with_input(BenchmarkId::new("qb_rs",   np), &np, |b, &np| b.iter(|| qb_scalar(np)));
    }
    g.finish();
}

fn quick_batch8(c: &mut Criterion) {
    let mut g = c.benchmark_group("quick/batch8");
    g.sample_size(20);
    g.warm_up_time(Duration::from_millis(500));
    g.measurement_time(Duration::from_millis(1500));
    for &np in PROD_COUNTS {
        g.throughput(Throughput::Elements(ITEMS_PER_PROD * np as u64));
        g.bench_with_input(BenchmarkId::new("lanebag", np), &np, |b, &np| b.iter(|| lb_batch8(np)));
        g.bench_with_input(BenchmarkId::new("qb_rs",   np), &np, |b, &np| b.iter(|| qb_batch8(np)));
    }
    g.finish();
}

criterion_group!(benches, quick_scalar, quick_batch8);
criterion_main!(benches);
