#![no_std]
//! WOWMAX Stellar aggregator — on-chain executor of VFalgo routes.
//!
//! Thin plan executor. All routing intelligence (VFalgo) stays
//! OFF-chain; the contract only executes what it is handed. No VFalgo
//! IP lives here.
//!
//! The plan is UNTRUSTED input: the contract is publicly callable and
//! nothing on-chain ties a plan to the WOWMAX pathfinder, so every guard
//! below assumes an attacker-constructed plan. Venues are likewise
//! untrusted callees. See docs/security/THREAT-MODEL.md.
//!
//! Entry points:
//!   swap        — Vec<Strand>: parallel splits, sequential hops within
//!                 each strand
//!   swap_merge  — Vec<Stage>: topologically-ordered DAG, one swap per
//!                 graph edge (on-chain fan-in)
//!
//! Every refusal carries a code from `Error`, and every successful call
//! publishes one `event::Swap`.
//!
//! No admin, no upgrade path, no contract storage. Replacement is by
//! redeployment.

use soroban_sdk::auth::{ContractContext, InvokerContractAuthEntry, SubContractInvocation};
use soroban_sdk::Map;
use soroban_sdk::{
    contract, contractimpl, contracttype, panic_with_error, symbol_short, token, vec, Address,
    BytesN, Env, IntoVal, Symbol, Val, Vec,
};

mod error;
pub mod event;
pub use error::Error;

/// One edge of a route: a single swap on one venue. Flat struct (all
/// fields present); the off-chain planner fills the fields the venue uses
/// and leaves the rest as placeholders (empty Vec, zero BytesN, any valid
/// Address), which the contract does not read.
///   venue 0 = Soroswap: pool, soroswap_router, soroswap_path
///   venue 1 = Aquarius: aqua_router, aqua_pool_tokens, aqua_pool_index
///   venue 2 = Phoenix:  pool
#[contracttype]
#[derive(Clone)]
pub struct Hop {
    pub venue: u32,
    pub pool: Address,
    pub token_in: Address,
    pub token_out: Address,
    pub aqua_router: Address,
    pub aqua_pool_tokens: Vec<Address>,
    pub aqua_pool_index: BytesN<32>,
    pub soroswap_router: Address,
    pub soroswap_path: Vec<Address>,
}

/// One parallel branch of the split. `parts` is the branch's weight and
/// must be positive: strand_in = floor(amount_in * parts / total_parts),
/// and the last strand takes the remainder. `hops` runs sequentially
/// (multi-hop) within the branch.
#[contracttype]
#[derive(Clone)]
pub struct Strand {
    pub parts: u32,
    pub hops: Vec<Hop>,
}

/// One swap inside a stage: spends a share of the stage's token on one
/// venue. Same per-venue field usage as `Hop`; the input token is the
/// stage's. `parts` is the fill's weight within the stage and must be
/// positive; the last fill takes the rounding remainder.
#[contracttype]
#[derive(Clone)]
pub struct Fill {
    pub venue: u32,
    pub pool: Address,
    pub token_out: Address,
    pub parts: u32,
    pub aqua_router: Address,
    pub aqua_pool_tokens: Vec<Address>,
    pub aqua_pool_index: BytesN<32>,
    pub soroswap_router: Address,
    pub soroswap_path: Vec<Address>,
}

