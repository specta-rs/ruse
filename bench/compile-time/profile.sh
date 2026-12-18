#!/usr/bin/env bash
# Counts the compiler's work on the stress application with rustc's
# self-profiler. Query counts don't depend on machine load, unlike the
# timings in measure.sh, so they compare well between two trees.
# Needs `summarize` from https://github.com/rust-lang/measureme
# (`cargo install --git https://github.com/rust-lang/measureme summarize`).
# Usage: ./profile.sh
set -euo pipefail
cd "$(dirname "$0")"

export RUSTC_BOOTSTRAP=1
export CARGO_INCREMENTAL=0
export RUSTC_WRAPPER=

cargo check --quiet --bin compile-time-bench
dir=$(mktemp -d)
cargo clean --quiet -p compile-time-bench
cargo rustc --quiet --profile check --bin compile-time-bench -- -Zself-profile="$dir" >/dev/null 2>&1
prof=$(ls "$dir"/*.mm_profdata)
summarize summarize --json "$prof" >/dev/null
mv "${prof%.mm_profdata}.json" "$dir/summary.json"
node -e '
const s = require(process.argv[1]);
const rows = s.query_data;
const pick = (n) => rows.find((r) => r.label === n) || { invocation_count: 0, self_time: { secs: 0, nanos: 0 } };
const secs = (t) => (t.secs + t.nanos / 1e9).toFixed(3);
const total = rows.reduce((a, r) => a + r.invocation_count, 0);
const out = { queries: total };
for (const n of ["evaluate_obligation", "type_op_prove_predicate", "normalize_canonicalized_projection", "typeck", "mir_borrowck", "check_well_formed", "codegen_select_candidate", "specialization_graph_of", "layout_of"]) {
  const r = pick(n);
  out[n] = r.invocation_count;
}
out.typeck_self_s = secs(pick("typeck").self_time);
out.mir_borrowck_self_s = secs(pick("mir_borrowck").self_time);
out.evaluate_obligation_self_s = secs(pick("evaluate_obligation").self_time);
console.log(JSON.stringify(out, null, 2));
' "$dir/summary.json"
rm -rf "$dir"