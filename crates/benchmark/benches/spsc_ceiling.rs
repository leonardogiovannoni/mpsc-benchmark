//! spsc_ceiling — SPSC throughput ceiling benchmark.
//!
//! Measures the maximum throughput a single producer → single consumer lane can
//! sustain, across the same batch sizes used in the MPSC benchmarks.
//!
//! **Purpose**: establish the per-lane throughput ceiling so that MPSC results
//! can be compared against it.  When MPSC throughput at P producers approaches
//! P × (SPSC ceiling), the consumer scan is not the bottleneck.  When it falls
//! well below, consumer-side work or synchronisation is limiting.
//!
//! Implementations:
//!   - **lanebag**: the same ring used inside the MPSC benchmarks (one producer
//!     via `channel`, structurally an SPSC on the steady-state path).
//!   - **rtrb**: a state-of-the-art lock-free SPSC ring buffer with cache-line
//!     padding, used as an independent reference baseline.
//!
//! Run:
//! ```
//! cargo bench -p mpsc-benchmark --bench spsc_ceiling
//! ```

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use std::hint::spin_loop;
use std::thread;

use mpsc_benchmark::{ITEMS_PER_PROD, LANE_CAP, black_box_reg};

const WARM_UP_SECS: std::time::Duration = std::time::Duration::from_secs(1);
const MEASURE_SECS: std::time::Duration = std::time::Duration::from_secs(5);
const SAMPLES: usize = 40;

// ── lanebag SPSC ──────────────────────────────────────────────────────────────

fn spsc_lanebag<const BATCH: usize>(c: &mut Criterion, group_name: &str) {
    let total_scalars = (ITEMS_PER_PROD / BATCH as u64) * BATCH as u64;

    let mut group = c.benchmark_group(group_name);
    group.throughput(Throughput::Elements(total_scalars));
    group.warm_up_time(WARM_UP_SECS);
    group.measurement_time(MEASURE_SECS);
    group.sample_size(SAMPLES);

    group.bench_function(BenchmarkId::new("lanebag", BATCH), |b| {
        b.iter(|| {
            use lanebag::mpsc::channel;

            let batches = ITEMS_PER_PROD / BATCH as u64;
            let total = batches * BATCH as u64;

            let (mut consumer, producer) = channel::<[u64; BATCH]>(LANE_CAP);

            let handle = thread::spawn(move || {
                let item = [0u64; BATCH];
                for _ in 0..batches {
                    while !producer.enqueue(item) {
                        spin_loop();
                    }
                }
            });

            let mut consumed = 0u64;
            while consumed < total {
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

            handle.join().unwrap();
        });
    });

    group.finish();
}

// ── rtrb SPSC ─────────────────────────────────────────────────────────────────

fn spsc_rtrb<const BATCH: usize>(c: &mut Criterion, group_name: &str) {
    let total_scalars = (ITEMS_PER_PROD / BATCH as u64) * BATCH as u64;

    let mut group = c.benchmark_group(group_name);
    group.throughput(Throughput::Elements(total_scalars));
    group.warm_up_time(WARM_UP_SECS);
    group.measurement_time(MEASURE_SECS);
    group.sample_size(SAMPLES);

    group.bench_function(BenchmarkId::new("rtrb", BATCH), |b| {
        b.iter(|| {
            let batches = ITEMS_PER_PROD / BATCH as u64;
            let total = batches * BATCH as u64;

            let (mut producer, mut consumer) =
                rtrb::RingBuffer::<[u64; BATCH]>::new(LANE_CAP);

            let handle = thread::spawn(move || {
                let item = [0u64; BATCH];
                for _ in 0..batches {
                    loop {
                        match producer.push(item) {
                            Ok(()) => break,
                            Err(_) => spin_loop(),
                        }
                    }
                }
            });

            let mut consumed = 0u64;
            while consumed < total {
                match consumer.pop() {
                    Ok(item) => {
                        for &v in item.iter() {
                            black_box_reg(v);
                        }
                        consumed += BATCH as u64;
                    }
                    Err(_) => spin_loop(),
                }
            }

            handle.join().unwrap();
        });
    });

    group.finish();
}

// ── Combined groups ───────────────────────────────────────────────────────────

fn bench_scalar(c: &mut Criterion) {
    spsc_lanebag::<1>(c, "spsc/scalar");
    spsc_rtrb::<1>(c,    "spsc/scalar");
}

fn bench_batch8(c: &mut Criterion) {
    spsc_lanebag::<8>(c, "spsc/batch8");
    spsc_rtrb::<8>(c,    "spsc/batch8");
}

fn bench_batch16(c: &mut Criterion) {
    spsc_lanebag::<16>(c, "spsc/batch16");
    spsc_rtrb::<16>(c,    "spsc/batch16");
}

fn bench_batch32(c: &mut Criterion) {
    spsc_lanebag::<32>(c, "spsc/batch32");
    spsc_rtrb::<32>(c,    "spsc/batch32");
}

criterion_group!(
    spsc_benches,
    bench_scalar,
    bench_batch8,
    bench_batch16,
    bench_batch32,
);
criterion_main!(spsc_benches);
