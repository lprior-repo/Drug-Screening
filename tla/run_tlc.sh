#!/usr/bin/env bash
set -euo pipefail

TLA_JAR="${TLA_JAR:-tla2tools.jar}"
if [[ ! -f "$TLA_JAR" ]]; then
  echo "Set TLA_JAR=/path/to/tla2tools.jar" >&2
  exit 1
fi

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
)

echo "=== Verifying 16 FIXED explicit state machines (must pass with 0 errors) ==="
for m in "${MODELS[@]}"; do
  (cd "$(dirname "$0")/fixed" && java -XX:+UseParallelGC -cp "$TLA_JAR" tlc2.TLC -workers 2 -cleanup -config "${m}.cfg" "${m}.tla" > /dev/null)
  echo "  [PASS] fixed/${m}"
done

echo "=== Verifying 16 BUGGY models reproduce counterexamples (must fail with rc!=0) ==="
for m in "${MODELS[@]}"; do
  if (cd "$(dirname "$0")/buggy" && java -XX:+UseParallelGC -cp "$TLA_JAR" tlc2.TLC -workers 2 -cleanup -config "${m}.cfg" "${m}.tla" > /dev/null 2>&1); then
    echo "  [UNEXPECTED PASS] buggy/${m}" >&2
    exit 1
  else
    echo "  [COUNTEREXAMPLE CONFIRMED] buggy/${m}"
  fi
done
echo "All 32 TLC checks succeeded."