/// One node of the `swap_merge` DAG: everything this call holds of `token`
/// when the stage runs is split across `fills`.
#[contracttype]
#[derive(Clone)]
pub struct Stage {
    pub token: Address,
    pub fills: Vec<Fill>,
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod test_integration;

#[cfg(test)]
mod test_venues;

/// The deadline in the form Soroswap expects. Its router takes a plain u64
/// and compares it against the ledger timestamp, so "no deadline" has to be
/// the furthest representable point. Phoenix takes an Option and receives
/// ours unchanged.
fn soroswap_deadline(deadline: Option<u64>) -> u64 {
    deadline.unwrap_or(u64::MAX)
}

/// Reject non-positive input and negative minimums before any cast or
/// transfer. `amount_in as u128` on a negative i128 wraps to a huge u128
/// (an `as` cast is not covered by overflow-checks), so this guard is the
/// only thing standing between a malformed plan and the Aquarius call.
fn require_amounts(env: &Env, amount_in: i128, amount_out_min: i128) {
    if amount_in <= 0 {
        panic_with_error!(env, Error::AmountInNotPositive);
    }
    if amount_out_min < 0 {
        panic_with_error!(env, Error::AmountOutMinNegative);
    }
}

/// Enforce the deadline here rather than relying on the venues: Aquarius'
/// `swap_chained` takes none. `None` is the only way to ask for no
/// deadline. `Some(0)` is a time in the past and fails like any other.
fn require_deadline(env: &Env, deadline: Option<u64>) {
    if let Some(d) = deadline {
        if env.ledger().timestamp() > d {
            panic_with_error!(env, Error::DeadlinePassed);
        }
    }
}

/// Pull `amount` of `token` from the user and require that exactly that
/// much arrived. A fee-on-transfer token credits less than it was asked to
/// move, and the venue would then be handed the missing part out of whatever
/// the contract already held of that token.
fn pull_input(env: &Env, token: &Address, user: &Address, contract: &Address, amount: i128) {
    let client = token::Client::new(env, token);
    let before: i128 = client.balance(contract);
    client.transfer(user, contract, &amount);
    if client.balance(contract) - before != amount {
        panic_with_error!(env, Error::InputNotReceived);
    }
}

/// A venue may pull at most the amount the contract pre-authorized, but
/// nothing forces it to pull anything at all. If it under-consumes, the
/// input silently stays in the contract. Requiring exact consumption turns
/// that into a revert instead of a stranded balance.
fn require_consumed(env: &Env, token: &Address, contract: &Address, before: i128, expected: i128) {
    let after: i128 = token::Client::new(env, token).balance(contract);
    if before - after != expected {
        panic_with_error!(env, Error::InputNotConsumed);
    }
}

/// A hop's `soroswap_path` and `aqua_pool_tokens` are untrusted plan data.
/// The pre-authorized transfer already pins which token, and how much, the
/// venue may pull, so a wrong path cannot move unpaid funds — but it could
/// send the venue down a route whose endpoints disagree with what this hop
/// claims to swap. Pin both endpoints (and, for Soroswap, the exact
/// two-token shape the off-chain planner always emits) so the plan cannot
/// desync the venue call from the accounting around it.
fn require_soroswap_path(
    env: &Env,
    path: &Vec<Address>,
    token_in: &Address,
    token_out: &Address,
) {
    if path.len() != 2
        || path.get(0).unwrap() != token_in.clone()
        || path.get(1).unwrap() != token_out.clone()
    {
        panic_with_error!(env, Error::SoroswapPathMismatch);
    }
}

fn require_aqua_tokens(
    env: &Env,
    tokens: &Vec<Address>,
    token_in: &Address,
    token_out: &Address,
) {
    if tokens.len() != 2 {
        panic_with_error!(env, Error::AquariusPoolNotPair);
    }
    let a = tokens.get(0).unwrap();
    let b = tokens.get(1).unwrap();
    let ti = token_in.clone();
    let to = token_out.clone();
    // Order is pool-defined, so accept either arrangement of the pair.
    if !((a == ti && b == to) || (a == to && b == ti)) {
        panic_with_error!(env, Error::AquariusTokensMismatch);
    }
}

/// The end-to-end input and output token must differ: both entry points
/// measure the contract's token_out balance delta, and a self-swap would
/// fold the pulled input into that delta.
fn require_distinct(env: &Env, token_in: &Address, token_out: &Address) {
    if token_in == token_out {
        panic_with_error!(env, Error::SameToken);
    }
}

#[contract]
pub struct WowmaxAggregator;

#[contractimpl]
impl WowmaxAggregator {
    /// Execute a split route in one call: parallel strands, each with
    /// sequential hops, across any mix of Soroswap, Aquarius and Phoenix.
    ///
    /// strand_in = floor(amount_in * parts / total_parts); the last strand
    /// takes the remainder, so the split sums to amount_in exactly. A
    /// strand with parts == 0 is rejected. Within a strand, each hop
    /// consumes what the previous hop delivered.
    ///
    /// `deadline` is a ledger timestamp in seconds; None means no deadline.
    /// `amount_out_min` applies to the summed output of all strands. The
    /// user is paid the token_out the contract gained during the call, and
    /// that amount is returned.
    pub fn swap(
        env: Env,
        user: Address,
        token_in: Address,
        token_out: Address,
        amount_in: i128,
        amount_out_min: i128,
        deadline: Option<u64>,
        plan: Vec<Strand>,
    ) -> i128 {
        user.require_auth();
        require_amounts(&env, amount_in, amount_out_min);
        require_distinct(&env, &token_in, &token_out);
        require_deadline(&env, deadline);
        let contract = env.current_contract_address();

        let n = plan.len();
        if n == 0 {
            panic_with_error!(&env, Error::EmptyPlan);
        }

        let out_before: i128 = token::Client::new(&env, &token_out).balance(&contract);

        // Pull the whole input once.
        pull_input(&env, &token_in, &user, &contract, amount_in);

        // Sum parts. A zero weight asks for no share, so it is a malformed
        // plan; as the last strand it would still be handed the rounding
        // remainder.
        let mut total_parts: i128 = 0;
        let mut i = 0u32;
        while i < n {
            let parts = plan.get(i).unwrap().parts;
            if parts == 0 {
                panic_with_error!(&env, Error::ZeroWeight);
            }
            total_parts += parts as i128;
            i += 1;
        }

        // Execute strands.
        let mut allocated: i128 = 0;
        let mut s = 0u32;
        while s < n {
            let strand = plan.get(s).unwrap();
            let strand_in: i128 = if s == n - 1 {
                amount_in - allocated
            } else {
                (amount_in * (strand.parts as i128)) / total_parts
            };
            allocated += strand_in;

            // Sequential hops; each consumes the previous hop's output.
            let hops = strand.hops;
            let hn = hops.len();
            if hn == 0 {
                panic_with_error!(&env, Error::EmptyBranch);
            }
            let mut hop_in: i128 = strand_in;
            let mut h = 0u32;
            while h < hn {
                let hop = hops.get(h).unwrap();

                // Token continuity. Without these three checks a plan may
                // name any token in `hop.token_in` and the contract would
                // spend whatever it happens to hold of it (another
                // strand's proceeds, or residue) instead of this hop's
                // input.
                if hop.token_in == hop.token_out {
                    panic_with_error!(&env, Error::SameTokenHop);
                }
                if h == 0 {
                    if hop.token_in != token_in {
                        panic_with_error!(&env, Error::WrongFirstToken);
                    }
                } else if hop.token_in != hops.get(h - 1).unwrap().token_out {
                    panic_with_error!(&env, Error::BrokenHopChain);
                }
                if h == hn - 1 && hop.token_out != token_out {
                    panic_with_error!(&env, Error::WrongLastToken);
                }

                // Measure what the venue actually delivered AND that it
                // took exactly what it was given.
                let hop_before: i128 =
                    token::Client::new(&env, &hop.token_out).balance(&contract);
                let src_before: i128 =
                    token::Client::new(&env, &hop.token_in).balance(&contract);
                if hop.venue == 0 {
                    exec_soroswap_edge(
                        &env, &contract, &hop.soroswap_router, &hop.pool, &hop.token_in,
                        &hop.token_out, hop_in, &hop.soroswap_path, deadline,
                    );
                } else if hop.venue == 1 {
                    exec_aqua_edge(
                        &env, &contract, &hop.aqua_router, &hop.aqua_pool_tokens,
                        &hop.aqua_pool_index, &hop.token_in, &hop.token_out, hop_in,
                    );
                } else if hop.venue == 2 {
                    exec_phoenix_edge(&env, &contract, &hop.pool, &hop.token_in, hop_in, deadline);
                } else {
                    panic_with_error!(&env, Error::UnknownVenue);
                }
                require_consumed(&env, &hop.token_in, &contract, src_before, hop_in);
                let hop_after: i128 =
                    token::Client::new(&env, &hop.token_out).balance(&contract);
                let out: i128 = hop_after - hop_before;
                if out <= 0 {
                    panic_with_error!(&env, Error::NoOutput);
                }
                hop_in = out;
                h += 1;
            }
            s += 1;
        }

        // Atomic slippage guard on the token_out actually gained by this
        // call, summed across every strand.
        let out_after: i128 = token::Client::new(&env, &token_out).balance(&contract);
        let total_out: i128 = out_after - out_before;
        if total_out <= 0 {
            panic_with_error!(&env, Error::NoOutput);
        }
        if total_out < amount_out_min {
            panic_with_error!(&env, Error::AmountOutMinNotMet);
        }

        // Forward all proceeds to the user.
        token::Client::new(&env, &token_out).transfer(&contract, &user, &total_out);
        event::Swap {
            user,
            token_in,
            token_out,
            amount_in,
            amount_out_min,
            amount_out: total_out,
            entry_point: symbol_short!("swap"),
        }
        .publish(&env);
        total_out
    }

