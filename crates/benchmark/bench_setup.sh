#!/usr/bin/env bash
# mpsc-benchmark/bench_setup.sh
#
# Configure the OS for stable, reproducible benchmarks.
# Run directly on the HOST (not inside the distrobox container).
#
# Machine: AMD Ryzen AI 9 HX 370 — 12 physical cores × 2 HT = 24 logical CPUs.
#   Physical first threads : cpu0–cpu11
#   SMT siblings           : cpu12–cpu23
#
# Settings applied:
#   1.  Disable SMT (offline cpu12–cpu23)
#   2.  Performance governor on cpu0–cpu11
#   3.  Disable AMD boost / Turbo
#   4.  Energy performance preference → performance
#   5.  Disable cpuidle C2 / C3 states
#   6.  Hold /dev/cpu_dma_latency = 0  (force C0 state)
#   7.  ASLR → 0
#   8.  CFS autogroup → 0
#   9.  Energy-Aware Scheduling → 0
#  10.  sched_migration_cost_ns → 5 000 000
#  11.  RT throttle off (sched_rt_runtime_us = -1)
#  12.  NMI watchdog → 0
#  13.  Transparent hugepages → never
#  14.  perf_event_paranoid → -1
#
# Usage (run on the HOST as root or with sudo):
#   sudo bash bench_setup.sh             # apply
#   sudo bash bench_setup.sh restore     # revert to defaults
#   sudo bash bench_setup.sh status      # show current settings
#   sudo bash bench_setup.sh run -- cmd  # apply + run cmd pinned + restore
#
# Then, inside the distrobox, run benchmarks pinned to physical cores:
#   taskset -c 0-11 cargo bench -p mpsc-benchmark --bench throughput

set -euo pipefail

SIBLING_CPUS="12 13 14 15 16 17 18 19 20 21 22 23"
PHYSICAL_CPUS="0 1 2 3 4 5 6 7 8 9 10 11"
ALL_CPUS="0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23"
BENCH_CPUS="0-11"

[[ "$(id -u)" -eq 0 ]] || { echo "ERROR: run as root (sudo bash $0)"; exit 1; }

w() {
    local path="$1" value="$2" label="${3:-$1}"
    if [[ ! -w "$path" ]]; then
        printf "  [skip] %s  (not writable)\n" "$path"
        return
    fi
    local err
    if err=$(echo "$value" > "$path" 2>&1); then
        printf "  [ok] %-55s = %s\n" "$label" "$value"
    else
        printf "  [skip] %-55s  (%s)\n" "$label" "$err"
    fi
}

# ── Apply ─────────────────────────────────────────────────────────────────────
apply() {
    echo "==> Applying benchmark OS settings"
    echo ""

    echo "--> [1] Disabling SMT (cpu12–cpu23 offline)"
    for cpu in $SIBLING_CPUS; do
        w "/sys/devices/system/cpu/cpu${cpu}/online" "0" "cpu${cpu}/online"
    done

    echo "--> [2] Governor → performance"
    for cpu in $PHYSICAL_CPUS; do
        w "/sys/devices/system/cpu/cpu${cpu}/cpufreq/scaling_governor" \
          "performance" "cpu${cpu} governor"
    done

    echo "--> [3] AMD boost → 0"
    w "/sys/devices/system/cpu/cpufreq/boost" "0" "cpufreq/boost"

    echo "--> [4] Energy performance preference → performance"
    for cpu in $PHYSICAL_CPUS; do
        w "/sys/devices/system/cpu/cpu${cpu}/cpufreq/energy_performance_preference" \
          "performance" "cpu${cpu} energy_perf_pref"
    done

    echo "--> [5] Disable cpuidle C2/C3"
    for cpu in $PHYSICAL_CPUS; do
        for state in state2 state3; do
            w "/sys/devices/system/cpu/cpu${cpu}/cpuidle/${state}/disable" \
              "1" "cpu${cpu}/${state}/disable"
        done
    done

    echo "--> [6] Hold /dev/cpu_dma_latency = 0"
    pkill -f bench_dma_latency_hold 2>/dev/null || true
    (
        exec 3<>/dev/cpu_dma_latency
        printf '\x00\x00\x00\x00' >&3
        while true; do sleep 3600; done
    ) &
    echo "$!" > /tmp/bench_dma_latency_hold.pid
    printf "  [ok] %-55s = 0 (PID %s)\n" "/dev/cpu_dma_latency" \
           "$(cat /tmp/bench_dma_latency_hold.pid)"

    echo "--> [7] ASLR → 0"
    w "/proc/sys/kernel/randomize_va_space" "0" "randomize_va_space"

    echo "--> [8] CFS autogroup → 0"
    w "/proc/sys/kernel/sched_autogroup_enabled" "0" "sched_autogroup_enabled"

    echo "--> [9] Energy-Aware Scheduling → 0"
    w "/proc/sys/kernel/sched_energy_aware" "0" "sched_energy_aware"

    echo "--> [10] sched_migration_cost_ns → 5000000"
    w "/proc/sys/kernel/sched_migration_cost_ns" "5000000" "sched_migration_cost_ns"

    echo "--> [11] RT throttle off (sched_rt_runtime_us → -1)"
    w "/proc/sys/kernel/sched_rt_runtime_us" "-1" "sched_rt_runtime_us"

    echo "--> [12] NMI watchdog → 0"
    w "/proc/sys/kernel/nmi_watchdog" "0" "nmi_watchdog"

    echo "--> [13] Transparent hugepages → never"
    w "/sys/kernel/mm/transparent_hugepage/enabled" "never" "THP enabled"
    w "/sys/kernel/mm/transparent_hugepage/defrag"  "never" "THP defrag"

    echo "--> [14] perf_event_paranoid → -1"
    w "/proc/sys/kernel/perf_event_paranoid" "-1" "perf_event_paranoid"

    echo ""
    echo "==> Done."
    echo "    Inside distrobox, run benchmarks with:"
    echo "    taskset -c $BENCH_CPUS cargo bench -p mpsc-benchmark --bench throughput"
    echo "    Revert: sudo bash $0 restore"
}

