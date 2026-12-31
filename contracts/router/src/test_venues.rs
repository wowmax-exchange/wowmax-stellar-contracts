#![cfg(test)]
//! Executor tests across all three venues, against their real contracts.
//!
//! One `Env` holds a Soroswap, an Aquarius and a Phoenix deployment, each with
//! a pool for token_0/token_1 and one for token_1/token_2. Every route below
//! can therefore pick any venue for any hop, alone or mixed.
//!
//! Auth runs under `mock_all_auths()`, which does not relax
//! `authorize_as_current_contract`. A successful swap therefore also proves
//! that the executor pre-authorized the transfer the venue really makes:
//! into the pair for Soroswap, into the router for Aquarius, into the pool
//! for Phoenix.

extern crate std;

use soroban_sdk::testutils::{Address as _, Events as _};
use soroban_sdk::xdr::ScErrorType;
use soroban_sdk::{vec, Address, BytesN, Env, Event as _, Symbol, Vec};
use test_utils::aqua_setup::{AquaFixture, AquaPool};
use test_utils::phoenix_setup::{
    deploy_and_initialize_factory, deploy_and_initialize_lp, lp_contract,
};
use test_utils::soroswap_setup::{SoroswapTest, TokenClient};

use crate::{event, Fill, Hop, Stage, Strand, WowmaxAggregator, WowmaxAggregatorClient};

const SOROSWAP: u32 = 0;
const AQUARIUS: u32 = 1;
const PHOENIX: u32 = 2;
const ALL: [u32; 3] = [SOROSWAP, AQUARIUS, PHOENIX];

/// Reserve on each side of every Aquarius and Phoenix pool.
const RESERVE: i128 = 10_000_000_0000000;
/// 0.1% of a reserve: well inside the 5% spread cap of the Phoenix pools.
const AMOUNT: i128 = 10_000_0000000;

struct Fixture<'a> {
    t: SoroswapTest<'a>,
    aqua: AquaFixture<'a>,
    aqua_01: AquaPool,
    aqua_12: AquaPool,
    phoenix_01: Address,
    phoenix_12: Address,
    client: WowmaxAggregatorClient<'a>,
    executor: Address,
    deadline: Option<u64>,
}

fn setup<'a>() -> Fixture<'a> {
    let t = SoroswapTest::soroswap_setup();
    let env = &t.env;
    let (a, b, c) = (&t.token_0.address, &t.token_1.address, &t.token_2.address);

    let provider = Address::generate(env);
    for token in [&t.token_0, &t.token_1, &t.token_2] {
        token.mint(&provider, &(RESERVE * 10));
    }

    let aqua = AquaFixture::deploy(env);
    let aqua_01 = aqua.create_pool(&provider, a, RESERVE, b, RESERVE);
    let aqua_12 = aqua.create_pool(&provider, b, RESERVE, c, RESERVE);

    let factory = deploy_and_initialize_factory(env, provider.clone());
    for (x, y) in [(a, b), (b, c)] {
        deploy_and_initialize_lp(
            env,
            &factory,
            provider.clone(),
            x.clone(),
            RESERVE,
            y.clone(),
            RESERVE,
            Some(30),
        );
    }
    let phoenix_01 = factory.query_for_pool_by_token_pair(a, b);
    let phoenix_12 = factory.query_for_pool_by_token_pair(b, c);

    let executor = env.register(WowmaxAggregator, ());
    let client = WowmaxAggregatorClient::new(env, &executor);
    let deadline = Some(t.ledger_timestamp + 900);
    Fixture {
        t, aqua, aqua_01, aqua_12, phoenix_01, phoenix_12, client, executor, deadline,
    }
}

impl<'a> Fixture<'a> {
    fn env(&self) -> &Env {
        &self.t.env
    }

