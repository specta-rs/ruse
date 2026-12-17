#!/usr/bin/env bash
# Measures the compile-time checker phases of the stress application.
# Usage: RUNS=5 ./measure.sh
set -euo pipefail
cd "$(dirname "$0")"

RUNS="${RUNS:-5}"
export RUSTC_BOOTSTRAP=1
export CARGO_INCREMENTAL=0
# Bypass any configured rustc wrapper/cache so every run compiles fresh.
export RUSTC_WRAPPER=

# Warm dependencies.
cargo check --quiet --bin compile-time-bench

declare -a TYPE_CHECK BORROW_CHECK TOTAL
for ((i = 1; i <= RUNS; i++)); do
    cargo clean --quiet -p compile-time-bench
    output=$(cargo rustc --quiet --profile check --bin compile-time-bench -- -Ztime-passes 2>&1)
    type_check=$(printf '%s\n' "$output" | awk '/\ttype_check_crate$/ { print $2 }' | tr -d ';')
    borrow_check=$(printf '%s\n' "$output" | awk '/\tMIR_borrow_checking$/ { print $2 }' | tr -d ';')
    total=$(printf '%s\n' "$output" | awk '/\ttotal$/ { print $2 }' | tr -d ';')
    TYPE_CHECK+=("$type_check")
    BORROW_CHECK+=("$borrow_check")
    TOTAL+=("$total")
    echo "run $i: type_check=${type_check}s borrow_check=${borrow_check}s total=${total}s"
done

median() {
    printf '%s\n' "$@" | sort -n | awk '{a[NR]=$1} END {if (NR%2) print a[(NR+1)/2]; else printf "%.3f\n", (a[NR/2]+a[NR/2+1])/2}'
}

echo "median: type_check=$(median "${TYPE_CHECK[@]}")s borrow_check=$(median "${BORROW_CHECK[@]}")s total=$(median "${TOTAL[@]}")s"
