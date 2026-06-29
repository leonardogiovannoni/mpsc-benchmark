use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const CAPACITIES: &[usize] = &[
    16, 32, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16_384, 32_768, 65_536, 131_072, 262_144,
    524_288,
];
const SIZES: &[usize] = &[1, 2, 4, 8, 16, 32, 64, 128, 256];
const SLOT_ALIGN: usize = 8;

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let include_dir = qb_include_dir(&manifest_dir);

    let cpp_path = out_dir.join("qb_rs_bridge.cpp");
    let ffi_path = out_dir.join("ffi.rs");

    fs::write(&cpp_path, generate_cpp()).unwrap();
    fs::write(&ffi_path, generate_rust_ffi()).unwrap();

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=QB_INCLUDE_DIR");
    println!("cargo:rerun-if-changed={}", include_dir.display());

    if env::var_os("CARGO_FEATURE_CXX_LTO").is_some() {
        // Cross-language LTO pipeline:
        // 1. Compile C++ to LLVM bitcode (may be older LLVM version from system clang)
        // 2. Upgrade bitcode to current LLVM version using rustup's opt tool
        // 3. Package upgraded bitcode into a static archive for Rust fat LTO
        build_with_lto_upgrade(&cpp_path, &include_dir, &out_dir);
    } else {
        let mut build = cc::Build::new();
        build
            .cpp(true)
            .std("c++17")
            .opt_level(3)
            .flag_if_supported("-march=native")
            .flag_if_supported("-Wno-interference-size")
            .include(&include_dir)
            .file(&cpp_path);
        build.compile("qb_rs_bridge");
    }
}

fn build_with_lto_upgrade(cpp_path: &PathBuf, include_dir: &PathBuf, out_dir: &PathBuf) {
    use std::process::Command;

    let cxx = env::var_os("CXX").unwrap_or_else(|| "clang++".into());

    let bc_native_path = out_dir.join("qb_rs_bridge_native.bc");
    let bc_upgraded_path = out_dir.join("qb_rs_bridge.bc");
    let archive_path = out_dir.join("libqb_rs_bridge.a");

    // Step 1: Compile C++ to LLVM bitcode (using system clang, any LLVM version).
    let status = Command::new(&cxx)
        .args([
            "-std=c++17",
            "-O3",
            "-march=native",
            "-Wno-interference-size",
            "-fno-exceptions",
            "-fno-rtti",
            "-c",
            "-emit-llvm",
            &format!("-I{}", include_dir.display()),
            cpp_path.to_str().expect("non-UTF8 cpp path"),
            "-o",
            bc_native_path.to_str().expect("non-UTF8 bc path"),
        ])
        .status()
        .expect("failed to invoke C++ compiler");
    assert!(status.success(), "C++ to LLVM bitcode compilation failed");

    // Step 2: Upgrade bitcode to the LLVM version used by rustc using the
    // llvm-tools-preview opt binary shipped with the active rustup toolchain.
    // This ensures both C++ and Rust bitcode are at the same LLVM version, which
    // is required for cross-language LTO inlining to work.
    // We also run -passes=function-attrs,simplifycfg to allow LLVM to infer
    // nounwind and strip unreachable personality/landing-pad infrastructure
    // from noexcept C++ functions before they're archived for cross-language LTO.
    let opt = find_llvm_tool("opt");
    let status = Command::new(&opt)
        .args([
            bc_native_path.to_str().expect("non-UTF8 bc path"),
            "-passes=default<O3>",
            "-o",
            bc_upgraded_path.to_str().expect("non-UTF8 bc path"),
        ])
        .status()
        .expect("failed to invoke llvm opt for bitcode upgrade");
    assert!(status.success(), "LLVM bitcode version upgrade failed");

    // Step 3: Package the upgraded bitcode into a static archive.
    let llvm_ar = find_llvm_tool("llvm-ar");
    let _ = fs::remove_file(&archive_path); // ensure stale archive is replaced
    let status = Command::new(&llvm_ar)
        .args([
            "rc",
            archive_path.to_str().expect("non-UTF8 archive path"),
            bc_upgraded_path.to_str().expect("non-UTF8 bc path"),
        ])
        .status()
        .expect("failed to invoke llvm-ar");
    assert!(status.success(), "llvm-ar static archive creation failed");

    println!("cargo:rustc-link-lib=static=qb_rs_bridge");
    println!("cargo:rustc-link-search=native={}", out_dir.display());
    // The custom pipeline bypasses cc::Build which normally adds libstdc++ for C++.
    println!("cargo:rustc-link-lib=stdc++");
}

