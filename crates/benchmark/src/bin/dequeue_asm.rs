use lanebag::mpsc::{Consumer, channel};

#[unsafe(no_mangle)]
#[inline(never)]
pub extern "C" fn lanebag_dequeue_probe(consumer: &mut Consumer<u64>) -> u64 {
    consumer.dequeue().unwrap_or(u64::MAX)
}

fn main() {
    let (mut consumer, producer) = channel::<u64>(1024);
    while !producer.enqueue(42) {
        std::hint::spin_loop();
    }
    std::hint::black_box(lanebag_dequeue_probe(&mut consumer));
}
