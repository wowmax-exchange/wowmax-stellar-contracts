#![cfg(test)]
//! Router test suite.
//!
//! These tests exercise the plan executor itself — the splitter, the hop
//! chain, token continuity and the balance-delta accounting — against a
//! mock venue that speaks the Soroswap router interface. Most of them mock
//! auth entirely, so what is under test is the executor's arithmetic and its
//! guards. The auth subtree is covered by the last section of this file and
//! by the real-venue suites, `test_integration.rs` and `test_venues.rs`.
//!
//! The mock deliberately supports lying: `report_bonus` makes it report a
//! larger output than it actually delivers, which is how `inflated_report_
//! is_ignored` proves the contract trusts its own balance delta.

extern crate std;

use soroban_sdk::testutils::{Address as _, Events as _, Ledger as _};
use soroban_sdk::{
    contract, contractimpl, map, symbol_short, token, vec, Address, BytesN, Env, Error, Event as _,
    IntoVal, Map, Symbol, Val, Vec,
};

use crate::Error as E;
use crate::{event, Fill, Hop, Stage, Strand, WowmaxAggregator, WowmaxAggregatorClient};

// ----------------------------- mock venue -----------------------------

#[contract]
pub struct MockVenue;

#[contractimpl]
impl MockVenue {
    /// `num`/`den` is the exchange rate, `report_bonus` is added to the
    /// REPORTED output without being delivered.
    pub fn init(env: Env, pool: Address, num: i128, den: i128, report_bonus: i128) {
        env.storage().instance().set(&symbol_short!("pool"), &pool);
        env.storage().instance().set(&symbol_short!("num"), &num);
        env.storage().instance().set(&symbol_short!("den"), &den);
        env.storage().instance().set(&symbol_short!("bonus"), &report_bonus);
        env.storage().instance().set(&symbol_short!("mode"), &0u32);
    }

    /// The deadline the venue was handed on its most recent swap.
    pub fn last_deadline(env: Env) -> u64 {
        env.storage().instance().get(&symbol_short!("lastdl")).unwrap_or(0u64)
    }

    /// Hostile behaviour switch.
    /// 0 = honest, 1 = deliver output but never pull the input,
    /// 2 = pull only part of the authorized input,
    /// 3 = honest, but report no amounts at all.
    pub fn set_mode(env: Env, mode: u32) {
        env.storage().instance().set(&symbol_short!("mode"), &mode);
    }

    /// When a swap's declared output equals `trigger_out`, also push
    /// `side_amount` of `side_token` to the caller out of the venue's own
    /// balance — a rebate, an extra settlement leg, or plain misbehaviour.
    pub fn set_side_output(env: Env, trigger_out: Address, side_token: Address, side_amount: i128) {
        env.storage().instance().set(&symbol_short!("trigout"), &trigger_out);
        env.storage().instance().set(&symbol_short!("sidetkn"), &side_token);
        env.storage().instance().set(&symbol_short!("sideamt"), &side_amount);
    }

    pub fn swap_exact_tokens_for_tokens(
        env: Env,
        amount_in: i128,
        _amount_out_min: i128,
        path: Vec<Address>,
        to: Address,
        deadline: u64,
    ) -> Vec<i128> {
        env.storage().instance().set(&symbol_short!("lastdl"), &deadline);
        let pool: Address = env.storage().instance().get(&symbol_short!("pool")).unwrap();
        let num: i128 = env.storage().instance().get(&symbol_short!("num")).unwrap();
        let den: i128 = env.storage().instance().get(&symbol_short!("den")).unwrap();
        let bonus: i128 = env.storage().instance().get(&symbol_short!("bonus")).unwrap();

        let token_in = path.get(0).unwrap();
        let token_out = path.last().unwrap();

        let mode: u32 = env
            .storage()
            .instance()
            .get(&symbol_short!("mode"))
            .unwrap_or(0u32);

        // Pull the input exactly as the real router does — unless we are
        // told to misbehave.
        if mode == 0 || mode == 3 {
            token::Client::new(&env, &token_in).transfer(&to, &pool, &amount_in);
        } else if mode == 2 {
            let partial = amount_in / 2;
            token::Client::new(&env, &token_in).transfer(&to, &pool, &partial);
        }

        let delivered = amount_in * num / den;
        token::StellarAssetClient::new(&env, &token_out).mint(&to, &delivered);

        let trigger: Option<Address> = env.storage().instance().get(&symbol_short!("trigout"));
        if trigger == Some(token_out.clone()) {
            let side_token: Address =
                env.storage().instance().get(&symbol_short!("sidetkn")).unwrap();
            let side_amount: i128 =
                env.storage().instance().get(&symbol_short!("sideamt")).unwrap();
            let me = env.current_contract_address();
            token::Client::new(&env, &side_token).transfer(&me, &to, &side_amount);
        }

        if mode == 3 {
            return vec![&env];
        }
        vec![&env, amount_in, delivered + bonus]
    }
}

// ------------------------------- harness ------------------------------

struct Fixture {
    env: Env,
    client: WowmaxAggregatorClient<'static>,
    user: Address,
    token_a: Address,
    token_b: Address,
    venue: Address,
    /// The address the venue pulls token_in INTO. It must match the
    /// `pool` field of the Hop, because that is exactly what the
    /// contract pre-authorizes via `authorize_as_current_contract`.
    pool: Address,
}

