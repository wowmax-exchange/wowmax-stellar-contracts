# December 2026 audit: what changed

Fixes for the audit of `contracts/router` at commit
`2cdb2bfcd15e62fc68f55d72b7851902bad5aa99`. Finding numbers are the auditor's.
All eight findings are addressed.

The executor is immutable, so these fixes take effect with a new deployment.
Until then the contract at
`CBMPYAEOGQUJ3LVMFXPN3X4GVNPPEI6FVG6YC7HYBYSN26KODOLUSNPF` is the audited one.
The hash the fixed sources build to is recorded as `executorCandidate` in
[`public/mainnet.contracts.json`](../../public/mainnet.contracts.json).

| Finding | Severity | Change | Tests |
|---|---|---|---|
| **C1** Unused single-route functions | Medium | `swap_soroswap`, `swap_aqua`, `swap_phoenix` and `swap_aqua_then_soroswap` are removed. `swap` and `swap_merge` are the only entry points. | — |
| **C2** Fee-on-transfer input spends leftovers | Minor | `pull_input` compares the contract's balance before and after the pull and requires exactly `amount_in`. | `fee_on_transfer_input_reverts`, `merge_fee_on_transfer_input_reverts`, `fee_on_transfer_attempt_leaves_leftovers_untouched` |
| **C3** Deadline 0 meant "no deadline" | Minor | `deadline` is `Option<u64>`. Only `None` disables it; `0` fails. | `zero_deadline_reverts`, `merge_zero_deadline_reverts`, `no_deadline_reaches_soroswap_as_unlimited`, `plain_u64_deadline_is_still_a_valid_argument`, `no_deadline_is_accepted_by_every_venue` |
| **C4** Zero-weight branch accepted | Minor | `swap` and `swap_merge` revert if any `parts` is 0, whatever its position. | `zero_weight_{first,last,only}_strand_reverts`, `merge_zero_weight_{first,last,only}_fill_reverts` |
| **C5** Unused `pool` in `swap_aqua` | Minor | Removed with the function. | — |
| **C6** Legacy and wrong comments | Minor | Entry point, struct and helper descriptions rewritten; stage labels and "proven on mainnet" removed. | — |
| **T1** Aquarius and Phoenix untested | Medium | New suite `test_venues.rs` against the real contracts of all three venues in one environment. | see below |
| **O1** Toolchain pinned only in CI | Minor | `rust-toolchain.toml` pins Rust 1.95.0. The Makefiles build with `--locked` and refuse any Stellar CLI other than 26.0.0 and any Rust other than 1.95.0, which also covers a machine without rustup. `make verify-wasm` runs the same hash check as CI. | — |

R1, tokens with their own transfer rules, is inherent to the design and is now
described in the [README](../../README.md#tokens-with-their-own-transfer-rules).

## Notes

**The deadline encoding does not change.** Soroban encodes a present
`Option<u64>` as the bare `u64`, so a client that sends a plain `u64` builds
the same call as before. Only a client that relied on sending `0` is affected,
and it now gets a revert.

**Two checks went away with C4.** With every weight at least 1, a sum of
weights cannot be zero, so `total parts zero` and `stage parts zero` had become
unreachable.

**What the venue suite covers.** Soroswap, Aquarius and Phoenix pools over the
same three tokens, through both entry points: each venue alone in both
directions; every ordered pair of venues as a two-hop route; a split over all
three; a fan-out, fan-in and second fan-out over all three. Each output must
equal what the venues themselves quoted, the user must pay exactly
`amount_in`, and the executor must end with nothing. Negative cases: a minimum
one unit above the quote on every venue, Aquarius tokens of another pair, an
Aquarius pool of three tokens, a Phoenix pool of another pair, an unknown
venue, and Phoenix's own spread cap.

**What it does not cover.** The venue binaries are the ones already in this
repository, not those live on mainnet. `soroban-sdk` is unchanged at 25.3.1.

**`budget_heavy_plan` lifts the test host's limits.** The host charges the
authorizations it records in relaxed-auth mode to a separate budget with the
same ceiling. The audited version of this test ended at 42.1 MB of 41.9 MB
there, and the two balance reads added for C2 made it fail. The plan's own cost
rose by 2% (5.77 to 5.89 million instructions, limit 100 million) and is now
asserted.
