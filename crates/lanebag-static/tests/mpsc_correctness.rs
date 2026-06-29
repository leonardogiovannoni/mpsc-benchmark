//! Correctness tests for `lanebag_static::mpsc`.
//!
//! Mirrors the test suite in `lanebag/tests/mpsc_correctness.rs` so that both
//! implementations are held to the same correctness contract.
//!
//! Covers:
//!   - Basic enqueue / dequeue FIFO ordering (single producer)
//!   - Multi-producer message delivery (all items delivered exactly once)
//!   - Ring-full backpressure
//!   - Producer drop / lane retirement
//!   - `consume_all` and `consume_all_slices` count correctness
//!   - `consume_up_to_slices` respects the limit
//!   - `is_empty` and `active_producers` invariants
//!   - Concurrent stress: multiple producers, all items delivered
//!   - QuickCheck properties:
//!       * single-producer FIFO
//!       * multi-producer exact-delivery
//!       * batch enqueue consistency
//!       * consume_up_to limit

use std::collections::HashSet;
use std::hint::spin_loop;
use std::thread;

use lanebag_static::mpsc::channel;

// ── Helpers ───────────────────────────────────────────────────────────────────

fn drain_all<T: Send, const N: usize>(consumer: &mut lanebag_static::mpsc::Consumer<T, N>) -> Vec<T> {
    let mut out = Vec::new();
    consumer.consume_all(|v| out.push(v));
    out
}

fn drain_all_slices<T: Copy + Send, const N: usize>(
    consumer: &mut lanebag_static::mpsc::Consumer<T, N>,
) -> Vec<T> {
    let mut out = Vec::new();
    consumer.consume_all_slices(|s| out.extend_from_slice(s));
    out
}