fn setup(num: i128, den: i128, report_bonus: i128) -> Fixture {
    let env = Env::default();
    // The mock venue mints token_out to the aggregator deep inside the
    // call stack (SAC admin auth), which plain `mock_all_auths` rejects
    // as "not tied to the root invocation". The auth subtree has its own
    // tests; here we test the executor's arithmetic.
    env.mock_all_auths_allowing_non_root_auth();
    env.ledger().set_timestamp(1_000_000);

    let admin = Address::generate(&env);
    let user = Address::generate(&env);
    let pool = Address::generate(&env);

    let token_a = env.register_stellar_asset_contract_v2(admin.clone()).address();
    let token_b = env.register_stellar_asset_contract_v2(admin.clone()).address();

    let venue = env.register(MockVenue, ());
    MockVenueClient::new(&env, &venue).init(&pool, &num, &den, &report_bonus);

    let contract_id = env.register(WowmaxAggregator, ());
    let client = WowmaxAggregatorClient::new(&env, &contract_id);

    token::StellarAssetClient::new(&env, &token_a).mint(&user, &1_000_000i128);

    Fixture { env, client, user, token_a, token_b, venue, pool }
}

/// A single-hop strand on the mock venue (venue = 0, Soroswap interface).
fn hop(
    env: &Env,
    venue: &Address,
    pool: &Address,
    token_in: &Address,
    token_out: &Address,
) -> Hop {
    Hop {
        venue: 0,
        pool: pool.clone(),
        token_in: token_in.clone(),
        token_out: token_out.clone(),
        aqua_router: venue.clone(),
        aqua_pool_tokens: vec![env],
        aqua_pool_index: BytesN::from_array(env, &[0u8; 32]),
        soroswap_router: venue.clone(),
        soroswap_path: vec![env, token_in.clone(), token_out.clone()],
    }
}

fn strand(parts: u32, hops: Vec<Hop>) -> Strand {
    Strand { parts, hops }
}

// -------------------------------- tests -------------------------------

#[test]
fn single_strand_happy_path() {
    let f = setup(2, 1, 0); // 2x
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];

    let out = f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1_900i128, &Some(2_000_000u64), &plan,
    );

    assert_eq!(out, 2_000);
    assert_eq!(token::Client::new(&f.env, &f.token_b).balance(&f.user), 2_000);
}

#[test]
fn split_respects_parts_and_remainder() {
    let f = setup(1, 1, 0); // 1:1, so outputs mirror the split exactly
    let h = hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b);
    let plan = vec![
        &f.env,
        strand(3, vec![&f.env, h.clone()]),
        strand(1, vec![&f.env, h.clone()]),
    ];

    // 1001 split 3:1 -> floor(1001*3/4) = 750, remainder 251.
    let out = f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_001i128, &1_001i128, &Some(2_000_000u64), &plan,
    );

    assert_eq!(out, 1_001, "the split must sum to amount_in exactly");
}

#[test]
fn inflated_report_is_ignored() {
    // The venue reports +5_000 more than it delivers. The contract must
    // forward the delivered amount, not the reported one.
    let f = setup(1, 1, 5_000);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];

    let out = f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1_000i128, &Some(2_000_000u64), &plan,
    );

    assert_eq!(out, 1_000, "output must come from the balance delta");
    assert_eq!(token::Client::new(&f.env, &f.token_b).balance(&f.user), 1_000);
}