    fn token(&self, i: u32) -> &TokenClient<'a> {
        match i {
            0 => &self.t.token_0,
            1 => &self.t.token_1,
            _ => &self.t.token_2,
        }
    }

    /// A hop between neighbouring tokens (0/1 or 1/2) on the given venue.
    /// Fields the venue does not use carry placeholders, as the planner
    /// emits them; the executor address stands in for "any valid address".
    fn hop(&self, venue: u32, from: u32, to: u32) -> Hop {
        let env = self.env();
        let first_pair = from + to == 1;
        let (token_in, token_out) =
            (self.token(from).address.clone(), self.token(to).address.clone());
        let mut hop = Hop {
            venue,
            pool: self.executor.clone(),
            token_in: token_in.clone(),
            token_out: token_out.clone(),
            aqua_router: self.executor.clone(),
            aqua_pool_tokens: Vec::new(env),
            aqua_pool_index: BytesN::from_array(env, &[0u8; 32]),
            soroswap_router: self.executor.clone(),
            soroswap_path: Vec::new(env),
        };
        if venue == SOROSWAP {
            hop.pool = self.t.pair(&token_in, &token_out);
            hop.soroswap_router = self.t.router_contract.address.clone();
            hop.soroswap_path = vec![env, token_in, token_out];
        } else if venue == AQUARIUS {
            let pool = if first_pair { &self.aqua_01 } else { &self.aqua_12 };
            hop.aqua_router = self.aqua.router.address.clone();
            hop.aqua_pool_tokens = pool.tokens.clone();
            hop.aqua_pool_index = pool.index.clone();
        } else {
            hop.pool = if first_pair { &self.phoenix_01 } else { &self.phoenix_12 }.clone();
        }
        hop
    }

    fn fill(&self, venue: u32, from: u32, to: u32, parts: u32) -> Fill {
        let h = self.hop(venue, from, to);
        Fill {
            venue,
            pool: h.pool,
            token_out: h.token_out,
            parts,
            aqua_router: h.aqua_router,
            aqua_pool_tokens: h.aqua_pool_tokens,
            aqua_pool_index: h.aqua_pool_index,
            soroswap_router: h.soroswap_router,
            soroswap_path: h.soroswap_path,
        }
    }

    /// The venue's own quote for a swap against its current reserves.
    fn quote(&self, venue: u32, from: u32, to: u32, amount: i128) -> i128 {
        let h = self.hop(venue, from, to);
        if venue == SOROSWAP {
            let r = self.t.router_contract.router_get_amounts_out(&amount, &h.soroswap_path);
            r.last().unwrap()
        } else if venue == AQUARIUS {
            self.aqua.router.estimate_swap(
                &h.aqua_pool_tokens, &h.token_in, &h.token_out, &h.aqua_pool_index,
                &(amount as u128),
            ) as i128
        } else {
            lp_contract::Client::new(self.env(), &h.pool)
                .simulate_swap(&h.token_in, &amount)
                .ask_amount
        }
    }

    fn swap(&self, from: u32, to: u32, min: i128, plan: &Vec<Strand>) -> i128 {
        self.run("swap", from, to, min, |user, token_in, token_out| {
            self.client.swap(user, token_in, token_out, &AMOUNT, &min, &self.deadline, plan)
        })
    }

    fn swap_merge(&self, from: u32, to: u32, min: i128, stages: &Vec<Stage>) -> i128 {
        self.run("swap_merge", from, to, min, |user, token_in, token_out| {
            self.client.swap_merge(user, token_in, token_out, &AMOUNT, &min, &self.deadline, stages)
        })
    }

    /// Run a route and check what must hold for every one of them: the user
    /// paid exactly AMOUNT, received exactly what the call returned, the
    /// executor kept nothing, and it published one event that says so.
    fn run(
        &self,
        entry_point: &str,
        from: u32,
        to: u32,
        min: i128,
        call: impl Fn(&Address, &Address, &Address) -> i128,
    ) -> i128 {
        let user = &self.t.user;
        let (tin, tout) = (self.token(from), self.token(to));
        let (in_before, out_before) = (tin.balance(user), tout.balance(user));
        let out = call(user, &tin.address, &tout.address);
        // Read before anything else is invoked: only the last call's are kept.
        let events = self.env().events().all().filter_by_contract(&self.executor);
        let expected = event::Swap {
            user: user.clone(),
            token_in: tin.address.clone(),
            token_out: tout.address.clone(),
            amount_in: AMOUNT,
            amount_out_min: min,
            amount_out: out,
            entry_point: Symbol::new(self.env(), entry_point),
        };
        assert_eq!(events, [expected.to_xdr(self.env(), &self.executor)]);
        assert!(out > 0, "no output");
        assert_eq!(tin.balance(user), in_before - AMOUNT, "input not spent exactly");
        assert_eq!(tout.balance(user), out_before + out, "payout differs from the return value");
        for i in 0..3 {
            assert_eq!(self.token(i).balance(&self.executor), 0, "token_{i} retained");
        }
        out
    }

    fn strand(&self, parts: u32, hops: &[Hop]) -> Strand {
        Strand { parts, hops: Vec::from_slice(self.env(), hops) }
    }

    fn stage(&self, token: u32, fills: &[Fill]) -> Stage {
        Stage {
            token: self.token(token).address.clone(),
            fills: Vec::from_slice(self.env(), fills),
        }
    }
}

// ------------------------------- one venue -------------------------------

/// Both directions, because the pool's token order is fixed while the hop's
/// is not. The output must be what the venue itself quoted.
#[test]
fn swap_single_hop_on_each_venue() {
    for venue in ALL {
        for (from, to) in [(0, 1), (1, 0)] {
            let f = setup();
            let expected = f.quote(venue, from, to, AMOUNT);
            let plan = vec![f.env(), f.strand(1, &[f.hop(venue, from, to)])];
            assert_eq!(f.swap(from, to, expected, &plan), expected, "venue {venue} {from}->{to}");
        }
    }
}