fn spin_drain<T: Copy + Send>(
    consumer: &lanebag_static::mpsc::Consumer<T>,
    expected: usize,
) -> Vec<T> {
    let mut out = Vec::with_capacity(expected);
    while out.len() < expected {
        consumer.consume_all_slices(|s| out.extend_from_slice(s));
    }
    out
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[test]
fn single_producer_fifo_order() {
    let (consumer, producer) = channel::<u32, 17>();
    for i in 0..8u32 {
        assert!(producer.enqueue(i));
    }
    let got = drain_all(&consumer);
    assert_eq!(got, (0..8u32).collect::<Vec<_>>());
}

#[test]
fn enqueue_fails_when_ring_full() {
    let cap = 4;
    let (consumer, producer) = channel::<u32, 257>();
    let mut sent = 0;
    for i in 0..cap * 2 {
        if producer.enqueue(i as u32) {
            sent += 1;
        } else {
            break;
        }
    }
    assert!(sent <= cap);
    let got = drain_all(&consumer);
    assert_eq!(got.len(), sent);
}

#[test]
fn consume_all_returns_item_count() {
    let (consumer, producer) = channel::<u32, 65>();
    for i in 0..10u32 {
        assert!(producer.enqueue(i));
    }
    let count = consumer.consume_all(|_| {});
    assert_eq!(count, 10);
}

#[test]
fn consume_all_slices_returns_item_count() {
    let (consumer, producer) = channel::<u32, 65>();
    for i in 0..12u32 {
        assert!(producer.enqueue(i));
    }
    let count = consumer.consume_all_slices(|_| {});
    assert_eq!(count, 12);
}

#[test]
fn consume_up_to_slices_respects_limit() {
    let (consumer, producer) = channel::<u32, 65>();
    for i in 0..20u32 {
        assert!(producer.enqueue(i));
    }
    let limit = 7;
    let mut got = Vec::new();
    let count =
        consumer.consume_up_to_slices(limit, |s| got.extend_from_slice(s));
    assert_eq!(count, got.len());
    assert!(count <= limit, "consumed {count} > limit {limit}");
}

#[test]
fn is_empty_reflects_state() {
    let (consumer, producer) = channel::<u32, 17>();
    assert!(consumer.is_empty());
    assert!(producer.enqueue(42));
    assert!(!consumer.is_empty());
    consumer.consume_all(|_| {});
    assert!(consumer.is_empty());
}

#[test]
fn active_producers_tracks_lanes() {
    let (consumer, producer) = channel::<u32, 17>();
    assert!(producer.enqueue(0));
    consumer.consume_all(|_| {});
    assert!(consumer.active_producers() >= 1);
}

#[test]
fn producer_drop_lane_retires_gracefully() {
    let (consumer, producer) = channel::<u32, 65>();
    producer.enqueue(99);
    drop(producer);
    let mut got = Vec::new();
    for _ in 0..10 {
        consumer.consume_all(|v| got.push(v));
        if !got.is_empty() {
            break;
        }
    }
    assert_eq!(got, vec![99]);
}

#[test]
fn dequeue_single_item() {
    let (consumer, producer) = channel::<u32, 17>();
    assert_eq!(consumer.dequeue(), None);
    producer.enqueue(7);
    assert_eq!(consumer.dequeue(), Some(7));
    assert_eq!(consumer.dequeue(), None);
}

// ── Concurrent stress tests ───────────────────────────────────────────────────

#[test]
fn concurrent_multi_producer_exact_delivery() {
    const N_PRODS: usize = 4;
    const ITEMS: u64 = 10_000;

    let (consumer, producer) = channel::<u64, 513>();

    let handles: Vec<_> = (0..N_PRODS)
        .map(|p| {
            let prod = producer.clone();
            thread::spawn(move || {
                for i in 0..ITEMS {
                    let val = (p as u64) * ITEMS + i;
                    while !prod.enqueue(val) {
                        spin_loop();
                    }
                }
            })
        })
        .collect();

    let expected_total = (N_PRODS as u64) * ITEMS;
    let got = spin_drain(&consumer, expected_total as usize);

    for h in handles {
        h.join().unwrap();
    }

    assert_eq!(got.len(), expected_total as usize);
    let unique: HashSet<u64> = got.into_iter().collect();
    assert_eq!(unique.len(), expected_total as usize);
}

#[test]
fn concurrent_per_producer_fifo() {
    const N_PRODS: usize = 3;
    const ITEMS: u32 = 1000;

    let (consumer, producer) = channel::<(usize, u32), 257>();

    let handles: Vec<_> = (0..N_PRODS)
        .map(|p| {
            let prod = producer.clone();
            thread::spawn(move || {
                for i in 0..ITEMS {
                    while !prod.enqueue((p, i)) {
                        spin_loop();
                    }
                }
            })
        })
        .collect();

    let total = N_PRODS * ITEMS as usize;
    let got = spin_drain(&consumer, total);

    for h in handles {
        h.join().unwrap();
    }

    let mut last: std::collections::HashMap<usize, u32> =
        std::collections::HashMap::new();
    for (prod_id, seq) in &got {
        if let Some(&prev) = last.get(prod_id) {
            assert!(
                seq > &prev,
                "FIFO violation: producer {prod_id} sent {seq} after {prev}"
            );
        }
        last.insert(*prod_id, *seq);
    }
}

#[test]
fn concurrent_consume_all_slices_exact_count() {
    const N_PRODS: usize = 2;
    const ITEMS: u64 = 5_000;

    let (consumer, producer) = channel::<u64, 257>();

    let handles: Vec<_> = (0..N_PRODS)
        .map(|p| {
            let prod = producer.clone();
            thread::spawn(move || {
                for i in 0..ITEMS {
                    while !prod.enqueue(p as u64 * ITEMS + i) {
                        spin_loop();
                    }
                }
            })
        })
        .collect();

    let total = N_PRODS as u64 * ITEMS;
    let mut received = 0u64;
    while received < total {
        received += consumer.consume_all_slices(|s| {
            for _ in s {}
        }) as u64;
    }
    assert_eq!(received, total);

    for h in handles {
        h.join().unwrap();
    }
}

// ── QuickCheck properties ─────────────────────────────────────────────────────

#[cfg(test)]
mod quickcheck_props {
    use super::*;
    use quickcheck::quickcheck;

    fn prop_single_producer_fifo(items: Vec<u32>) -> bool {
        let cap = items.len().max(1) + 1;
        let (consumer, producer) = channel::<u32, 257>();
        for &v in &items {
            if !producer.enqueue(v) {
                return false;
            }
        }
        let mut got = Vec::with_capacity(items.len());
        for _ in 0..items.len() {
            match consumer.dequeue() {
                Some(v) => got.push(v),
                None => return false,
            }
        }
        got == items
    }

    fn prop_consume_all_preserves_order(items: Vec<i32>) -> bool {
        if items.is_empty() {
            return true;
        }
        let cap = items.len() + 1;
        let (consumer, producer) = channel::<i32, 257>();
        for &v in &items {
            producer.enqueue(v);
        }
        let mut got = Vec::new();
        consumer.consume_all(|v| got.push(v));
        got == items
    }

    fn prop_consume_all_slices_exact(items: Vec<u64>) -> bool {
        if items.is_empty() {
            return true;
        }
        let cap = items.len() + 1;
        let (consumer, producer) = channel::<u64, 257>();
        for &v in &items {
            producer.enqueue(v);
        }
        let mut got = Vec::new();
        consumer.consume_all_slices(|s| got.extend_from_slice(s));
        got == items
    }

    fn prop_consume_up_to_respects_limit(items: Vec<u32>, limit: usize) -> bool {
        let limit = limit % 64 + 1;
        let cap = items.len().max(1) + 1;
        let (consumer, producer) = channel::<u32, 257>();
        for &v in &items {
            producer.enqueue(v);
        }
        let count = consumer.consume_up_to_slices(limit, |_| {});
        count <= limit
    }

    fn prop_multi_producer_no_loss(n_prods: u8, items_each: u8) -> bool {
        let n_prods = (n_prods % 6 + 1) as usize;
        let items_each = (items_each % 30 + 1) as usize;

        let cap = items_each * 2 + 1;
        let (consumer, producer) = channel::<u64, 257>();

        let handles: Vec<_> = (0..n_prods)
            .map(|p| {
                let prod = producer.clone();
                thread::spawn(move || {
                    for i in 0..items_each {
                        let val = (p as u64) * 10_000 + i as u64;
                        while !prod.enqueue(val) {
                            spin_loop();
                        }
                    }
                })
            })
            .collect();

        let total = n_prods * items_each;
        let got = spin_drain(&consumer, total);
        for h in handles {
            h.join().unwrap();
        }

        if got.len() != total {
            return false;
        }
        let unique: HashSet<u64> = got.into_iter().collect();
        unique.len() == total
    }

    #[test]
    fn qc_single_producer_fifo() {
        quickcheck(prop_single_producer_fifo as fn(Vec<u32>) -> bool);
    }

    #[test]
    fn qc_consume_all_preserves_order() {
        quickcheck(prop_consume_all_preserves_order as fn(Vec<i32>) -> bool);
    }

    #[test]
    fn qc_consume_all_slices_exact() {
        quickcheck(prop_consume_all_slices_exact as fn(Vec<u64>) -> bool);
    }

    #[test]
    fn qc_consume_up_to_respects_limit() {
        quickcheck(
            prop_consume_up_to_respects_limit as fn(Vec<u32>, usize) -> bool,
        );
    }

    #[test]
    fn qc_multi_producer_no_loss() {
        quickcheck(prop_multi_producer_no_loss as fn(u8, u8) -> bool);
    }
}
