# Domain model — S1 snapshot acquisition and replay

> Historical slice-one design supplied with the starting archive. See the current [operator guide](../README.md) and [delivery plan](SLICES.md).

Scope: acquire public-market source evidence, preserve it, publish an immutable snapshot, inspect and replay it. This is the first vertical slice. Investment calculations and research judgments are not performed.

## Language and ownership

| Term | Meaning | Identity / ownership |
| --- | --- | --- |
| Issuer | Legal reporting entity | CIK when verified; explicitly provisional identity otherwise |
| Security | Listed share class | Ticker within the snapshot; belongs to exactly one issuer |
| Raw payload | Exact bounded response/file bytes | SHA-256; immutable and independent of source attribution |
| Attribution | Dataset, subject, source, capture time | Many attributions can point to the same raw hash |
| Observation | Decimal value with provenance, missing, or not applicable | No null/zero substitution |
| Gap | Specific missing, failed, conflicting or unsupported input | Dataset plus subject and stable reason code |
| Draft | Untrusted aggregate of parsed transport records | Cannot be published before validation |
| Validated draft | Canonical aggregate with checked integrity and bounds | Private constructor; owns publication inputs |
| Published snapshot | Manifest plus referenced payloads indexed durably | SHA-256 of canonical manifest bytes |
| Replay | Reading and verifying a named published snapshot | No network or model capability |

The snapshot aggregate owns issuer/security links, observation provenance, request outcomes, universe cross-check results and the policy reference. A missing constituent universe is a refresh failure; missing company data is an explicit gap in a nonempty universe. A fixture is permanently labeled fixture. Fixture counts cannot prove full-index completeness or paid-feed entitlement.

## Invariants

All securities resolve to an issuer, all numeric provenance resolves to a raw payload attribution, all successful fetch outcomes resolve to their payload, and policy hash resolves to preserved policy bytes. Duplicate identity entries and inconsistent attributions are rejected. Data order is canonical and stable; time is recorded at acquisition, never read during replay. Provider input models are untrusted DTOs and deliberately can represent invalid external data; validated publication types cannot be constructed directly.

## Open decisions outside S1

CPI annualization and reference period; exact sector normalization; unequal share-class economic allocation; treatment of reinvestment observations with nonpositive denominators; stored exchange-calendar source; original framework questionnaire coverage. These block dependent calculations, not raw evidence collection. Industry labels mixing payment networks with lenders require explicit classification before sector valuation.