#[test]
#[should_panic(expected = "Error(Contract, #7033)")] // AmountOutMinNotMet
fn slippage_guard_reverts() {
    let f = setup(1, 1, 0);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1_001i128, &Some(2_000_000u64), &plan,
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #7015)")] // WrongFirstToken
fn plan_must_start_at_token_in() {
    let f = setup(1, 1, 0);
    // Hop claims token_b as its input while the call declares token_a.
    let bad = hop(&f.env, &f.venue, &f.pool, &f.token_b, &f.token_a);
    let plan = vec![&f.env, strand(1, vec![&f.env, bad])];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #7017)")] // WrongLastToken
fn plan_must_end_at_token_out() {
    let f = setup(1, 1, 0);
    let token_c = env_token(&f.env);
    let bad = hop(&f.env, &f.venue, &f.pool, &f.token_a, &token_c);
    let plan = vec![&f.env, strand(1, vec![&f.env, bad])];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #7010)")] // EmptyPlan
fn empty_plan_reverts() {
    let f = setup(1, 1, 0);
    let plan: Vec<Strand> = vec![&f.env];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #7001)")] // AmountInNotPositive
fn non_positive_amount_reverts() {
    let f = setup(1, 1, 0);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &0i128, &0i128, &Some(2_000_000u64), &plan,
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #7003)")] // SameToken
fn self_swap_reverts() {
    let f = setup(1, 1, 0);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_a)]),
    ];
    f.client.swap(
        &f.user, &f.token_a, &f.token_a, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #7004)")] // DeadlinePassed
fn expired_deadline_reverts() {
    let f = setup(1, 1, 0);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];
    // ledger timestamp is 1_000_000 in the fixture
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(999_999u64), &plan,
    );
}

/// Prints the CPU/memory budget consumed by a deliberately heavy plan
/// (4 strands x 2 hops = 8 venue calls), so the cost of balance-delta
/// accounting can be followed over time, and checks it against the limits
/// the SDK applies to a test by default. Run with
/// `cargo test -- --nocapture`.
///
/// The limits are lifted for the call and asserted afterwards because the
/// test host charges its own bookkeeping (the recorded authorizations of a
/// relaxed-auth run) to a separate budget with the same ceiling, and this
/// plan fills that one long before its own.
#[test]
fn budget_heavy_plan() {
    const CPU_LIMIT: u64 = 100_000_000;
    const MEM_LIMIT: u64 = 40 * 1024 * 1024;
    let f = setup(1, 1, 0);
    f.env.cost_estimate().budget().reset_limits(10 * CPU_LIMIT, 10 * MEM_LIMIT);
    let token_c = env_token(&f.env);
    let chain = vec![
        &f.env,
        hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b),
        hop(&f.env, &f.venue, &f.pool, &f.token_b, &token_c),
    ];
    let plan = vec![
        &f.env,
        strand(1, chain.clone()),
        strand(1, chain.clone()),
        strand(1, chain.clone()),
        strand(1, chain.clone()),
    ];

    let out = f.client.swap(
        &f.user, &f.token_a, &token_c, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
    assert_eq!(out, 1_000);

    let budget = f.env.cost_estimate().budget();
    std::println!("=== heavy plan: 4 strands x 2 hops (8 venue calls) ===");
    std::println!("CPU instructions: {}", budget.cpu_instruction_cost());
    std::println!("memory bytes:     {}", budget.memory_bytes_cost());
    assert!(budget.cpu_instruction_cost() < CPU_LIMIT);
    assert!(budget.memory_bytes_cost() < MEM_LIMIT);
}

// ---------------------- merge / provenance / hostile ----------------------

/// A single-hop fill on the mock venue (venue = 0, Soroswap interface).
/// `token_in` is the stage's token: the contract passes it separately, but
/// the mock reads both ends of the swap out of `soroswap_path`.
fn fill(
    env: &Env,
    venue: &Address,
    pool: &Address,
    token_in: &Address,
    token_out: &Address,
    parts: u32,
) -> Fill {
    Fill {
        venue: 0,
        pool: pool.clone(),
        token_out: token_out.clone(),
        parts,
        aqua_router: venue.clone(),
        aqua_pool_tokens: vec![env],
        aqua_pool_index: BytesN::from_array(env, &[0u8; 32]),
        soroswap_router: venue.clone(),
        soroswap_path: vec![env, token_in.clone(), token_out.clone()],
    }
}

#[test]
fn merge_happy_path_two_stages() {
    let f = setup(1, 1, 0);
    let token_c = env_token(&f.env);
    let stages = vec![
        &f.env,
        Stage {
            token: f.token_a.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b, 1)],
        },
        Stage {
            token: f.token_b.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &f.token_b, &token_c, 1)],
        },
    ];

    let out = f.client.swap_merge(
        &f.user, &f.token_a, &token_c, &1_000i128, &1i128, &Some(2_000_000u64), &stages,
    );
    assert_eq!(out, 1_000);
    assert_eq!(token::Client::new(&f.env, &token_c).balance(&f.user), 1_000);
}

/// H-01 regression. The contract is pre-loaded with token V. A plan that
/// names V as a stage token must not be able to spend it.
#[test]
#[should_panic(expected = "Error(Contract, #7018)")] // StageTokenNotHeld
fn merge_cannot_spend_pre_existing_balance() {
    let f = setup(1, 1, 0);
    let token_v = env_token(&f.env);
    let contract_addr = f.client.address.clone();
    // Someone's tokens are sitting in the contract.
    token::StellarAssetClient::new(&f.env, &token_v).mint(&contract_addr, &500_000i128);

    let stages = vec![
        &f.env,
        // Stage 1 tries to sweep the pre-existing V.
        Stage {
            token: token_v.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &token_v, &f.token_b, 1)],
        },
        Stage {
            token: f.token_a.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b, 1)],
        },
    ];

    f.client.swap_merge(
        &f.user, &f.token_a, &f.token_b, &1i128, &0i128, &Some(2_000_000u64), &stages,
    );
}

/// The pre-existing balance must still be there after the attempt fails.
#[test]
fn merge_sweep_attempt_leaves_balance_untouched() {
    let f = setup(1, 1, 0);
    let token_v = env_token(&f.env);
    let contract_addr = f.client.address.clone();
    token::StellarAssetClient::new(&f.env, &token_v).mint(&contract_addr, &500_000i128);

    let stages = vec![
        &f.env,
        Stage {
            token: token_v.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &token_v, &f.token_b, 1)],
        },
    ];

    let res = f.client.try_swap_merge(
        &f.user, &f.token_a, &f.token_b, &1i128, &0i128, &Some(2_000_000u64), &stages,
    );
    assert!(res.is_err(), "sweeping a pre-existing balance must fail");
    assert_eq!(
        token::Client::new(&f.env, &token_v).balance(&contract_addr),
        500_000,
        "the pre-existing balance must be untouched"
    );
}

/// A stage that produces a token nobody consumes is a malformed plan.
#[test]
#[should_panic(expected = "Error(Contract, #7019)")] // UnspentToken
fn merge_rejects_dead_end_stage() {
    let f = setup(1, 1, 0);
    let token_c = env_token(&f.env);
    let token_d = env_token(&f.env);
    let stages = vec![
        &f.env,
        Stage {
            token: f.token_a.clone(),
            fills: vec![
                &f.env,
                fill(&f.env, &f.venue, &f.pool, &f.token_a, &token_c, 1),
                // half of the input ends up in D, which no stage consumes
                fill(&f.env, &f.venue, &f.pool, &f.token_a, &token_d, 1),
            ],
        },
        Stage {
            token: token_c.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &token_c, &f.token_b, 1)],
        },
    ];

    f.client.swap_merge(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &stages,
    );
}