/// Locate an LLVM tool (e.g. `opt`, `llvm-ar`) from the active rustup toolchain's
/// llvm-tools-preview component, falling back to the system PATH.
fn find_llvm_tool(name: &str) -> PathBuf {
    let rustup_home = env::var("RUSTUP_HOME").unwrap_or_else(|_| {
        let home = env::var("HOME").unwrap_or_else(|_| "/root".to_string());
        format!("{home}/.rustup")
    });
    let target = env::var("TARGET").unwrap_or_else(|_| "x86_64-unknown-linux-gnu".to_string());

    if let Ok(output) = std::process::Command::new("rustup")
        .args(["show", "active-toolchain"])
        .output()
    {
        if output.status.success() {
            let s = String::from_utf8_lossy(&output.stdout);
            if let Some(tc) = s.split_whitespace().next() {
                let candidate = PathBuf::from(&rustup_home)
                    .join("toolchains")
                    .join(tc)
                    .join("lib/rustlib")
                    .join(&target)
                    .join("bin")
                    .join(name);
                if candidate.exists() {
                    return candidate;
                }
            }
        }
    }

    // Fallback to system PATH.
    PathBuf::from(name)
}

fn qb_include_dir(manifest_dir: &Path) -> PathBuf {
    if let Some(path) = env::var_os("QB_INCLUDE_DIR") {
        return PathBuf::from(path);
    }

    let candidates = [
        manifest_dir.join("qb/include"),
        manifest_dir.join("../qb/include"),
        manifest_dir.join("../../qb/include"),
        manifest_dir.join("../../mpsc_queues/bench/third_party/qb/include"),
        manifest_dir.join("../mpsc_queues/bench/third_party/qb/include"),
    ];

    candidates
        .into_iter()
        .find(|path| path.join("qb/system/lockfree/mpsc.h").is_file())
        .unwrap_or_else(|| {
            panic!(
                "could not find qb headers; set QB_INCLUDE_DIR to a directory containing qb/system/lockfree/mpsc.h"
            )
        })
}

fn symbol(prefix: &str, capacity: usize, size: usize) -> String {
    format!("qbrs_mpsc_{prefix}_c{capacity}_s{size}")
}

