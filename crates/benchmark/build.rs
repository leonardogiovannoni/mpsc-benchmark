//! build.rs — compile the C++ fair-comparison binary used by three_way.rs
//!
//! Builds `qb_bench_cpp` (a standalone executable written in C++ that performs
//! the same benchmark as the Rust `three_way` binary) so that both can be run
//! and compared in a single invocation of `cargo run --bin three_way`.
//!
//! The binary is placed at `$OUT_DIR/qb_bench_cpp` and its path is passed to
//! the Rust binary via the `QB_BENCH_CPP` environment variable at compile time.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest.parent().unwrap().parent().unwrap();
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let qb_include = repo_root.join("qb").join("include");
    let cpp_src = manifest.join("cpp").join("qb_bench.cpp");
    let cpp_out = out_dir.join("qb_bench_cpp");

    // Emit the output path as a compile-time env var for the Rust binary.
    println!("cargo:rustc-env=QB_BENCH_CPP={}", cpp_out.display());

    // Rebuild when the C++ source or the qb headers change.
    println!("cargo:rerun-if-changed=cpp/qb_bench.cpp");
    println!("cargo:rerun-if-changed={}", qb_include.display());

    // If there is no C++ source yet (header-only installations), skip silently.
    if !cpp_src.exists() {
        println!("cargo:warning=cpp/qb_bench.cpp not found — C++ bench will be skipped");
        // Write a dummy path so the env var is always defined.
        println!("cargo:rustc-env=QB_BENCH_CPP=");
        return;
    }

    let cxx = env::var("CXX").unwrap_or_else(|_| "clang++".into());

    let status = Command::new(&cxx)
        .args([
            "-O3",
            "-std=c++20",
            "-march=native",
            "-fno-rtti",
            "-pthread",
            "-I",
            qb_include.to_str().unwrap(),
            cpp_src.to_str().unwrap(),
            "-o",
            cpp_out.to_str().unwrap(),
        ])
        .status()
        .expect("failed to run C++ compiler");

    if !status.success() {
        println!(
            "cargo:warning=C++ compilation failed — three_way will skip the C++ column"
        );
        // Overwrite with empty path so the runtime skip logic triggers.
        println!("cargo:rustc-env=QB_BENCH_CPP=");
    }
}