/// M-01 regression: a venue that delivers output without taking the input
/// must not be able to leave the user's funds in the contract.
#[test]
#[should_panic(expected = "Error(Contract, #7031)")] // InputNotConsumed
fn venue_that_does_not_pull_input_reverts() {
    let f = setup(1, 1, 0);
    MockVenueClient::new(&f.env, &f.venue).set_mode(&1u32);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

/// Same for partial consumption.
#[test]
#[should_panic(expected = "Error(Contract, #7031)")] // InputNotConsumed
fn venue_that_pulls_partially_reverts() {
    let f = setup(1, 1, 0);
    MockVenueClient::new(&f.env, &f.venue).set_mode(&2u32);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

/// After a successful swap the contract must hold nothing of either token.
#[test]
fn no_funds_retained_after_swap() {
    let f = setup(2, 1, 0);
    let contract_addr = f.client.address.clone();
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
    assert_eq!(token::Client::new(&f.env, &f.token_a).balance(&contract_addr), 0);
    assert_eq!(token::Client::new(&f.env, &f.token_b).balance(&contract_addr), 0);
}

/// M-01 regression: a venue that pushes extra final token_out during an
/// earlier stage must not have that output locked in the contract. The
/// user is entitled to everything the call gained.
#[test]
fn merge_forwards_all_final_token_out_gained_this_call() {
    let f = setup(1, 1, 0);
    let token_c = env_token(&f.env);
    let contract_addr = f.client.address.clone();

    // A second venue that side-transfers 7 C while fulfilling A -> B.
    let side_pool = Address::generate(&f.env);
    let side_venue = f.env.register(MockVenue, ());
    MockVenueClient::new(&f.env, &side_venue).init(&side_pool, &1i128, &1i128, &0i128);
    token::StellarAssetClient::new(&f.env, &token_c).mint(&side_venue, &7i128);
    MockVenueClient::new(&f.env, &side_venue).set_side_output(&f.token_b, &token_c, &7i128);

    let stages = vec![
        &f.env,
        Stage {
            token: f.token_a.clone(),
            fills: vec![
                &f.env,
                fill(&f.env, &side_venue, &side_pool, &f.token_a, &f.token_b, 1),
            ],
        },
        Stage {
            token: f.token_b.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &f.token_b, &token_c, 1)],
        },
    ];

    let out = f.client.swap_merge(
        &f.user, &f.token_a, &token_c, &1_000i128, &1_000i128, &Some(2_000_000u64), &stages,
    );

    assert_eq!(out, 1_007, "the side-delivered output belongs to the caller");
    assert_eq!(token::Client::new(&f.env, &token_c).balance(&f.user), 1_007);
    assert_eq!(
        token::Client::new(&f.env, &token_c).balance(&contract_addr),
        0,
        "nothing may be left stranded in an immutable contract"
    );
}

/// Soroswap takes a plain u64 and compares it against the ledger timestamp,
/// so "no deadline" must reach it as an effectively unlimited value.
#[test]
fn no_deadline_reaches_soroswap_as_unlimited() {
    let f = setup(1, 1, 0);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];
    // The mock records the deadline it was handed.
    let out = f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &None, &plan,
    );
    assert_eq!(out, 1_000);
    assert_eq!(MockVenueClient::new(&f.env, &f.venue).last_deadline(), u64::MAX);
}

/// C3 (audit, Dec 2026): 0 is the oldest possible time, not "no deadline".
#[test]
#[should_panic(expected = "Error(Contract, #7004)")] // DeadlinePassed
fn zero_deadline_reverts() {
    let f = setup(1, 1, 0);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(0u64), &plan,
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #7004)")] // DeadlinePassed
fn merge_zero_deadline_reverts() {
    let f = setup(1, 1, 0);
    let stages = vec![
        &f.env,
        Stage {
            token: f.token_a.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b, 1)],
        },
    ];
    f.client.swap_merge(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(0u64), &stages,
    );
}

/// `Option<u64>` is encoded as the bare u64 (or Void for None), so a client
/// that sends a plain u64 deadline, as ours did before the type changed,
/// builds exactly the same call. Both a live and an expired value are sent
/// here as raw u64.
#[test]
fn plain_u64_deadline_is_still_a_valid_argument() {
    let f = setup(1, 1, 0);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];
    let args = |deadline: u64| -> Vec<Val> {
        vec![
            &f.env,
            f.user.into_val(&f.env),
            f.token_a.into_val(&f.env),
            f.token_b.into_val(&f.env),
            1_000i128.into_val(&f.env),
            1i128.into_val(&f.env),
            deadline.into_val(&f.env),
            plan.into_val(&f.env),
        ]
    };
    let swap = symbol_short!("swap");
    let out: i128 = f.env.invoke_contract(&f.client.address, &swap, args(2_000_000));
    assert_eq!(out, 1_000);
    assert_eq!(MockVenueClient::new(&f.env, &f.venue).last_deadline(), 2_000_000);

    let expired =
        f.env.try_invoke_contract::<i128, Error>(&f.client.address, &swap, args(999_999));
    assert!(expired.is_err());
}

/// Finding B: soroswap_path is untrusted. A path whose length or endpoints
/// disagree with the hop must be rejected, not forwarded to the venue.
#[test]
#[should_panic(expected = "Error(Contract, #7021)")] // SoroswapPathMismatch
fn soroswap_path_wrong_length_reverts() {
    let f = setup(1, 1, 0);
    let mut h = hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b);
    // three-element path: not the [in, out] shape the planner emits
    h.soroswap_path = vec![&f.env, f.token_a.clone(), f.token_b.clone(), f.token_a.clone()];
    let plan = vec![&f.env, strand(1, vec![&f.env, h])];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #7021)")] // SoroswapPathMismatch