fn generate_cpp() -> String {
    let mut out = String::new();
    out.push_str(
        r#"#include <algorithm>
#include <array>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <new>
#include <vector>

// Avoid qb/system/lockfree/spinlock.h pulling qb/system/timestamp.h into this
// bridge TU. timestamp.h contains try/catch blocks, which makes clang attach
// __gxx_personality_v0 to every generated function and prevents LLVM from
// inlining the C++ bridge into Rust during cross-language LTO.
#ifndef QB_SPINLOCK_H
#define QB_SPINLOCK_H
namespace qb::lockfree {
class SpinLock {
public:
    SpinLock() noexcept : lock_(false) {}
    SpinLock(const SpinLock&) = delete;
    SpinLock(SpinLock&&) = delete;
    SpinLock& operator=(const SpinLock&) = delete;
    SpinLock& operator=(SpinLock&&) = delete;

    bool locked() noexcept { return lock_.load(std::memory_order_acquire); }
    bool trylock() noexcept { return !lock_.exchange(true, std::memory_order_acquire); }
    void lock() noexcept {
        while (lock_.exchange(true, std::memory_order_acquire)) {}
    }
    void unlock() noexcept { lock_.store(false, std::memory_order_release); }

private:
    std::atomic<bool> lock_;
};
} // namespace qb::lockfree
#endif

#include "qb/system/lockfree/mpsc.h"

#define QBRS_SLOT_ALIGN 8
#if defined(__clang__) || defined(__GNUC__)
#define QBRS_ALWAYS_INLINE __attribute__((always_inline, used)) inline
#else
#define QBRS_ALWAYS_INLINE inline
#endif

namespace {

template <std::size_t Size>
struct alignas(QBRS_SLOT_ALIGN) Slot {
    std::array<std::uint8_t, Size> bytes{};
};

static_assert(alignof(Slot<1>) == QBRS_SLOT_ALIGN, "unexpected qb-rs slot alignment");

template <std::size_t Capacity, std::size_t Size>
using Queue = qb::lockfree::mpsc::ringbuffer<Slot<Size>, Capacity, 0>;

template <std::size_t Capacity, std::size_t Size>
void* create_queue(std::size_t producers) {
    return new Queue<Capacity, Size>(producers);
}

template <std::size_t Capacity, std::size_t Size>
void destroy_queue(void* queue) {
    delete static_cast<Queue<Capacity, Size>*>(queue);
}

template <std::size_t Capacity, std::size_t Size>
bool enqueue_one(void* queue, std::size_t producer, const void* item, std::size_t item_size) {
    Slot<Size> slot{};
    std::memcpy(slot.bytes.data(), item, item_size);
    return static_cast<Queue<Capacity, Size>*>(queue)->enqueue(producer, slot);
}

template <std::size_t Capacity, std::size_t Size>
bool enqueue_one_direct(void* queue, std::size_t producer, const void* item) noexcept {
    return static_cast<Queue<Capacity, Size>*>(queue)->enqueue(
        producer, *static_cast<const Slot<Size>*>(item));
}

template <std::size_t Capacity, std::size_t Size>
std::size_t enqueue_all(
    void* queue,
    std::size_t producer,
    const void* items,
    std::size_t item_count,
    std::size_t item_size,
    std::size_t item_stride
) {
    std::vector<Slot<Size>> slots(item_count);
    const auto* src = static_cast<const std::uint8_t*>(items);
    for (std::size_t i = 0; i < item_count; ++i) {
        std::memcpy(slots[i].bytes.data(), src + i * item_stride, item_size);
    }
    return static_cast<Queue<Capacity, Size>*>(queue)->template enqueue<true>(producer, slots.data(), slots.size());
}

template <std::size_t Capacity, std::size_t Size>
std::size_t enqueue_some(
    void* queue,
    std::size_t producer,
    const void* items,
    std::size_t item_count,
    std::size_t item_size,
    std::size_t item_stride
) {
    std::vector<Slot<Size>> slots(item_count);
    const auto* src = static_cast<const std::uint8_t*>(items);
    for (std::size_t i = 0; i < item_count; ++i) {
        std::memcpy(slots[i].bytes.data(), src + i * item_stride, item_size);
    }
    return static_cast<Queue<Capacity, Size>*>(queue)->template enqueue<false>(producer, slots.data(), slots.size());
}

template <std::size_t Capacity, std::size_t Size>
std::size_t enqueue_all_direct(
    void* queue,
    std::size_t producer,
    const void* items,
    std::size_t item_count
) noexcept {
    return static_cast<Queue<Capacity, Size>*>(queue)->template enqueue<true>(
        producer, static_cast<const Slot<Size>*>(items), item_count);
}

template <std::size_t Capacity, std::size_t Size>
std::size_t enqueue_some_direct(
    void* queue,
    std::size_t producer,
    const void* items,
    std::size_t item_count
) noexcept {
    return static_cast<Queue<Capacity, Size>*>(queue)->template enqueue<false>(
        producer, static_cast<const Slot<Size>*>(items), item_count);
}

template <std::size_t Capacity, std::size_t Size>
std::size_t dequeue_many(
    void* queue,
    void* out,
    std::size_t item_count,
    std::size_t item_size,
    std::size_t item_stride
) {
    std::vector<Slot<Size>> slots(item_count);
    const std::size_t got = static_cast<Queue<Capacity, Size>*>(queue)->dequeue(slots.data(), slots.size());
    auto* dst = static_cast<std::uint8_t*>(out);
    for (std::size_t i = 0; i < got; ++i) {
        std::memcpy(dst + i * item_stride, slots[i].bytes.data(), item_size);
    }
    return got;
}

template <std::size_t Capacity, std::size_t Size>
std::size_t dequeue_direct(void* queue, void* out, std::size_t item_count) noexcept {
    return static_cast<Queue<Capacity, Size>*>(queue)->dequeue(
        static_cast<Slot<Size>*>(out), item_count);
}

template <std::size_t Capacity, std::size_t Size>
std::size_t consume_all_direct(
    void* queue,
    void (*callback)(const void*, std::size_t, void*),
    void* context
) {
    return static_cast<Queue<Capacity, Size>*>(queue)->consume_all(
        [callback, context](Slot<Size>* items, std::size_t count) {
            callback(items, count, context);
        });
}

template <std::size_t Capacity, std::size_t Size>
std::size_t consume_all_blackbox(void* queue) noexcept {
    return static_cast<Queue<Capacity, Size>*>(queue)->consume_all(
        [](Slot<Size>* items, std::size_t count) noexcept {
            for (std::size_t i = 0; i < count; ++i) {
                std::uint64_t value = 0;
                std::memcpy(&value, items[i].bytes.data(), std::min(Size, sizeof(value)));
                __asm__ volatile("" :: "r"(value) : "memory");
            }
        });
}

} // namespace

extern "C" {

"#,
    );

    for &capacity in CAPACITIES {
        for &size in SIZES {
            out.push_str(&format!(
                r#"
QBRS_ALWAYS_INLINE void* {create}(std::size_t producers) {{
    return create_queue<{capacity}, {size}>(producers);
}}

QBRS_ALWAYS_INLINE void {destroy}(void* queue) {{
    destroy_queue<{capacity}, {size}>(queue);
}}

QBRS_ALWAYS_INLINE bool {enqueue}(void* queue, std::size_t producer, const void* item, std::size_t item_size) {{
    return enqueue_one<{capacity}, {size}>(queue, producer, item, item_size);
}}

QBRS_ALWAYS_INLINE bool {enqueue_direct}(void* queue, std::size_t producer, const void* item) noexcept {{
    return enqueue_one_direct<{capacity}, {size}>(queue, producer, item);
}}

QBRS_ALWAYS_INLINE std::size_t {enqueue_all}(
    void* queue,
    std::size_t producer,
    const void* items,
    std::size_t item_count,
    std::size_t item_size,
    std::size_t item_stride
) {{
    return enqueue_all<{capacity}, {size}>(queue, producer, items, item_count, item_size, item_stride);
}}

QBRS_ALWAYS_INLINE std::size_t {enqueue_some}(
    void* queue,
    std::size_t producer,
    const void* items,
    std::size_t item_count,
    std::size_t item_size,
    std::size_t item_stride
) {{
    return enqueue_some<{capacity}, {size}>(queue, producer, items, item_count, item_size, item_stride);
}}

QBRS_ALWAYS_INLINE std::size_t {enqueue_all_direct}(
    void* queue,
    std::size_t producer,
    const void* items,
    std::size_t item_count
) noexcept {{
    return enqueue_all_direct<{capacity}, {size}>(queue, producer, items, item_count);
}}

QBRS_ALWAYS_INLINE std::size_t {enqueue_some_direct}(
    void* queue,
    std::size_t producer,
    const void* items,
    std::size_t item_count
) noexcept {{
    return enqueue_some_direct<{capacity}, {size}>(queue, producer, items, item_count);
}}

QBRS_ALWAYS_INLINE std::size_t {dequeue}(
    void* queue,
    void* out,
    std::size_t item_count,
    std::size_t item_size,
    std::size_t item_stride
) {{
    return dequeue_many<{capacity}, {size}>(queue, out, item_count, item_size, item_stride);
}}

QBRS_ALWAYS_INLINE std::size_t {dequeue_direct}(void* queue, void* out, std::size_t item_count) noexcept {{
    return dequeue_direct<{capacity}, {size}>(queue, out, item_count);
}}

QBRS_ALWAYS_INLINE std::size_t {consume_all_direct}(
    void* queue,
    void (*callback)(const void*, std::size_t, void*),
    void* context
) {{
    return consume_all_direct<{capacity}, {size}>(queue, callback, context);
}}

QBRS_ALWAYS_INLINE std::size_t {consume_all_blackbox}(void* queue) noexcept {{
    return consume_all_blackbox<{capacity}, {size}>(queue);
}}
"#,
                create = symbol("create", capacity, size),
                destroy = symbol("destroy", capacity, size),
                enqueue = symbol("enqueue", capacity, size),
                enqueue_direct = symbol("enqueue_direct", capacity, size),
                enqueue_all = symbol("enqueue_all", capacity, size),
                enqueue_some = symbol("enqueue_some", capacity, size),
                enqueue_all_direct = symbol("enqueue_all_direct", capacity, size),
                enqueue_some_direct = symbol("enqueue_some_direct", capacity, size),
                dequeue = symbol("dequeue", capacity, size),
                dequeue_direct = symbol("dequeue_direct", capacity, size),
                consume_all_direct = symbol("consume_all_direct", capacity, size),
                consume_all_blackbox = symbol("consume_all_blackbox", capacity, size),
            ));
        }
    }

    out.push_str("\n} // extern \"C\"\n");
    out
}

fn generate_rust_ffi() -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "pub(crate) const SLOT_ALIGN: usize = {SLOT_ALIGN};\n"
    ));
    out.push_str("use core::ffi::c_void;\n\n");
    out.push_str("pub(crate) type ConsumeCallback = unsafe extern \"C\" fn(*const c_void, usize, *mut c_void);\n\n");
    out.push_str("unsafe extern \"C\" {\n");
    for &capacity in CAPACITIES {
        for &size in SIZES {
            out.push_str(&format!(
                r#"    fn {create}(producers: usize) -> *mut c_void;
    fn {destroy}(queue: *mut c_void);
    fn {enqueue}(queue: *mut c_void, producer: usize, item: *const c_void, item_size: usize) -> bool;
    fn {enqueue_direct}(queue: *mut c_void, producer: usize, item: *const c_void) -> bool;
    fn {enqueue_all}(queue: *mut c_void, producer: usize, items: *const c_void, item_count: usize, item_size: usize, item_stride: usize) -> usize;
    fn {enqueue_some}(queue: *mut c_void, producer: usize, items: *const c_void, item_count: usize, item_size: usize, item_stride: usize) -> usize;
    fn {enqueue_all_direct}(queue: *mut c_void, producer: usize, items: *const c_void, item_count: usize) -> usize;
    fn {enqueue_some_direct}(queue: *mut c_void, producer: usize, items: *const c_void, item_count: usize) -> usize;
    fn {dequeue}(queue: *mut c_void, out: *mut c_void, item_count: usize, item_size: usize, item_stride: usize) -> usize;
    fn {dequeue_direct}(queue: *mut c_void, out: *mut c_void, item_count: usize) -> usize;
    fn {consume_all_direct}(queue: *mut c_void, callback: ConsumeCallback, context: *mut c_void) -> usize;
    fn {consume_all_blackbox}(queue: *mut c_void) -> usize;
"#,
                create = symbol("create", capacity, size),
                destroy = symbol("destroy", capacity, size),
                enqueue = symbol("enqueue", capacity, size),
                enqueue_direct = symbol("enqueue_direct", capacity, size),
                enqueue_all = symbol("enqueue_all", capacity, size),
                enqueue_some = symbol("enqueue_some", capacity, size),
                enqueue_all_direct = symbol("enqueue_all_direct", capacity, size),
                enqueue_some_direct = symbol("enqueue_some_direct", capacity, size),
                dequeue = symbol("dequeue", capacity, size),
                dequeue_direct = symbol("dequeue_direct", capacity, size),
                consume_all_direct = symbol("consume_all_direct", capacity, size),
                consume_all_blackbox = symbol("consume_all_blackbox", capacity, size),
            ));
        }
    }
    out.push_str("}\n\n");

    out.push_str("#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn create(capacity: usize, size: usize, producers: usize) -> *mut c_void {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(producers) }},\n",
                symbol("create", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n\n");

    out.push_str("#[inline(always)]\n");
    out.push_str(
        "pub(crate) unsafe fn destroy(capacity: usize, size: usize, queue: *mut c_void) {\n",
    );
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue) }},\n",
                symbol("destroy", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n\n");

    out.push_str("#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn enqueue(capacity: usize, size: usize, queue: *mut c_void, producer: usize, item: *const c_void, item_size: usize) -> bool {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue, producer, item, item_size) }},\n",
                symbol("enqueue", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n\n");

    out.push_str("#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn enqueue_direct(capacity: usize, size: usize, queue: *mut c_void, producer: usize, item: *const c_void) -> bool {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue, producer, item) }},\n",
                symbol("enqueue_direct", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n\n");

    out.push_str("#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn enqueue_all(capacity: usize, size: usize, queue: *mut c_void, producer: usize, items: *const c_void, item_count: usize, item_size: usize, item_stride: usize) -> usize {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue, producer, items, item_count, item_size, item_stride) }},\n",
                symbol("enqueue_all", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n\n");

    out.push_str("#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn enqueue_all_direct(capacity: usize, size: usize, queue: *mut c_void, producer: usize, items: *const c_void, item_count: usize) -> usize {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue, producer, items, item_count) }},\n",
                symbol("enqueue_all_direct", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n\n");

    out.push_str("#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn enqueue_some(capacity: usize, size: usize, queue: *mut c_void, producer: usize, items: *const c_void, item_count: usize, item_size: usize, item_stride: usize) -> usize {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue, producer, items, item_count, item_size, item_stride) }},\n",
                symbol("enqueue_some", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n\n");

    out.push_str("#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn enqueue_some_direct(capacity: usize, size: usize, queue: *mut c_void, producer: usize, items: *const c_void, item_count: usize) -> usize {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue, producer, items, item_count) }},\n",
                symbol("enqueue_some_direct", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n\n");

    out.push_str("#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn dequeue(capacity: usize, size: usize, queue: *mut c_void, out: *mut c_void, item_count: usize, item_size: usize, item_stride: usize) -> usize {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue, out, item_count, item_size, item_stride) }},\n",
                symbol("dequeue", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n\n");

    out.push_str("#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn dequeue_direct(capacity: usize, size: usize, queue: *mut c_void, out: *mut c_void, item_count: usize) -> usize {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue, out, item_count) }},\n",
                symbol("dequeue_direct", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n");

    out.push_str("\n#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn consume_all_direct(capacity: usize, size: usize, queue: *mut c_void, callback: ConsumeCallback, context: *mut c_void) -> usize {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue, callback, context) }},\n",
                symbol("consume_all_direct", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n");

    out.push_str("\n#[inline(always)]\n");
    out.push_str("pub(crate) unsafe fn consume_all_blackbox(capacity: usize, size: usize, queue: *mut c_void) -> usize {\n");
    out.push_str("    match size {\n");
    for &size in SIZES {
        out.push_str(&format!("        {size} => match capacity {{\n"));
        for &capacity in CAPACITIES {
            out.push_str(&format!(
                "            {capacity} => unsafe {{ {}(queue) }},\n",
                symbol("consume_all_blackbox", capacity, size)
            ));
        }
        out.push_str("            _ => unreachable!(),\n        },\n");
    }
    out.push_str("        _ => unreachable!(),\n    }\n}\n");

    out
}