#[test]
fn merge_single_fill_on_each_venue() {
    for venue in ALL {
        for (from, to) in [(0, 1), (1, 0)] {
            let f = setup();
            let expected = f.quote(venue, from, to, AMOUNT);
            let stages = vec![f.env(), f.stage(from, &[f.fill(venue, from, to, 1)])];
            assert_eq!(
                f.swap_merge(from, to, expected, &stages), expected, "venue {venue} {from}->{to}",
            );
        }
    }
}

// ----------------------------- mixed routes ------------------------------

/// Two hops, every ordered pair of venues (including the same one twice).
#[test]
fn swap_two_hops_across_every_venue_pair() {
    for first in ALL {
        for second in ALL {
            let f = setup();
            let mid = f.quote(first, 0, 1, AMOUNT);
            let expected = f.quote(second, 1, 2, mid);
            let plan = vec![
                f.env(),
                f.strand(1, &[f.hop(first, 0, 1), f.hop(second, 1, 2)]),
            ];
            assert_eq!(f.swap(0, 2, expected, &plan), expected, "venues {first} -> {second}");
        }
    }
}

#[test]
fn merge_two_stages_across_every_venue_pair() {
    for first in ALL {
        for second in ALL {
            let f = setup();
            let mid = f.quote(first, 0, 1, AMOUNT);
            let expected = f.quote(second, 1, 2, mid);
            let stages = vec![
                f.env(),
                f.stage(0, &[f.fill(first, 0, 1, 1)]),
                f.stage(1, &[f.fill(second, 1, 2, 1)]),
            ];
            assert_eq!(
                f.swap_merge(0, 2, expected, &stages), expected, "venues {first} -> {second}",
            );
        }
    }
}

/// One input split 5:3:2 over the three venues.
#[test]
fn swap_split_over_three_venues() {
    let f = setup();
    let expected = f.quote(SOROSWAP, 0, 1, AMOUNT * 5 / 10)
        + f.quote(AQUARIUS, 0, 1, AMOUNT * 3 / 10)
        + f.quote(PHOENIX, 0, 1, AMOUNT * 2 / 10);
    let plan = vec![
        f.env(),
        f.strand(5, &[f.hop(SOROSWAP, 0, 1)]),
        f.strand(3, &[f.hop(AQUARIUS, 0, 1)]),
        f.strand(2, &[f.hop(PHOENIX, 0, 1)]),
    ];
    assert_eq!(f.swap(0, 1, expected, &plan), expected);
}

/// Fan-out over the three venues into token_1, fan-in, and a second fan-out
/// into token_2. The second stage must split the pooled total.
#[test]
fn merge_fan_in_over_three_venues() {
    let f = setup();
    let mid = f.quote(SOROSWAP, 0, 1, AMOUNT * 5 / 10)
        + f.quote(AQUARIUS, 0, 1, AMOUNT * 3 / 10)
        + f.quote(PHOENIX, 0, 1, AMOUNT * 2 / 10);
    let to_phoenix = mid / 4;
    let to_soroswap = mid * 2 / 4;
    let expected = f.quote(PHOENIX, 1, 2, to_phoenix)
        + f.quote(SOROSWAP, 1, 2, to_soroswap)
        + f.quote(AQUARIUS, 1, 2, mid - to_phoenix - to_soroswap);
    let stages = vec![
        f.env(),
        f.stage(0, &[
            f.fill(SOROSWAP, 0, 1, 5),
            f.fill(AQUARIUS, 0, 1, 3),
            f.fill(PHOENIX, 0, 1, 2),
        ]),
        f.stage(1, &[
            f.fill(PHOENIX, 1, 2, 1),
            f.fill(SOROSWAP, 1, 2, 2),
            f.fill(AQUARIUS, 1, 2, 1),
        ]),
    ];
    assert_eq!(f.swap_merge(0, 2, expected, &stages), expected);
}

// -------------------------------- guards ---------------------------------

/// `None` must be accepted by every venue, not only by the executor.
#[test]
fn no_deadline_is_accepted_by_every_venue() {
    for venue in ALL {
        let mut f = setup();
        f.deadline = None;
        let plan = vec![f.env(), f.strand(1, &[f.hop(venue, 0, 1)])];
        f.swap(0, 1, 1, &plan);
        let stages = vec![f.env(), f.stage(0, &[f.fill(venue, 0, 1, 1)])];
        f.swap_merge(0, 1, 1, &stages);
    }
}