fn soroswap_path_wrong_endpoints_reverts() {
    let f = setup(1, 1, 0);
    let token_c = env_token(&f.env);
    let mut h = hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b);
    // right length, wrong second endpoint
    h.soroswap_path = vec![&f.env, f.token_a.clone(), token_c];
    let plan = vec![&f.env, strand(1, vec![&f.env, h])];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

// C4 (audit, Dec 2026): a zero weight is rejected wherever it appears. The
// last branch is the case that used to slip through: it is handed the rounding
// remainder, so 1001 split [3, 1, 0] sent it 1 unit.

fn swap_with_weights(weights: &[u32]) {
    let f = setup(1, 1, 0);
    let h = hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b);
    let mut plan: Vec<Strand> = vec![&f.env];
    for w in weights {
        plan.push_back(strand(*w, vec![&f.env, h.clone()]));
    }
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_001i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

fn merge_with_weights(weights: &[u32]) {
    let f = setup(1, 1, 0);
    let mut fills: Vec<Fill> = vec![&f.env];
    for w in weights {
        fills.push_back(fill(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b, *w));
    }
    let stages = vec![&f.env, Stage { token: f.token_a.clone(), fills }];
    f.client.swap_merge(
        &f.user, &f.token_a, &f.token_b, &1_001i128, &1i128, &Some(2_000_000u64), &stages,
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #7012)")] // ZeroWeight
fn zero_weight_last_strand_reverts() {
    swap_with_weights(&[3, 1, 0]);
}

#[test]
#[should_panic(expected = "Error(Contract, #7012)")] // ZeroWeight
fn zero_weight_first_strand_reverts() {
    swap_with_weights(&[0, 1]);
}

#[test]
#[should_panic(expected = "Error(Contract, #7012)")] // ZeroWeight
fn zero_weight_only_strand_reverts() {
    swap_with_weights(&[0]);
}

#[test]
#[should_panic(expected = "Error(Contract, #7012)")] // ZeroWeight
fn merge_zero_weight_last_fill_reverts() {
    merge_with_weights(&[3, 1, 0]);
}

#[test]
#[should_panic(expected = "Error(Contract, #7012)")] // ZeroWeight
fn merge_zero_weight_first_fill_reverts() {
    merge_with_weights(&[0, 1]);
}

#[test]
#[should_panic(expected = "Error(Contract, #7012)")] // ZeroWeight
fn merge_zero_weight_only_fill_reverts() {
    merge_with_weights(&[0]);
}

/// A positive weight whose share rounds down to nothing is still caught by
/// the amount check.
#[test]
#[should_panic(expected = "Error(Contract, #7013)")] // ShareRoundsToZero
fn merge_fill_that_rounds_to_zero_reverts() {
    merge_with_weights(&[1, 1_000_000]);
}

// -------------------------------- errors ---------------------------------

/// A token whose balance reads 0, 0, 100, 50 on successive calls: the venue
/// seems to deliver 100, and half of it is gone when the route settles.
#[contract]
pub struct ShrinkingToken;

#[contractimpl]
impl ShrinkingToken {
    pub fn balance(env: Env, _id: Address) -> i128 {
        let key = symbol_short!("reads");
        let n: u32 = env.storage().instance().get(&key).unwrap_or(0);
        env.storage().instance().set(&key, &(n + 1));
        [0, 0, 100, 50][n as usize]
    }

    pub fn mint(_env: Env, _to: Address, _amount: i128) {}
}

/// What the caller gets back from a refused `swap` of 1000 token_a.
fn swap_error(f: &Fixture, plan: Vec<Strand>) -> Error {
    let deadline = Some(2_000_000u64);
    let r = f.client.try_swap(&f.user, &f.token_a, &f.token_b, &1_000, &1, &deadline, &plan);
    r.err().unwrap().unwrap()
}

/// The same for `swap_merge`.
fn merge_error(f: &Fixture, stages: Vec<Stage>) -> Error {
    let deadline = Some(2_000_000u64);
    let r =
        f.client.try_swap_merge(&f.user, &f.token_a, &f.token_b, &1_000, &1, &deadline, &stages);
    r.err().unwrap().unwrap()
}

/// Every code is reachable, and each means what its description says.
#[test]
fn every_refusal_has_its_own_code() {
    let f = setup(1, 1, 0);
    let (a, b) = (&f.token_a, &f.token_b);
    let c = &env_token(&f.env);
    let h = |x: &Address, y: &Address| hop(&f.env, &f.venue, &f.pool, x, y);
    let fl = |x: &Address, y: &Address, parts: u32| fill(&f.env, &f.venue, &f.pool, x, y, parts);
    let st = |parts: u32, hops: &[Hop]| strand(parts, Vec::from_slice(&f.env, hops));
    let sg = |t: &Address, fills: &[Fill]| Stage {
        token: t.clone(),
        fills: Vec::from_slice(&f.env, fills),
    };
    let good = vec![&f.env, st(1, &[h(a, b)])];
    let live = Some(2_000_000u64);

    // Arguments.
    let args = |token_out: &Address, amount: i128, min: i128, deadline: Option<u64>| -> Error {
        let r = f.client.try_swap(&f.user, a, token_out, &amount, &min, &deadline, &good);
        r.err().unwrap().unwrap()
    };
    assert_eq!(args(b, 0, 1, live), E::AmountInNotPositive.into());
    assert_eq!(args(b, 1_000, -1, live), E::AmountOutMinNegative.into());
    assert_eq!(args(a, 1_000, 1, live), E::SameToken.into());
    assert_eq!(args(b, 1_000, 1, Some(999_999)), E::DeadlinePassed.into());
    assert_eq!(args(b, 1_000, 1_001, live), E::AmountOutMinNotMet.into());

    // Plans, through `swap`.
    let swap = |plan: &[Strand]| swap_error(&f, Vec::from_slice(&f.env, plan));
    assert_eq!(swap(&[]), E::EmptyPlan.into());
    assert_eq!(swap(&[st(1, &[])]), E::EmptyBranch.into());
    assert_eq!(swap(&[st(0, &[h(a, b)])]), E::ZeroWeight.into());
    assert_eq!(swap(&[st(1, &[h(a, b)]), st(9_999, &[h(a, b)])]), E::ShareRoundsToZero.into());
    assert_eq!(swap(&[st(1, &[h(a, a)])]), E::SameTokenHop.into());
    assert_eq!(swap(&[st(1, &[h(c, b)])]), E::WrongFirstToken.into());
    assert_eq!(swap(&[st(1, &[h(a, c), h(a, b)])]), E::BrokenHopChain.into());
    assert_eq!(swap(&[st(1, &[h(a, c)])]), E::WrongLastToken.into());
    let mut bad = h(a, b);
    bad.venue = 3;
    assert_eq!(swap(&[st(1, &[bad])]), E::UnknownVenue.into());
    let mut bad = h(a, b);
    bad.soroswap_path = vec![&f.env, a.clone(), c.clone(), b.clone()];
    assert_eq!(swap(&[st(1, &[bad])]), E::SoroswapPathMismatch.into());
    let mut bad = h(a, b);
    bad.venue = 1;
    bad.aqua_pool_tokens = vec![&f.env, a.clone()];
    assert_eq!(swap(&[st(1, &[bad.clone()])]), E::AquariusPoolNotPair.into());
    bad.aqua_pool_tokens = vec![&f.env, a.clone(), c.clone()];
    assert_eq!(swap(&[st(1, &[bad])]), E::AquariusTokensMismatch.into());

    // Plans, through `swap_merge`.
    let merge = |stages: &[Stage]| merge_error(&f, Vec::from_slice(&f.env, stages));
    assert_eq!(merge(&[]), E::EmptyPlan.into());
    assert_eq!(merge(&[sg(a, &[])]), E::EmptyBranch.into());
    assert_eq!(merge(&[sg(a, &[fl(a, b, 0)])]), E::ZeroWeight.into());
    assert_eq!(merge(&[sg(a, &[fl(a, b, 1), fl(a, b, 9_999)])]), E::ShareRoundsToZero.into());
    assert_eq!(merge(&[sg(a, &[fl(a, a, 1)])]), E::SameTokenHop.into());
    assert_eq!(merge(&[sg(c, &[fl(c, b, 1)])]), E::StageTokenNotHeld.into());
    assert_eq!(merge(&[sg(a, &[fl(a, b, 1), fl(a, c, 1)])]), E::UnspentToken.into());
    let mut bad = fl(a, b, 1);
    bad.venue = 3;
    assert_eq!(merge(&[sg(a, &[bad])]), E::UnknownVenue.into());

    // Venues that misbehave.
    let venue = MockVenueClient::new(&f.env, &f.venue);
    let both = |expected: E| {
        assert_eq!(swap(&[st(1, &[h(a, b)])]), expected.into());
        assert_eq!(merge(&[sg(a, &[fl(a, b, 1)])]), expected.into());
    };
    venue.set_mode(&1);
    both(E::InputNotConsumed);
    venue.set_mode(&3);
    both(E::EmptyVenueResponse);
    venue.init(&f.pool, &0, &1, &0);
    both(E::NoOutput);

    // Tokens that misbehave.
    let (f, fee) = fee_token_setup();
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &fee.address, &f.token_b)]),
    ];
    let r = f.client.try_swap(
        &f.user, &fee.address, &f.token_b, &5_000, &1, &live, &plan,
    );
    assert_eq!(r.err().unwrap().unwrap(), E::InputNotReceived.into());

    let shrinking = f.env.register(ShrinkingToken, ());
    let stages = vec![
        &f.env,
        Stage {
            token: f.token_a.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &f.token_a, &shrinking, 1)],
        },
    ];
    let r = f.client.try_swap_merge(
        &f.user, &f.token_a, &shrinking, &1_000, &1, &live, &stages,
    );
    assert_eq!(r.err().unwrap().unwrap(), E::AccountingMismatch.into());
}

