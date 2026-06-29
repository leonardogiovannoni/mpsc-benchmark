use std::env;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use lanebag::mpsc::channel;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print_usage(&args[0]);
        return;
    }

    let default_workers = thread::available_parallelism()
        .map(|n| n.get().saturating_sub(1).max(1))
        .unwrap_or(4);
    let workers = parse_arg(&args, 1, default_workers, "worker count");
    let lane_capacity = parse_arg(&args, 2, 1, "lane capacity");
    let report_seconds = parse_arg(&args, 3, 1, "report seconds");

    let (mut consumer, producer) = channel::<()>(lane_capacity);
    let registrations = Arc::new(AtomicU64::new(0));
    let enqueue_failures = Arc::new(AtomicU64::new(0));
    let start_gate = Arc::new(Barrier::new(workers + 1));

    // The consumer owns the initial PinnedSlice and never calls a consumer API.
    // This keeps the epoch guard active while producer threads publish new
    // CowVec backing arrays through repeated lane allocation.
    let _consumer_thread = thread::spawn(move || {
        let _consumer = consumer;
        loop {
            thread::sleep(Duration::from_secs(3600));
        }
    });

    let mut _worker_threads = Vec::with_capacity(workers);
    for _ in 0..workers {
        let seed = producer.clone();
        let registrations = Arc::clone(&registrations);
        let enqueue_failures = Arc::clone(&enqueue_failures);
        let start_gate = Arc::clone(&start_gate);

        _worker_threads.push(thread::spawn(move || {
            start_gate.wait();
            let mut local_registrations = 0u64;

            loop {
                {
                    let temporary = seed.clone();
                    if temporary.enqueue(()) {
                        local_registrations += 1;
                    } else {
                        enqueue_failures.fetch_add(1, Ordering::Relaxed);
                    }
                }

                if local_registrations >= 1024 {
                    registrations.fetch_add(local_registrations, Ordering::Relaxed);
                    local_registrations = 0;
                }
            }
        }));
    }
    drop(producer);

    println!(
        "pid={} workers={} lane_capacity={} report_every={}s",
        process::id(),
        workers,
        lane_capacity,
        report_seconds
    );
    println!(
        "each loop: clone producer -> enqueue () to allocate a lane -> drop clone to retire it"
    );
    println!("consumer thread owns the Consumer and sleeps forever");

    start_gate.wait();

    let started = Instant::now();
    let report_interval = Duration::from_secs(report_seconds as u64);
    let mut last_report_at = Instant::now();
    let mut last_registrations = 0u64;

    loop {
        thread::sleep(report_interval);

        let now = Instant::now();
        let total = registrations.load(Ordering::Relaxed);
        let failures = enqueue_failures.load(Ordering::Relaxed);
        let delta = total.saturating_sub(last_registrations);
        let seconds = now.duration_since(last_report_at).as_secs_f64();
        let rate = if seconds > 0.0 {
            delta as f64 / seconds
        } else {
            0.0
        };
        let rss = rss_mib()
            .map(|mib| format!("{mib:.1} MiB"))
            .unwrap_or_else(|| "unknown".to_string());

        println!(
            "elapsed={:.1}s registrations={} rate={:.0}/s enqueue_failures={} rss={}",
            started.elapsed().as_secs_f64(),
            total,
            rate,
            failures,
            rss
        );

        last_report_at = now;
        last_registrations = total;
    }
}

fn parse_arg(args: &[String], index: usize, default: usize, name: &str) -> usize {
    match args.get(index) {
        Some(value) => {
            let parsed = value
                .parse::<usize>()
                .unwrap_or_else(|_| panic!("{name} must be a positive integer"));
            assert!(parsed >= 1, "{name} must be at least 1");
            parsed
        }
        None => default,
    }
}

fn print_usage(program: &str) {
    println!("usage: {program} [workers] [lane_capacity] [report_seconds]");
    println!("defaults: workers=available_parallelism-1 lane_capacity=1 report_seconds=1");
}

fn rss_mib() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("VmRSS:") else {
            continue;
        };
        let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        return Some(kb as f64 / 1024.0);
    }
    None
}
