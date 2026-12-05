---
name: seven-filter-research
description: Answer one issuer's seven-filter evidence pack and submit a validated JSON answer to the local screener.
---

# Seven Filter Research Session

Use this skill when processing `screener queue`, `screener pack`, or `screener ingest` work. Rust owns calculations, statuses, filters, and validation. The model only writes short evidence-linked answers. Never infer a company status or change a computed value.

## Registry and sources

Read `questions.toml` version `owner-framework-2026-12-03-v1` and `docs/FRAMEWORK.txt` for context. `questions.toml` maps every nonblank framework source line by exact text and `framework_line`; entries with `answer_required = false` are contextual headings or guidance and do not get answer objects. The framework source hash is checked when the registry loads.

An evidence pack records its hash, registry hash/version, issuer, filing id/hash, source references and extraction gaps. Quote only text included in the pack. Locations are `section:<zero-based-index>:<one-based-line>` or `computed:<fact-key>`. Owner inputs appear as `[owner_input:<question_id>]`; those are immutable human text, not model-authored evidence.

## Exact command flow

Use the run id and ticker printed by the screener. Commands below assume the binary is `./target/release/screener`; use the project’s configured binary path if different.

1. `./target/release/screener queue --run RUN_ID`
2. Create the part required by the queue. Light card: `./target/release/screener pack --run RUN_ID --ticker TICKER --part light --output work/TICKER-light.json`. Deep packs use one part per command: `deep12`, `deep3`, `deep4`, `deep5`, `deep6`, or `deep7`. If captured web evidence is required, pass `--web-evidence PATH` to `pack`.
3. Read only that issuer's pack and `schemas/research-answer.schema.json`. Produce one JSON answer file matching the pack's `schema_version`, `pack_hash`, and `registry_version`.
4. Submit it with `./target/release/screener ingest --run RUN_ID --input work/TICKER-answer.json`.
5. Re-run `./target/release/screener queue --run RUN_ID` with the same run id after each ingest. The queue is frozen to the run context; rerunning it advances to the next unfinished part without changing the run.

Reuse follows the evidence scope. Light cards and issuer-level deep parts (`deep12`, `deep3`, `deep5`, `deep6`, `deep7`) can carry forward for the same filing when source bindings, owner answers, proxy capture, and raised flags still match. Owner-input versions keep separate answer history; Filter 5 keys also include the exact raised-flag set. Filter 4 (`deep4`) is security-specific: its answer is bound to the exact snapshot, screening policy, ticker, and accepted light answer that supplied its valuation context. A changed light answer, price snapshot, share class, or policy requires a new Filter 4 pack and answer.

## Coordinator and research delegate

The coordinator owns queue progression, pack creation, answer ingestion, and run review. For a research task, it creates exactly the queued issuer/part pack and delegates only that pack plus the answer schema and output path. The delegate reads that single pack, writes one answer JSON, and returns its path; it does not ingest, change owner inputs, or select another issuer. The coordinator ingests the answer, then reruns the queue command with the same run id before creating the next pack. Do not tell the delegate to continue using an earlier frozen queue result.

For a blind audit, the coordinator uses only a ticker explicitly listed in the run's audit sample and creates a deep pack with `--audit`. The delegate receives the pack without the ordinary research answer or its conclusions, answers it independently, and returns the JSON. The coordinator ingests the audit answer and reviews the generated disagreement report after rerunning the queue. Audit work must not be used to fill ordinary research parts.

Run-cycle context is entered by the owner, once per run, using `./target/release/screener run --snapshot SNAPSHOT_ID --cycle-note "OWNER'S CYCLE NOTE"`. If run-level question responses are provided in a JSON file, add `--cycle-answers PATH`. Read context with `./target/release/screener context --run RUN_ID`.

Owner-only company evidence is recorded by the owner with `./target/release/screener owner --snapshot SNAPSHOT_ID --ticker TICKER --question QUESTION_ID --answer "OWNER'S TEXT"`. Never answer for the owner. If the pack contains owner text, the validator replaces the submitted owner answer with the exact stored text, `assessment: neutral`, and location `computed:owner:<question_id>`. If it contains no owner text, submit `assessment: unknown` with empty quote and location.

## Answer rules

- Answer every question in the pack at 60 words or fewer. Use `unknown` when evidence is missing, ambiguous, or contradictory.
- Copy quotes exactly from the pack and provide the matching section or computed location. A missing or mismatched quote is downgraded to unknown.
- A filter `fail` needs at least one listed `fail_basis` question marked unfavorable with a verified annual-report or proxy quote from the same declared source. A web quote or computed fact cannot be the sole basis for failure. Unsupported failures are downgraded to unknown.
- Map every raised flag label to a `question_id` in `flag_answers`, and mention the exact flag label in that named answer. An unknown assessment can still address the flag but never causes rejection on its own.
- Web answers must quote captured web evidence and use `confidence: low`. Web evidence cannot establish a filter failure.
- On a light card, set `certainty_tier` to A, B, or C when evidence supports a tier. Every filter represented in the pack gets one verdict: pass, fail, or unknown.
- Include `run_note` only from owner-provided run context. Never invent the owner's cycle view.
- Optional session usage fields are `session_input_tokens` and `session_output_tokens`. Include them only when the session reports real counts; otherwise omit them or set null. Never estimate or fabricate token usage.
- Preserve prior answer files. Corrections are new immutable artifacts, not edits to prior answers.

Return JSON only, without Markdown fences or a prose preamble.