// -------------------------------- events ---------------------------------

/// One event per successful call, with the values the caller passed and the
/// amount that was paid out rather than the one the venue reported. The exact
/// topics and field names are pinned because indexers depend on them.
#[test]
fn swap_event_has_the_documented_shape() {
    let f = setup(2, 1, 5_000);
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)]),
    ];
    let out = f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000, &1_900, &Some(2_000_000u64), &plan,
    );
    let events = f.env.events().all().filter_by_contract(&f.client.address);
    assert_eq!(out, 2_000);

    let env = &f.env;
    let data: Map<Symbol, Val> = map![
        env,
        (Symbol::new(env, "amount_in"), 1_000i128.into_val(env)),
        (Symbol::new(env, "amount_out_min"), 1_900i128.into_val(env)),
        (Symbol::new(env, "amount_out"), 2_000i128.into_val(env)),
        (Symbol::new(env, "entry_point"), symbol_short!("swap").into_val(env)),
    ];
    let topics: Vec<Val> = vec![
        env,
        symbol_short!("swap").into_val(env),
        f.user.into_val(env),
        f.token_a.into_val(env),
        f.token_b.into_val(env),
    ];
    assert_eq!(events, vec![env, (f.client.address.clone(), topics, data.into_val(env))]);
}

#[test]
fn merge_event_names_its_entry_point() {
    let f = setup(1, 1, 0);
    let stages = vec![
        &f.env,
        Stage {
            token: f.token_a.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b, 1)],
        },
    ];
    f.client.swap_merge(
        &f.user, &f.token_a, &f.token_b, &1_000, &900, &Some(2_000_000u64), &stages,
    );
    let events = f.env.events().all().filter_by_contract(&f.client.address);
    let expected = event::Swap {
        user: f.user.clone(),
        token_in: f.token_a.clone(),
        token_out: f.token_b.clone(),
        amount_in: 1_000,
        amount_out_min: 900,
        amount_out: 1_000,
        entry_point: Symbol::new(&f.env, "swap_merge"),
    };
    assert_eq!(events, [expected.to_xdr(&f.env, &f.client.address)]);
}

