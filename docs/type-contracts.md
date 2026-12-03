# Type contracts — S1

> Historical slice-one design supplied with the starting archive. See the current [operator guide](../README.md) and [delivery plan](SLICES.md).

The structs in `src/model.rs` are serialization DTOs. No investment core consumes them directly. Parse and validate at the publication boundary, then retain a private validated aggregate inside the store operation.

| Domain value/state | Contract |
| --- | --- |
| Content hash | Validated lowercase 64-character SHA-256; only validated hashes may become storage path components |
| Ticker | Bounded nonempty provider symbol; no slash, traversal, whitespace or control characters; URL path/query construction only after validation |
| CIK | Exactly ten ASCII digits after documented zero-padding; absent CIK produces a provisional identity plus gap |
| Date/timestamp | Real calendar date / RFC3339 timestamp parsed at boundary; no lexicographic validation alone |
| Observation | Tagged `Value { amount: Decimal, provenance }`, `Missing { reason }`, or `NotApplicable { reason }` |
| Request outcome | Success with matching payload attribution, failure with reason and optional received bytes, or not configured with reason |
| Draft / validated draft | DTO constructor is unrestricted; private validation constructor checks all bounds, relationships and hashes before yielding the publication type |
| Read / write capability | Explicit access enum and private write capability; filesystem/index mutation helpers require the capability |
| SEC text selection | Explicit Fetch / IndexOnly enum; no boolean behavior flag |

`Option` denotes genuinely optional source information, not a publication lifecycle. Raw API fields may be missing; published gaps preserve that meaning. Decimal serialization uses strings. Every finite provider number is parsed without an intermediate binary float.

Public read methods return verified DTO copies for inspection/export. A caller can mutate those copies; they remain untrusted if submitted for publication again. Their mutability is not permission to change immutable stored content. Typed investment facts, normalized money/units and gate typestates belong to S2 onward and must have their own constructors.