# ── Restore ───────────────────────────────────────────────────────────────────
restore() {
    echo "==> Restoring default OS settings"
    echo ""

    echo "--> Re-enabling SMT (cpu12–cpu23 online)"
    for cpu in $SIBLING_CPUS; do
        w "/sys/devices/system/cpu/cpu${cpu}/online" "1" "cpu${cpu}/online"
    done

    echo "--> Governor → powersave"
    for cpu in $ALL_CPUS; do
        w "/sys/devices/system/cpu/cpu${cpu}/cpufreq/scaling_governor" \
          "powersave" "cpu${cpu} governor"
    done

    echo "--> AMD boost → 1"
    w "/sys/devices/system/cpu/cpufreq/boost" "1" "cpufreq/boost"

    echo "--> Energy performance preference → balance_performance"
    for cpu in $ALL_CPUS; do
        w "/sys/devices/system/cpu/cpu${cpu}/cpufreq/energy_performance_preference" \
          "balance_performance" "cpu${cpu} energy_perf_pref"
    done

    echo "--> Re-enabling cpuidle C2/C3"
    for cpu in $PHYSICAL_CPUS; do
        for state in state2 state3; do
            w "/sys/devices/system/cpu/cpu${cpu}/cpuidle/${state}/disable" \
              "0" "cpu${cpu}/${state}/disable"
        done
    done

    echo "--> Releasing cpu_dma_latency holder"
    if [[ -f /tmp/bench_dma_latency_hold.pid ]]; then
        kill "$(cat /tmp/bench_dma_latency_hold.pid)" 2>/dev/null || true
        rm -f /tmp/bench_dma_latency_hold.pid
        echo "  [ok] released"
    else
        pkill -f bench_dma_latency_hold 2>/dev/null \
            && echo "  [ok] released" || echo "  [skip] not held"
    fi

    echo "--> ASLR → 2"
    w "/proc/sys/kernel/randomize_va_space" "2" "randomize_va_space"

    echo "--> CFS autogroup → 1"
    w "/proc/sys/kernel/sched_autogroup_enabled" "1" "sched_autogroup_enabled"

    echo "--> Energy-Aware Scheduling → 1"
    w "/proc/sys/kernel/sched_energy_aware" "1" "sched_energy_aware"

    echo "--> sched_migration_cost_ns → 500000"
    w "/proc/sys/kernel/sched_migration_cost_ns" "500000" "sched_migration_cost_ns"

    echo "--> RT throttle → 950000"
    w "/proc/sys/kernel/sched_rt_runtime_us" "950000" "sched_rt_runtime_us"

    echo "--> NMI watchdog → 1"
    w "/proc/sys/kernel/nmi_watchdog" "1" "nmi_watchdog"

    echo "--> THP → madvise"
    w "/sys/kernel/mm/transparent_hugepage/enabled" "madvise" "THP enabled"
    w "/sys/kernel/mm/transparent_hugepage/defrag"  "madvise" "THP defrag"

    echo "--> perf_event_paranoid → 2"
    w "/proc/sys/kernel/perf_event_paranoid" "2" "perf_event_paranoid"

    echo ""
    echo "==> Defaults restored."
}