// ------------------------- fee-on-transfer input -------------------------

/// A token that keeps 1% of every transfer, on the receiver's side: the
/// sender is debited in full, the recipient is credited less.
#[contract]
pub struct FeeToken;

#[contractimpl]
impl FeeToken {
    pub fn mint(env: Env, to: Address, amount: i128) {
        let have = Self::balance(env.clone(), to.clone());
        env.storage().persistent().set(&to, &(have + amount));
    }

    pub fn balance(env: Env, id: Address) -> i128 {
        env.storage().persistent().get(&id).unwrap_or(0)
    }

    pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
        from.require_auth();
        let have = Self::balance(env.clone(), from.clone());
        assert!(have >= amount, "insufficient balance");
        env.storage().persistent().set(&from, &(have - amount));
        Self::mint(env, to, amount - amount / 100);
    }
}

/// C2 (audit, Dec 2026), with the auditor's numbers: a 1% cut, 50 units left
/// in the router, a swap of 5000. The router is credited 4950 and used to
/// hand the venue 5000, spending the 50.
fn fee_token_setup() -> (Fixture, FeeTokenClient<'static>) {
    let f = setup(1, 1, 0);
    let fee = FeeTokenClient::new(&f.env, &f.env.register(FeeToken, ()));
    fee.mint(&f.user, &10_000);
    fee.mint(&f.client.address, &50);
    (f, fee)
}

