# Blind filing-reference worksheet

**Status: unfinished and not importable.** This worksheet proposes one distinct issuer for each awkward-company role. No reviewer has confirmed the roles or entered any human-attested amounts. Empty amount cells must stay empty until a reviewer reads the cited SEC filing. Do not replace blanks with zero, estimates, or values copied from Company Facts.

Before entering a reviewer’s name or values, copy this blank template to a private directory outside the Git checkout. Keep the completed worksheet and generated JSON private; do not commit them. Use restrictive permissions and a new filename/directory for each signed version.

```sh
umask 077
mkdir -p "$PRIVATE_DIR"
cp -n evidence/reference-review/worksheet.csv "$PRIVATE_DIR/worksheet.csv"
chmod 600 "$PRIVATE_DIR/worksheet.csv"
```

The packet is derived offline from frozen snapshot `e49014ce480d74f8b0b2a7838631f5f95be30fbac4041aca2a793a370699ceab` (as of 2026-12-02). Each candidate has one indexed original annual filing for the stated period and a unique captured SEC Company Facts payload hash. Filing URLs use the indexed CIK, accession, and primary document. The hashes refer to the stored Company Facts response, **not** to the filing HTML.

`issuer_name_snapshot` is the frozen snapshot’s display label, not a legal-name attestation. `sec_tag_coverage_metadata` lists mapped us-gaap concepts and units present for the exact accession/period; it contains no fact amounts and does not establish human field interpretation.

## How to review

1. Open the SEC URL in each row and confirm the CIK, accession, form, period, and primary document. Use only the original annual filing identified in the row; the CLI requires that exact accession and `reportDate`.
2. Decide whether the proposed awkward-company role is actually supported. The rationale is a candidate-selection aid, not an attestation. Record the exact filing heading/page/table and reasoning in the reviewer columns. Leave the role unconfirmed if the document does not support it.
3. Independently transcribe all six defined amounts from the cited filing. Convert disclosed thousands or millions to full USD before entering them. For diluted shares, use full-year diluted weighted-average shares, not basic shares or period-end shares. For net income, use the amount matching the exact `NetIncomeLoss`/`ProfitLoss` concept; if consolidated and parent-attributable amounts differ or concept mapping is ambiguous, record the ambiguity and leave the amount blank. Cash is cash and cash equivalents, excluding separately stated restricted cash.
4. For `totalDebt`, the current verifier sums `LongTermDebtCurrent`, `LongTermDebtNoncurrent`, and `ShortTermBorrowings`. Do not add leases, guarantees, or other obligations. If the filed data or Company Facts coverage does not support this exact definition, leave the amount blank and note the gap.
5. Enter the reviewer’s name/identifier and review date only after the independent read. Set `role_decision` to `confirmed` only when the filing supports the role; otherwise leave it unresolved. Record the exact page/table/heading in `role_evidence_reviewed_locator` and cite the source locations for all six amounts in `field_evidence_locator`. The prefilled `role_evidence_locator` is only a navigation suggestion. Units are prefilled as schema tokens (`USD`, `shares`); verify that each filing’s currency and disclosed scale support the amount entered.
6. Before any conversion for a later snapshot, keep the original `source_payload_hash` unchanged. Fill the separate comparison snapshot/accession/period/hash columns only after verifying that the new snapshot still contains this exact CIK/accession/period and that its successful Company Facts payload carries the referenced facts. Do not replace the original hash by rote. If the accession or period changes, stop and create a new review record rather than transplanting the amounts.

## Current limits

The frozen snapshot contains **zero FMP annual statement records** across all 501 issuers. Therefore none of these human values can pass `qualify --references` on that snapshot: the verifier requires both an exact SEC Company Facts comparison and a same-period feed comparison. A future comparably entitled snapshot with each candidate’s required period is a separate blocker. The SEC tag-coverage column is metadata-only and does not supply, predict, or replace the blind human values.

The tag map also shows current reconciliation limitations: the bank and insurer candidates lack several supported concepts; some other candidates lack part of the verifier’s three-component debt sum. Multiple revenue or net-income concepts may require an agreement check. Filling an amount does not cure missing source mapping or feed data. Do not change the role definition or substitute a related accounting measure to make a row pass.

## Convert a completed worksheet

Only after all ten roles are explicitly marked `confirmed`, each confirmation has a reviewer and filing locator, every field has a reviewer citation, all sixty amount cells are filled, and comparison bindings are verified, convert the CSV to the exact `ReferenceSet` JSON accepted by `qualify --references`. The Rust importer validates the role set, unique issuer/ticker bindings, human-review locators, original and comparison filing identity, payload hashes, units, and all sixty plain-decimal amounts before creating the output. It rejects decimal values Rust cannot represent exactly instead of rounding them. A blank worksheet or incomplete review is rejected. The destination is created exclusively; if it already exists, the importer fails without changing it. It omits worksheet-only review notes and uses the verified comparison payload hash in the emitted reference entry:

```sh
cargo run --locked --offline --bin reference-worksheet-import -- \
  "$PRIVATE_DIR/worksheet.csv" \
  "$PRIVATE_DIR/references-completed.json"
```

The generated JSON remains a human attestation and must be checked before running. Keep the private signed worksheet alongside the report; the CLI schema intentionally omits the role and page-level review notes.

```sh
screener qualify --store STORE --snapshot COMPARISON_SNAPSHOT_ID --references references-completed.json --output qualification.json
```

With the worksheet’s initial binding, replace `COMPARISON_SNAPSHOT_ID` with the frozen ID above; that run is expected to report feed-side gaps because the frozen snapshot has no annual feed records. For a meaningful 60-value comparison, use a new snapshot with comparable FMP annual periods. First verify its CIK/accession/period and successful Company Facts receipt for each row, then fill the separate comparison-binding columns and regenerate the JSON using that snapshot ID. Preserve the original frozen hash, reviewer amounts, and review locators. If any filing identity changes, the completed attestation needs a new review.
