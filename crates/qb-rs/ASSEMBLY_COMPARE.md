# qb C++ vs qb-rs Assembly Comparison

This is a small, focused setup for checking whether raw qb C++ and `qb-rs` produce roughly equivalent hot-path assembly.

## Programs

- Raw C++: `benches/qb_asm_compare.cpp`
- Rust wrapper: `qb-rs/src/bin/asm_qb_rs.rs`

Both programs exercise the same fixed-capacity, single-producer MPSC queue shape:

- `T = u64`
- `LANE_CAP = 4096`
- producer index is passed as runtime data
- `enqueue_one_1024`
- `enqueue_batch16_256`
- `consume_all_blackbox`

Both programs should print:

```text
1024 1024 256 4096
```

## Build

```bash
CXX=clang++ bash benches/build_asm_compare.sh
cargo build --release -p qb-rs --bin asm_qb_rs
```

## Run

```bash
./target/qb_asm_compare
./target/release/asm_qb_rs
```

## Inspect

Raw qb C++:

```bash
objdump -d -C --no-show-raw-insn --disassemble=qb_cpp_enqueue_one_1024 target/qb_asm_compare
objdump -d -C --no-show-raw-insn --disassemble=qb_cpp_enqueue_batch16_256 target/qb_asm_compare
objdump -d -C --no-show-raw-insn --disassemble=qb_cpp_consume_all_blackbox target/qb_asm_compare
```

`qb-rs`:

```bash
objdump -d -C --no-show-raw-insn --disassemble=qbrs_enqueue_one_1024 target/release/asm_qb_rs
objdump -d -C --no-show-raw-insn --disassemble=qbrs_enqueue_batch16_256 target/release/asm_qb_rs
objdump -d -C --no-show-raw-insn --disassemble=qbrs_consume_all_blackbox target/release/asm_qb_rs
```

## Current Findings

The generated hot path is very similar.

Single-item enqueue in both versions contains the same core pieces:

- producer lane offset: `imul $0x8090, ...`
- wrap arithmetic with BMI2: `mulx`
- same queue constants: `0x1000`, `0x1001`
- slot write and tail update
- `pause` on full queue

Batch enqueue in both versions contains the same core pieces:

- producer lane offset: `imul $0x8090, ...`
- available-space check against `0x10`
- split-copy wraparound path through `memcpy`
- contiguous fast path with two `vmovups` loads and stores for the 16 `u64` values
- tail update

Consume-all in both versions contains the same core pieces:

- producer loop over `_nb_producer`
- same wrap constants and tail/head update
- scalar loads from each consumed slot before the asm sink

Small remaining differences are expected:

- register allocation differs
- Rust binary may have LTO argument promotion around the exported comparison symbols
- Rust goes through the `Producer`/`Consumer` wrapper object shape before LTO simplifies it
- symbol visibility differs in the final executable

The important part is that the qb ringbuffer operations themselves are inlined and structurally match the raw C++ code.