    /// Execute a route given as a topologically-ordered DAG of stages, across
    /// any mix of Soroswap, Aquarius and Phoenix. Each stage takes all of its
    /// token that this call has pulled or produced so far and not yet spent,
    /// and splits it across its fills, one venue swap per fill. Branches that
    /// meet in the same token are therefore pooled and swapped once.
    /// Balances the contract held before the call are never spent.
    ///
    /// fill_in = floor(stage_amount * parts / total_parts); the last fill
    /// takes the remainder. A fill with parts == 0 is rejected.
    ///
    /// Every token other than token_out must end the call fully consumed.
    /// `deadline`, `amount_out_min`, the payout and the return value work as
    /// in `swap`.
    pub fn swap_merge(
        env: Env,
        user: Address,
        token_in: Address,
        token_out: Address,
        amount_in: i128,
        amount_out_min: i128,
        deadline: Option<u64>,
        stages: Vec<Stage>,
    ) -> i128 {
        user.require_auth();
        require_amounts(&env, amount_in, amount_out_min);
        require_distinct(&env, &token_in, &token_out);
        require_deadline(&env, deadline);
        let contract = env.current_contract_address();

        let n = stages.len();
        if n == 0 {
            panic_with_error!(&env, Error::EmptyPlan);
        }

        // Net-of-dust: measure token_out gained by THIS call.
        let out_before: i128 = token::Client::new(&env, &token_out).balance(&contract);

        // Pull the whole input once.
        pull_input(&env, &token_in, &user, &contract, amount_in);

        // Current-call provenance. Only tokens this call pulled in or
        // produced may be spent; the contract's pre-existing balances are
        // invisible to the plan. Without this a crafted stage list could
        // name any token the contract happens to hold and hand it to an
        // attacker-controlled "venue" through the pre-authorized transfer.
        let mut avail: Map<Address, i128> = Map::new(&env);
        avail.set(token_in.clone(), amount_in);

        let mut si = 0u32;
        while si < n {
            let stage = stages.get(si).unwrap();
            let stage_token = stage.token.clone();

            let bal: i128 = avail.get(stage_token.clone()).unwrap_or(0);
            if bal <= 0 {
                panic_with_error!(&env, Error::StageTokenNotHeld);
            }

            let fills = stage.fills;
            let fcount = fills.len();
            if fcount == 0 {
                panic_with_error!(&env, Error::EmptyBranch);
            }

            let mut total_parts: i128 = 0;
            let mut fi = 0u32;
            while fi < fcount {
                // Same rule as in `swap`: no zero-weight branches.
                let parts = fills.get(fi).unwrap().parts;
                if parts == 0 {
                    panic_with_error!(&env, Error::ZeroWeight);
                }
                total_parts += parts as i128;
                fi += 1;
            }

            let mut allocated: i128 = 0;
            fi = 0u32;
            while fi < fcount {
                let fill = fills.get(fi).unwrap();
                let fill_in: i128 = if fi == fcount - 1 {
                    bal - allocated
                } else {
                    (bal * (fill.parts as i128)) / total_parts
                };
                allocated += fill_in;

                if fill.token_out == stage_token {
                    panic_with_error!(&env, Error::SameTokenHop);
                }
                // A fill that receives nothing is a malformed plan (a split
                // too fine for the pooled amount), not a no-op to skip
                // silently. `swap` rejects the equivalent hop too.
                if fill_in <= 0 {
                    panic_with_error!(&env, Error::ShareRoundsToZero);
                }
                {
                    let src_before: i128 =
                        token::Client::new(&env, &stage_token).balance(&contract);
                    let dst_before: i128 =
                        token::Client::new(&env, &fill.token_out).balance(&contract);
                    if fill.venue == 0 {
                        exec_soroswap_edge(
                            &env, &contract, &fill.soroswap_router, &fill.pool,
                            &stage_token, &fill.token_out, fill_in, &fill.soroswap_path, deadline,
                        );
                    } else if fill.venue == 1 {
                        exec_aqua_edge(
                            &env, &contract, &fill.aqua_router, &fill.aqua_pool_tokens,
                            &fill.aqua_pool_index, &stage_token, &fill.token_out, fill_in,
                        );
                    } else if fill.venue == 2 {
                        exec_phoenix_edge(
                            &env, &contract, &fill.pool, &stage_token, fill_in, deadline,
                        );
                    } else {
                        panic_with_error!(&env, Error::UnknownVenue);
                    }
                    require_consumed(&env, &stage_token, &contract, src_before, fill_in);
                    let dst_after: i128 =
                        token::Client::new(&env, &fill.token_out).balance(&contract);
                    let produced: i128 = dst_after - dst_before;
                    if produced <= 0 {
                        panic_with_error!(&env, Error::NoOutput);
                    }
                    let src_left: i128 = avail.get(stage_token.clone()).unwrap_or(0) - fill_in;
                    avail.set(stage_token.clone(), src_left);
                    let dst_have: i128 = avail.get(fill.token_out.clone()).unwrap_or(0);
                    avail.set(fill.token_out.clone(), dst_have + produced);
                }
                fi += 1;
            }
            si += 1;
        }

        // Nothing this call created may be left behind: every tracked
        // token other than token_out must be fully consumed. A dead-end
        // stage is a malformed plan, not a donation to the contract.
        let keys = avail.keys();
        let kn = keys.len();
        let mut ki = 0u32;
        while ki < kn {
            let k = keys.get(ki).unwrap();
            if k != token_out && avail.get(k.clone()).unwrap_or(0) != 0 {
                panic_with_error!(&env, Error::UnspentToken);
            }
            ki += 1;
        }

        // Pay out the token_out the contract ACTUALLY gained during this
        // call, not merely the amount the availability map accounted for.
        // A venue may deliver token_out outside a fill's declared
        // destination — a rebate, a settlement transfer, or simple
        // misbehaviour — and that delta belongs to this caller. Paying the
        // tracked figure instead would leave the difference in an
        // immutable contract with no way to ever recover it.
        //
        // This cannot reach a pre-existing balance: out_before is sampled
        // before the input is pulled, so the delta covers only value that
        // arrived during this call. The tracked figure is kept as a
        // lower-bound consistency check on the accounting.
        let tracked_out: i128 = avail.get(token_out.clone()).unwrap_or(0);
        let out_after: i128 = token::Client::new(&env, &token_out).balance(&contract);
        let actual_out: i128 = out_after - out_before;
        if actual_out < tracked_out {
            panic_with_error!(&env, Error::AccountingMismatch);
        }
        if actual_out <= 0 {
            panic_with_error!(&env, Error::NoOutput);
        }
        if actual_out < amount_out_min {
            panic_with_error!(&env, Error::AmountOutMinNotMet);
        }

        token::Client::new(&env, &token_out).transfer(&contract, &user, &actual_out);
        event::Swap {
            user,
            token_in,
            token_out,
            amount_in,
            amount_out_min,
            amount_out: actual_out,
            entry_point: Symbol::new(&env, "swap_merge"),
        }
        .publish(&env);
        actual_out
    }
}

// ----- internal per-venue edge executors (no user pull / no forward) -----
// Each authorizes the venue's pull of exactly `amount_in` of `token_in`
// (recipient: Soroswap -> pool, Aquarius -> its router, Phoenix -> pool) and
// invokes the swap. They return nothing and ignore the figure the venue
// reports: the caller measures what was consumed and delivered from the
// contract's own balances. No per-hop minimum is passed to any venue, since
// amount_out_min is enforced once on the total.

fn exec_soroswap_edge(
    env: &Env,
    contract: &Address,
    router: &Address,
    pool: &Address,
    token_in: &Address,
    token_out: &Address,
    amount_in: i128,
    path: &Vec<Address>,
    deadline: Option<u64>,
) {
    if amount_in <= 0 {
        panic_with_error!(env, Error::ShareRoundsToZero);
    }
    require_soroswap_path(env, path, token_in, token_out);
    let transfer_args: Vec<Val> = vec![
        env,
        contract.into_val(env),
        pool.into_val(env),
        amount_in.into_val(env),
    ];
    env.authorize_as_current_contract(vec![
        env,
        InvokerContractAuthEntry::Contract(SubContractInvocation {
            context: ContractContext {
                contract: token_in.clone(),
                fn_name: symbol_short!("transfer"),
                args: transfer_args,
            },
            sub_invocations: vec![env],
        }),
    ]);
    let args: Vec<Val> = vec![
        env,
        amount_in.into_val(env),
        0i128.into_val(env),
        path.into_val(env),
        contract.into_val(env),
        soroswap_deadline(deadline).into_val(env),
    ];
    let amounts: Vec<i128> =
        env.invoke_contract(router, &Symbol::new(env, "swap_exact_tokens_for_tokens"), args);
    if amounts.is_empty() {
        panic_with_error!(env, Error::EmptyVenueResponse);
    }
}

fn exec_aqua_edge(
    env: &Env,
    contract: &Address,
    aqua_router: &Address,
    pool_tokens: &Vec<Address>,
    pool_index: &BytesN<32>,
    token_in: &Address,
    token_out: &Address,
    amount_in: i128,
) {
    if amount_in <= 0 {
        panic_with_error!(env, Error::ShareRoundsToZero);
    }
    require_aqua_tokens(env, pool_tokens, token_in, token_out);
    let transfer_args: Vec<Val> = vec![
        env,
        contract.into_val(env),
        aqua_router.into_val(env),
        amount_in.into_val(env),
    ];
    env.authorize_as_current_contract(vec![
        env,
        InvokerContractAuthEntry::Contract(SubContractInvocation {
            context: ContractContext {
                contract: token_in.clone(),
                fn_name: symbol_short!("transfer"),
                args: transfer_args,
            },
            sub_invocations: vec![env],
        }),
    ]);
    let hop: Vec<Val> = vec![
        env,
        pool_tokens.into_val(env),
        pool_index.into_val(env),
        token_out.into_val(env),
    ];
    let swaps_chain: Vec<Val> = vec![env, hop.into_val(env)];
    let args: Vec<Val> = vec![
        env,
        contract.into_val(env),
        swaps_chain.into_val(env),
        token_in.into_val(env),
        (amount_in as u128).into_val(env),
        0u128.into_val(env),
    ];
    let _reported: u128 =
        env.invoke_contract(aqua_router, &Symbol::new(env, "swap_chained"), args);
}

fn exec_phoenix_edge(
    env: &Env,
    contract: &Address,
    pool: &Address,
    token_in: &Address,
    amount_in: i128,
    deadline: Option<u64>,
) {
    if amount_in <= 0 {
        panic_with_error!(env, Error::ShareRoundsToZero);
    }
    let transfer_args: Vec<Val> = vec![
        env,
        contract.into_val(env),
        pool.into_val(env),
        amount_in.into_val(env),
    ];
    env.authorize_as_current_contract(vec![
        env,
        InvokerContractAuthEntry::Contract(SubContractInvocation {
            context: ContractContext {
                contract: token_in.clone(),
                fn_name: symbol_short!("transfer"),
                args: transfer_args,
            },
            sub_invocations: vec![env],
        }),
    ]);
    // pool.swap(sender, offer_asset, offer_amount,
    //           ask_asset_min_amount: Option<i128>,
    //           max_spread_bps:       Option<i64>,
    //           deadline:             Option<u64>,
    //           max_allowed_fee_bps:  Option<i64>) -> i128
    // An empty max_spread_bps does not lift the spread limit: the pool then
    // applies the cap from its own configuration, and a swap that moves the
    // price further than that reverts inside the pool.
    let none_val: Val = ().into_val(env);
    let args: Vec<Val> = vec![
        env,
        contract.into_val(env),
        token_in.into_val(env),
        amount_in.into_val(env),
        none_val,               // ask_asset_min_amount
        none_val,               // max_spread_bps
        deadline.into_val(env), // deadline
        none_val,               // max_allowed_fee_bps
    ];
    let _reported: i128 = env.invoke_contract(pool, &Symbol::new(env, "swap"), args);
}