/// One unit above the venue's own quote must revert, and cost nothing.
#[test]
fn slippage_guard_reverts_on_every_venue() {
    for venue in ALL {
        let f = setup();
        let too_much = f.quote(venue, 0, 1, AMOUNT) + 1;
        let user = &f.t.user;
        let before = f.token(0).balance(user);
        let (tin, tout) = (&f.token(0).address, &f.token(1).address);

        let plan = vec![f.env(), f.strand(1, &[f.hop(venue, 0, 1)])];
        assert!(f
            .client
            .try_swap(user, tin, tout, &AMOUNT, &too_much, &f.deadline, &plan)
            .is_err());
        let stages = vec![f.env(), f.stage(0, &[f.fill(venue, 0, 1, 1)])];
        assert!(f
            .client
            .try_swap_merge(user, tin, tout, &AMOUNT, &too_much, &f.deadline, &stages)
            .is_err());
        assert_eq!(f.token(0).balance(user), before);
    }
}

/// The executor passes Phoenix no spread limit, and the pool then applies
/// its configured cap (5% here). A swap far beyond it reverts in the pool
/// even though the user asked for no minimum; the same size goes through on
/// Aquarius, which has no such cap.
#[test]
fn phoenix_applies_its_own_spread_cap() {
    let f = setup();
    let amount = RESERVE / 2;
    let user = &f.t.user;
    let (tin, tout) = (&f.token(0).address, &f.token(1).address);
    let before = f.token(0).balance(user);

    let plan = vec![f.env(), f.strand(1, &[f.hop(PHOENIX, 0, 1)])];
    assert!(f.client.try_swap(user, tin, tout, &amount, &0, &f.deadline, &plan).is_err());
    assert_eq!(f.token(0).balance(user), before);

    let plan = vec![f.env(), f.strand(1, &[f.hop(AQUARIUS, 0, 1)])];
    assert!(f.client.swap(user, tin, tout, &amount, &0, &f.deadline, &plan) > 0);
}

#[test]
#[should_panic(expected = "Error(Contract, #7023)")] // AquariusTokensMismatch
fn aqua_pool_tokens_of_another_pair_revert() {
    let f = setup();
    let mut hop = f.hop(AQUARIUS, 0, 1);
    hop.aqua_pool_tokens = f.aqua_12.tokens.clone();
    let plan = vec![f.env(), f.strand(1, &[hop])];
    f.swap(0, 1, 0, &plan);
}

/// Aquarius pools with more than two tokens are out of the router's scope.
#[test]
#[should_panic(expected = "Error(Contract, #7022)")] // AquariusPoolNotPair
fn aqua_pool_with_three_tokens_reverts() {
    let f = setup();
    let mut fill = f.fill(AQUARIUS, 0, 1, 1);
    fill.aqua_pool_tokens.push_back(f.token(2).address.clone());
    let stages = vec![f.env(), f.stage(0, &[fill])];
    f.swap_merge(0, 1, 0, &stages);
}

/// A failure inside a venue or token reaches the caller with that contract's
/// own code, and those stay below 7000. Without this an integrator could not
/// tell "Phoenix refused the spread" from a refusal by the executor.
#[test]
fn venue_and_token_errors_keep_their_own_codes() {
    let f = setup();
    let (tin, tout) = (&f.token(0).address, &f.token(1).address);
    let error = |user: &Address, venue: u32, amount: i128| {
        let plan = vec![f.env(), f.strand(1, &[f.hop(venue, 0, 1)])];
        let r = f.client.try_swap(user, tin, tout, &amount, &0, &f.deadline, &plan);
        r.err().unwrap().unwrap()
    };
    let user = &f.t.user;
    let codes = [
        error(user, PHOENIX, RESERVE / 2),                    // spread cap
        error(user, SOROSWAP, 1),                             // too little to swap
        error(&Address::generate(f.env()), SOROSWAP, AMOUNT), // no balance
    ];
    for e in codes {
        assert!(e.is_type(ScErrorType::Contract) && e.get_code() < 7000, "{e:?}");
    }
}

/// Naming a Phoenix pool that does not trade the hop's input must revert:
/// the pool address is plan data, and Phoenix has no path to validate.
#[test]
fn phoenix_pool_of_another_pair_reverts() {
    let f = setup();
    let mut hop = f.hop(PHOENIX, 0, 1);
    hop.pool = f.phoenix_12.clone();
    let plan = vec![f.env(), f.strand(1, &[hop])];
    assert!(f
        .client
        .try_swap(
            &f.t.user, &f.token(0).address, &f.token(1).address, &AMOUNT, &0, &f.deadline, &plan,
        )
        .is_err());
}

#[test]
#[should_panic(expected = "Error(Contract, #7020)")] // UnknownVenue
fn unknown_venue_reverts() {
    let f = setup();
    let mut hop = f.hop(PHOENIX, 0, 1);
    hop.venue = 3;
    let plan = vec![f.env(), f.strand(1, &[hop])];
    f.swap(0, 1, 0, &plan);
}