#[test]
#[should_panic(expected = "Error(Contract, #7030)")] // InputNotReceived
fn fee_on_transfer_input_reverts() {
    let (f, fee) = fee_token_setup();
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &fee.address, &f.token_b)]),
    ];
    f.client.swap(
        &f.user, &fee.address, &f.token_b, &5_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #7030)")] // InputNotReceived
fn merge_fee_on_transfer_input_reverts() {
    let (f, fee) = fee_token_setup();
    let stages = vec![
        &f.env,
        Stage {
            token: fee.address.clone(),
            fills: vec![&f.env, fill(&f.env, &f.venue, &f.pool, &fee.address, &f.token_b, 1)],
        },
    ];
    f.client.swap_merge(
        &f.user, &fee.address, &f.token_b, &5_000i128, &1i128, &Some(2_000_000u64), &stages,
    );
}

#[test]
fn fee_on_transfer_attempt_leaves_leftovers_untouched() {
    let (f, fee) = fee_token_setup();
    let plan = vec![
        &f.env,
        strand(1, vec![&f.env, hop(&f.env, &f.venue, &f.pool, &fee.address, &f.token_b)]),
    ];
    let res = f.client.try_swap(
        &f.user, &fee.address, &f.token_b, &5_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
    assert!(res.is_err());
    assert_eq!(fee.balance(&f.client.address), 50);
    assert_eq!(fee.balance(&f.user), 10_000);
}

fn env_token(env: &Env) -> Address {
    let admin = Address::generate(env);
    env.register_stellar_asset_contract_v2(admin).address()
}


// ==================== authorization enforcement tests ====================
//
// The suite above runs under `mock_all_auths_allowing_non_root_auth`,
// needed because the primary mock MINTS its output (an admin call deep in
// the stack). That relaxation also stops the harness from exercising the
// `authorize_as_current_contract` subtree the contract builds before every
// venue call.
//
// These tests use plain `mock_all_auths()`, which does NOT relax
// authorize_as_current_contract, together with a venue that pays its output
// from a PRE-FUNDED balance (no mint, no nested admin auth). That lets the
// contract's pre-authorized transfer be the thing under test. The venue can
// be told to abuse it: pull to a different address, pull more than
// authorized, or pull twice. Each abuse must be rejected by the host
// because the authorization is scoped to one exact (token, from, to,
// amount) tuple.

#[contract]
pub struct AuthMockVenue;

#[contractimpl]
impl AuthMockVenue {
    // abuse: 0 = honest, 1 = pull to a rogue address, 2 = pull amount+1,
    // 3 = pull the authorized amount twice.
    pub fn init(env: Env, pool: Address, out_token: Address, out_amount: i128, rogue: Address) {
        env.storage().instance().set(&symbol_short!("pool"), &pool);
        env.storage().instance().set(&symbol_short!("otok"), &out_token);
        env.storage().instance().set(&symbol_short!("oamt"), &out_amount);
        env.storage().instance().set(&symbol_short!("rogue"), &rogue);
        env.storage().instance().set(&symbol_short!("abuse"), &0u32);
    }

    pub fn set_abuse(env: Env, abuse: u32) {
        env.storage().instance().set(&symbol_short!("abuse"), &abuse);
    }

    pub fn swap_exact_tokens_for_tokens(
        env: Env,
        amount_in: i128,
        _amount_out_min: i128,
        _path: Vec<Address>,
        to: Address,
        _deadline: u64,
    ) -> Vec<i128> {
        let pool: Address = env.storage().instance().get(&symbol_short!("pool")).unwrap();
        let otok: Address = env.storage().instance().get(&symbol_short!("otok")).unwrap();
        let oamt: i128 = env.storage().instance().get(&symbol_short!("oamt")).unwrap();
        let rogue: Address = env.storage().instance().get(&symbol_short!("rogue")).unwrap();
        let abuse: u32 = env.storage().instance().get(&symbol_short!("abuse")).unwrap_or(0);

        let token_in = _path.get(0).unwrap();

        // Honest path: pull exactly what was authorized into the pool.
        if abuse == 0 {
            token::Client::new(&env, &token_in).transfer(&to, &pool, &amount_in);
        } else if abuse == 1 {
            // pull to a rogue recipient instead of the authorized pool
            token::Client::new(&env, &token_in).transfer(&to, &rogue, &amount_in);
        } else if abuse == 2 {
            // pull one more than authorized
            token::Client::new(&env, &token_in).transfer(&to, &pool, &(amount_in + 1));
        } else if abuse == 3 {
            // consume the authorization twice
            token::Client::new(&env, &token_in).transfer(&to, &pool, &amount_in);
            token::Client::new(&env, &token_in).transfer(&to, &pool, &amount_in);
        }

        // Pay output from the venue's own pre-funded balance (no mint).
        let me = env.current_contract_address();
        token::Client::new(&env, &otok).transfer(&me, &to, &oamt);
        vec![&env, amount_in, oamt]
    }
}

struct AuthFixture {
    env: Env,
    client: WowmaxAggregatorClient<'static>,
    user: Address,
    token_a: Address,
    token_b: Address,
    venue: Address,
    pool: Address,
}

fn auth_setup() -> AuthFixture {
    let env = Env::default();
    env.mock_all_auths(); // strict: does NOT relax authorize_as_current_contract
    env.ledger().set_timestamp(1_000_000);

    let admin = Address::generate(&env);
    let user = Address::generate(&env);
    let pool = Address::generate(&env);
    let rogue = Address::generate(&env);

    let token_a = env.register_stellar_asset_contract_v2(admin.clone()).address();
    let token_b = env.register_stellar_asset_contract_v2(admin.clone()).address();

    let venue = env.register(AuthMockVenue, ());
    let contract_id = env.register(WowmaxAggregator, ());
    let client = WowmaxAggregatorClient::new(&env, &contract_id);

    // user funds the input; venue is pre-funded with the output token so it
    // never needs to mint (which would require nested admin auth).
    token::StellarAssetClient::new(&env, &token_a).mint(&user, &1_000_000i128);
    token::StellarAssetClient::new(&env, &token_b).mint(&venue, &1_000_000i128);

    AuthMockVenueClient::new(&env, &venue).init(&pool, &token_b, &2_000i128, &rogue);

    AuthFixture { env, client, user, token_a, token_b, venue, pool }
}

fn auth_hop(env: &Env, venue: &Address, pool: &Address, ti: &Address, to: &Address) -> Hop {
    Hop {
        venue: 0,
        pool: pool.clone(),
        token_in: ti.clone(),
        token_out: to.clone(),
        aqua_router: venue.clone(),
        aqua_pool_tokens: vec![env],
        aqua_pool_index: BytesN::from_array(env, &[0u8; 32]),
        soroswap_router: venue.clone(),
        soroswap_path: vec![env, ti.clone(), to.clone()],
    }
}

/// Baseline: with the pre-authorized transfer honoured exactly, the swap
/// succeeds. This proves the auth subtree the contract builds is itself
/// valid, not merely that abuse fails.
#[test]
fn auth_honest_swap_succeeds() {
    let f = auth_setup();
    let plan = vec![
        &f.env,
        Strand { parts: 1, hops: vec![&f.env, auth_hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)] },
    ];
    let out = f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
    assert_eq!(out, 2_000);
}

/// The pre-authorization names the pool as recipient. A venue that pulls to
/// a different address is exercising an authorization it was not granted.
#[test]
#[should_panic]
fn auth_pull_to_rogue_recipient_reverts() {
    let f = auth_setup();
    AuthMockVenueClient::new(&f.env, &f.venue).set_abuse(&1u32);
    let plan = vec![
        &f.env,
        Strand { parts: 1, hops: vec![&f.env, auth_hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)] },
    ];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

/// The authorization pins the amount. Pulling amount+1 must fail.
#[test]
#[should_panic]
fn auth_pull_more_than_authorized_reverts() {
    let f = auth_setup();
    AuthMockVenueClient::new(&f.env, &f.venue).set_abuse(&2u32);
    let plan = vec![
        &f.env,
        Strand { parts: 1, hops: vec![&f.env, auth_hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)] },
    ];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}

/// A single authorization cannot be replayed: pulling the authorized amount
/// twice must fail (and require_consumed would catch the doubled delta too).
#[test]
#[should_panic]
fn auth_replay_transfer_reverts() {
    let f = auth_setup();
    AuthMockVenueClient::new(&f.env, &f.venue).set_abuse(&3u32);
    let plan = vec![
        &f.env,
        Strand { parts: 1, hops: vec![&f.env, auth_hop(&f.env, &f.venue, &f.pool, &f.token_a, &f.token_b)] },
    ];
    f.client.swap(
        &f.user, &f.token_a, &f.token_b, &1_000i128, &1i128, &Some(2_000_000u64), &plan,
    );
}
