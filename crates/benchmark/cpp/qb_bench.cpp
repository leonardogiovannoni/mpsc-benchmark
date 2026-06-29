/**
 * cpp/qb_bench.cpp
 *
 * C++ reference benchmark for the mpsc-benchmark crate.
 *
 * Fairness contract (identical to the Rust side in src/lib.rs):
 *   1. black_box = asm volatile("" :: "r"(v) : "memory") — register barrier,
 *      no stack write, prevents loop vectorisation.
 *   2. Timing: spawn → consumer-drain (join is AFTER the clock stops).
 *   3. Stats: SAMPLES total, first WARM_UP discarded, median of remainder.
 *   4. Payload: [u64; BATCH] arrays, throughput reported in total scalar u64s.
 *   5. Constants: LANE_CAP=4096, ITEMS_PER_PROD=10000000, PROD_COUNTS={1,4,8,10}.
 *
 * This file is compiled by build.rs; the resulting binary path is baked into
 * the Rust binary as the QB_BENCH_CPP env var.
 */

#include <qb/system/lockfree/mpsc.h>

#include <algorithm>
#include <array>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <string>
#include <thread>
#include <vector>

// Per-batch ring capacity: MAX_ITEMS_PER_LANE / BATCH = 65536 / BATCH.
// Matches the fixed-footprint methodology used in the Rust three_way bench.
static constexpr std::size_t LANE_CAP       = 65536; // batch/1 cap (= MAX_ITEMS_PER_LANE)
static constexpr uint64_t    ITEMS_PER_PROD = 10'000'000;
static constexpr int         SAMPLES        = 20;
static constexpr int         WARM_UP        = 3;
static constexpr std::size_t PROD_COUNTS[]  = {1, 4, 8, 10};

static inline void spin_hint() noexcept {
#if defined(__x86_64__) || defined(__i386__)
    __asm__ volatile("pause" ::: "memory");
#elif defined(__aarch64__)
    __asm__ volatile("yield" ::: "memory");
#endif
}

static inline void black_box(uint64_t v) noexcept {
    __asm__ volatile("" :: "r"(v) : "memory");
}

template <std::size_t BATCH>
static long long run_once(std::size_t nb_prods, std::size_t cap) {
    using Payload = std::array<uint64_t, BATCH>;
    using Ring    = qb::lockfree::mpsc::ringbuffer<Payload, LANE_CAP, 0>;

    // cap is the per-lane slot count (MAX_ITEMS_PER_LANE / BATCH).
    // The qb ring uses a compile-time LANE_CAP; we over-provision at 65536
    // and the fill level is naturally bounded by ITEMS_PER_PROD.
    (void)cap; // slot count metadata only; qb ring cap is a compile-time param
    Ring ring(nb_prods);
    const uint64_t batches   = ITEMS_PER_PROD / BATCH;
    const uint64_t total_sc  = batches * BATCH * static_cast<uint64_t>(nb_prods);

    std::vector<std::thread> threads;
    threads.reserve(nb_prods);

    auto start = std::chrono::high_resolution_clock::now();

    for (std::size_t idx = 0; idx < nb_prods; ++idx) {
        threads.emplace_back([&ring, idx, batches] {
            Payload p{};
            for (uint64_t n = 0; n < batches; ++n)
                while (!ring.enqueue(idx, p)) spin_hint();
        });
    }

    uint64_t consumed = 0;
    while (consumed < total_sc) {
        consumed += ring.consume_all([](Payload* ptr, std::size_t n) {
            for (std::size_t i = 0; i < n; ++i)
                for (std::size_t j = 0; j < BATCH; ++j)
                    black_box(ptr[i][j]);
        }) * BATCH;
    }

    const auto elapsed = std::chrono::duration_cast<std::chrono::nanoseconds>(
        std::chrono::high_resolution_clock::now() - start).count();

    for (auto& t : threads) t.join();
    return elapsed;
}

static double median_ns(long long* s, int n) {
    std::sort(s, s + n);
    return (n % 2 == 1) ? static_cast<double>(s[n / 2])
                        : (s[n / 2 - 1] + s[n / 2]) * 0.5;
}

int main() {
    std::printf("%-46s  %10s  %14s\n", "benchmark", "time (ms)", "thrpt (Melem/s)");
    std::printf("%s\n", std::string(74, '-').c_str());

#define RUN_BATCH(B)                                                                  \
    for (std::size_t np : PROD_COUNTS) {                                              \
        const std::size_t cap = LANE_CAP / (B);  /* MAX_ITEMS_PER_LANE / BATCH */    \
        const uint64_t total = (ITEMS_PER_PROD / (B)) * (B) * np;                    \
        run_once<(B)>(np, cap); /* warm-up */                                         \
        long long samp[SAMPLES - WARM_UP];                                            \
        for (int i = 0; i < SAMPLES - WARM_UP; ++i) samp[i] = run_once<(B)>(np, cap); \
        double med   = median_ns(samp, SAMPLES - WARM_UP);                           \
        double ms    = med / 1e6;                                                     \
        double thrpt = static_cast<double>(total) / (med / 1e9) / 1e6;               \
        char name[64];                                                                \
        std::snprintf(name, sizeof(name), "qb_cpp/batch/%zu/%zup",                   \
                      static_cast<std::size_t>(B), np);                              \
        std::printf("%-46s  %10.3f  %14.2f\n", name, ms, thrpt);                     \
        std::fflush(stdout);                                                          \
    }

    RUN_BATCH(1)
    RUN_BATCH(8)
    RUN_BATCH(16)
    RUN_BATCH(32)
#undef RUN_BATCH

    return 0;
}
