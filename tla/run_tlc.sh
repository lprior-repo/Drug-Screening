#!/usr/bin/env bash
set -euo pipefail

TLA_JAR="${TLA_JAR:-tla2tools.jar}"
if [[ ! -f "$TLA_JAR" ]]; then
  echo "Set TLA_JAR=/path/to/tla2tools.jar" >&2
  exit 1
fi
TLA_JAR="$(cd "$(dirname "$TLA_JAR")" && pwd)/$(basename "$TLA_JAR")"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TMP_META="$(mktemp -d)"
trap 'rm -rf "$TMP_META"' EXIT

MODELS=(
  DurableRequestControl
  F4Publication
  DecisionWorkflow
  Filter4GatesAndTiming
  ParallelWorkerPool
  RosterLifecycle
  SqliteSnapshotStore
  SqliteVersionedArchive
  CollectorAndRetry
  CardPackIngestAndRevision
  Filter4ValuationAndCohort
  SupplementAtomicApply
  MarketCaptureAndReconcile
  QualificationGate
  SecReconciliation
  RosterResumeAndDedup
  SecBulkAndDelta
  PartitionedMerkleStore
  TwoStageFunnel
  UsUniverseAndGrouping
  GroupedPricesAndMacro
  FullUsPipeline
  FilingCache
  WeeklyCalendarAndAnswers
  ResearchSourceAcceptance
  CompanyFactsAndSuccessor
)

echo "=== SANY syntax/semantic check on all 52 TLA+ modules ==="
for dir in fixed buggy; do
  for m in "${MODELS[@]}"; do
    (cd "${SCRIPT_DIR}/${dir}" && java -cp "$TLA_JAR" tla2sany.SANY "${m}.tla" > /dev/null)
  done
done
echo "  [PASS] All 52 modules parsed and type-checked by SANY"

echo "=== Verifying 26 FIXED explicit state machines (must pass with 0 errors, 0 deadlocks) ==="
for m in "${MODELS[@]}"; do
  meta="${TMP_META}/fixed_${m}"
  mkdir -p "$meta"
  out="$(cd "${SCRIPT_DIR}/fixed" && java -XX:+UseParallelGC -cp "$TLA_JAR" tlc2.TLC \
    -workers 2 -cleanup -noGenerateSpecTE -metadir "$meta" \
    -config "${m}.cfg" "${m}.tla" 2>&1)"
  if ! grep -q "Model checking completed. No error has been found." <<<"$out"; then
    echo "  [FAIL] fixed/${m}" >&2
    echo "$out" >&2
    exit 1
  fi
  stats="$(grep -E "states generated," <<<"$out" | tail -n 1 | sed 's/^[[:space:]]*//')"
  depth="$(grep -E "The depth of the complete state graph search is" <<<"$out" | tail -n 1 | sed 's/^[[:space:]]*//')"
  echo "  [PASS] fixed/${m} | ${stats} | ${depth}"
done

echo "=== Verifying 26 BUGGY models reproduce invariant/property violations (rc=12|13) ==="
for m in "${MODELS[@]}"; do
  meta="${TMP_META}/buggy_${m}"
  mkdir -p "$meta"
  set +e
  out="$(cd "${SCRIPT_DIR}/buggy" && java -XX:+UseParallelGC -cp "$TLA_JAR" tlc2.TLC \
    -workers 2 -cleanup -noGenerateSpecTE -metadir "$meta" \
    -config "${m}.cfg" "${m}.tla" 2>&1)"
  rc=$?
  set -e
  if [[ "$rc" -eq 0 ]]; then
    echo "  [UNEXPECTED PASS] buggy/${m}" >&2
    exit 1
  fi
  if [[ "$rc" -ne 12 && "$rc" -ne 13 ]] || ! grep -qE "Error: Invariant .* is violated|Error: Temporal properties were violated" <<<"$out"; then
    echo "  [INVALID FAILURE rc=${rc}] buggy/${m} (expected invariant/temporal violation)" >&2
    echo "$out" >&2
    exit 1
  fi
  violation="$(grep -E "Error: Invariant .* is violated|Error: Temporal properties were violated" <<<"$out" | head -n 1)"
  echo "  [COUNTEREXAMPLE CONFIRMED] buggy/${m} | ${violation}"
done

echo "All 52 SANY + TLC checks succeeded."