# ── Status ────────────────────────────────────────────────────────────────────
status() {
    echo "==> Current settings"
    echo ""

    echo "-- CPU online state:"
    for cpu in $(seq 0 23); do
        local p="/sys/devices/system/cpu/cpu${cpu}/online"
        local state
        [[ -f "$p" ]] && state=$(cat "$p") || state=1
        printf "  cpu%-3s %s\n" "${cpu}:" \
               "$([[ $state -eq 1 ]] && echo online || echo OFFLINE)"
    done

    echo ""
    echo "-- Governor / freq (cpu0–cpu11):"
    for cpu in $PHYSICAL_CPUS; do
        local gov freq
        gov=$(cat "/sys/devices/system/cpu/cpu${cpu}/cpufreq/scaling_governor" 2>/dev/null || echo n/a)
        freq=$(cat "/sys/devices/system/cpu/cpu${cpu}/cpufreq/scaling_cur_freq" 2>/dev/null || echo n/a)
        printf "  cpu%-3s  gov=%-14s  freq=%s kHz\n" "${cpu}:" "$gov" "$freq"
    done

    echo ""
    printf "  %-40s %s\n" "AMD boost:"            "$(cat /sys/devices/system/cpu/cpufreq/boost 2>/dev/null || echo n/a)"
    printf "  %-40s %s\n" "ASLR:"                 "$(cat /proc/sys/kernel/randomize_va_space 2>/dev/null || echo n/a)"
    printf "  %-40s %s\n" "sched_autogroup:"       "$(cat /proc/sys/kernel/sched_autogroup_enabled 2>/dev/null || echo n/a)"
    printf "  %-40s %s\n" "sched_energy_aware:"    "$(cat /proc/sys/kernel/sched_energy_aware 2>/dev/null || echo n/a)"
    printf "  %-40s %s\n" "sched_migration_cost_ns:" "$(cat /proc/sys/kernel/sched_migration_cost_ns 2>/dev/null || echo n/a)"
    printf "  %-40s %s\n" "sched_rt_runtime_us:"  "$(cat /proc/sys/kernel/sched_rt_runtime_us 2>/dev/null || echo n/a)"
    printf "  %-40s %s\n" "THP:"                  "$(cat /sys/kernel/mm/transparent_hugepage/enabled 2>/dev/null || echo n/a)"
    printf "  %-40s %s\n" "nmi_watchdog:"         "$(cat /proc/sys/kernel/nmi_watchdog 2>/dev/null || echo n/a)"
    printf "  %-40s %s\n" "perf_event_paranoid:"  "$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo n/a)"
    printf "  %-40s %s\n" "cpu_dma_latency PID:"  "$(cat /tmp/bench_dma_latency_hold.pid 2>/dev/null || echo 'not held')"
}

# ── Run (apply + exec in distrobox + restore) ─────────────────────────────────
run_bench() {
    shift                               # remove 'run'
    [[ "${1:-}" == "--" ]] && shift     # remove optional '--'

    apply

    echo ""
    echo "==> Running: taskset -c $BENCH_CPUS $*"
    echo ""

    # Attempt SCHED_FIFO priority 1 on the bench process group
    if command -v chrt &>/dev/null; then
        chrt --pid -f 1 $$ 2>/dev/null \
            && echo "  [ok] SCHED_FIFO priority 1 (PID $$)" \
            || echo "  [note] chrt failed; running at normal priority"
    fi

    local rc=0
    taskset -c "$BENCH_CPUS" "$@" || rc=$?

    echo ""
    restore
    exit $rc
}

# ── Entry point ───────────────────────────────────────────────────────────────
case "${1:-apply}" in
    apply)   apply          ;;
    restore) restore        ;;
    status)  status         ;;
    run)     run_bench "$@" ;;
    *)
        echo "Usage: sudo bash $(basename "$0") [apply|restore|status|run -- <cmd>]"
        exit 1 ;;
esac
