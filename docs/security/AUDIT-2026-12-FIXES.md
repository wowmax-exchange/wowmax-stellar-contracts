# December 2026 audit: what changed

Fixes for the audit of `contracts/router` at commit
`2cdb2bfcd15e62fc68f55d72b7851902bad5aa99`. Finding numbers are the auditor's.
All eight findings are addressed. Two gaps we had declared ourselves, missing
events and untyped errors, are closed in the same release, in a commit of
their own.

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
| **T1** Aquarius and Phoenix untested | Medium | New suite `test_venues.rs` against the real contracts of all three venues in one environment, and a separate crate, `contracts/mainnet-tests`, against the binaries live on mainnet. | see below |
| **O1** Toolchain pinned only in CI | Minor | `rust-toolchain.toml` pins Rust 1.95.0. The Makefiles build with `--locked` and refuse any Stellar CLI other than 26.0.0 and any Rust other than 1.95.0, which also covers a machine without rustup. `make verify-wasm` runs the same hash check as CI. | — |

R1, tokens with their own transfer rules, is inherent to the design and is now
described in the [README](../../README.md#tokens-with-their-own-transfer-rules).

## Events and typed errors

These are not audit findings. They were listed as open items in
[SECURITY.md](../../SECURITY.md) and as Repudiate.1 and Repudiate.2 in the
[threat model](THREAT-MODEL.md).

- **Errors.** Every `panic!` is now `panic_with_error!` with a code from
  `error.rs`. Conditions and their order are the same; the two checks of a
  Soroswap path became one. In the audited wasm every refusal looked alike to
  the caller, `Error(Context, InvalidAction)`. Codes start at 7000 because a
  venue's or token's own error reaches the caller unchanged, and the venues use
  codes below 3000.
- **Event.** One `swap` event per successful call, published after the payout.
  It reads nothing back and changes no accounting.
- **Cost.** On real pools the wasm uses 0.4–1.1% more CPU than with the audit
  fixes alone, and the event adds about 350 bytes.
- **Tests.** `every_refusal_has_its_own_code` reaches all 24 codes,
  `venue_and_token_errors_keep_their_own_codes` checks the ranges stay apart,
  `swap_event_has_the_documented_shape` and `merge_event_names_its_entry_point`
  pin the event, and every route in `test_venues.rs` checks it.

## Notes

**The deadline encoding does not change.** Soroban encodes a present
`Option<u64>` as the bare `u64`, so a client that sends a plain `u64` builds
the same call as before. Only a client that relied on sending `0` is affected,
and it now gets a revert.

**Two checks went away with C4.** With every weight at least 1, a sum of
weights cannot be zero, so the `total parts zero` and `stage parts zero` checks
had become unreachable.

**What the venue suite covers.** Soroswap, Aquarius and Phoenix pools over the
same three tokens, through both entry points: each venue alone in both
directions; every ordered pair of venues as a two-hop route; a split over all
three; a fan-out, fan-in and second fan-out over all three. Each output must
equal what the venues themselves quoted, the user must pay exactly
`amount_in`, and the executor must end with nothing. Negative cases: a minimum
one unit above the quote on every venue, Aquarius tokens of another pair, an
Aquarius pool of three tokens, a Phoenix pool of another pair, an unknown
venue, and Phoenix's own spread cap.

**What the mainnet suite adds.** The binaries `test_venues.rs` uses are older
than the live ones, so `contracts/mainnet-tests` repeats the routes with the
router wasm as built against the binaries fetched from mainnet on 2026-12-31. It
covers all three kinds of Aquarius pool, both Phoenix pool versions in use, and
the Aquarius release that is due from 2027-01-01, step by step, since swaps land
between its transactions. The live Aquarius contracts need protocol 29, so
the crate is a workspace of its own with soroban-sdk 29.0.1; the contracts stay
on 25.3.1. Sources and digests are in its
[README](../../contracts/mainnet-tests/README.md).

**`budget_heavy_plan` lifts the test host's limits.** The host charges the
authorizations it records in relaxed-auth mode to a separate budget with the
same ceiling. The audited version of this test ended at 42.1 MB of 41.9 MB
there, and the two balance reads added for C2 made it fail. The plan's own cost
rose by 2% (5.77 to 5.90 million instructions, limit 100 million) and is now
asserted.
