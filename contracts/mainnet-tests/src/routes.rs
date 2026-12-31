//! Every venue alone, every pair of venues, a split and a fan-in, through both
//! entry points. Each output must equal the venues' own quotes.
//!
//! `mock_all_auths()` does not relax `authorize_as_current_contract`, so a swap
//! that goes through also proves that the executor pre-authorized the transfer
//! the live contract really makes.

use soroban_sdk::testutils::Events as _;
use soroban_sdk::{vec, Address, BytesN, Env, Event as _, Symbol, Vec};

use crate::venues::executor::{Client, Error, Fill, Hop, Stage, Strand, WASM};
use crate::venues::{
    aqua_router, executor, phoenix_pool, phoenix_pool_xlm_usdc, soroswap_router, World,
};

const SOROSWAP: u32 = 0;
const AQUARIUS: u32 = 1;
const PHOENIX: u32 = 2;
const ALL: [u32; 3] = [SOROSWAP, AQUARIUS, PHOENIX];
/// 0.1% of a reserve.
const AMOUNT: i128 = 10_000_0000000;

struct Fixture {
    w: World,
    executor: Address,
    deadline: Option<u64>,
}

/// The states of mainnet the suite covers.
#[derive(Clone, Copy, Debug)]
enum Mainnet {
    /// As it is today, with the Phoenix pool binary of XLM/USDC.
    Today,
    /// The same, with the Phoenix pool binary the factory deploys now.
    NewPhoenixPool,
    /// After the Aquarius router upgrade scheduled for 2027-01-01.
    AquariusUpgraded,
}
const STATES: [Mainnet; 3] =
    [Mainnet::Today, Mainnet::NewPhoenixPool, Mainnet::AquariusUpgraded];

fn setup(state: Mainnet) -> Fixture {
    let w = World::new(match state {
        Mainnet::NewPhoenixPool => phoenix_pool::WASM,
        _ => phoenix_pool_xlm_usdc::WASM,
    });
    if let Mainnet::AquariusUpgraded = state {
        w.upgrade_aquarius();
    }
    let executor = w.env.register(WASM, ());
    let deadline = Some(w.env.ledger().timestamp() + 300);
    Fixture { w, executor, deadline }
}

impl Fixture {
    fn env(&self) -> &Env {
        &self.w.env
    }

    fn client(&self) -> Client<'_> {
        Client::new(&self.w.env, &self.executor)
    }

    /// A hop between neighbouring tokens (0/1 or 1/2). Fields the venue does
    /// not use carry placeholders, as the planner emits them.
    fn hop(&self, venue: u32, from: usize, to: usize) -> Hop {
        let pair = from.min(to);
        let (token_in, token_out) = (self.w.tokens[from].clone(), self.w.tokens[to].clone());
        let unused = self.executor.clone();
        let mut hop = Hop {
            venue,
            pool: unused.clone(),
            token_in: token_in.clone(),
            token_out: token_out.clone(),
            aqua_router: unused.clone(),
            aqua_pool_tokens: Vec::new(self.env()),
            aqua_pool_index: BytesN::from_array(self.env(), &[0; 32]),
            soroswap_router: unused,
            soroswap_path: Vec::new(self.env()),
        };
        match venue {
            SOROSWAP => {
                hop.pool = self.w.soroswap_pair(pair);
                hop.soroswap_router = self.w.soroswap.router.clone();
                hop.soroswap_path = vec![self.env(), token_in, token_out];
            }
            AQUARIUS => {
                hop.aqua_router = self.w.aqua.router.clone();
                (hop.aqua_pool_tokens, hop.aqua_pool_index) = self.w.aqua_pool(pair);
            }
            _ => hop.pool = self.w.phoenix_pool(pair),
        }
        hop
    }

    fn fill(&self, venue: u32, from: usize, to: usize, parts: u32) -> Fill {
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

    fn strand(&self, parts: u32, hops: &[Hop]) -> Strand {
        Strand { parts, hops: Vec::from_slice(self.env(), hops) }
    }

    fn stage(&self, token: usize, fills: &[Fill]) -> Stage {
        Stage {
            token: self.w.tokens[token].clone(),
            fills: Vec::from_slice(self.env(), fills),
        }
    }

    /// The venue's own quote against its current reserves.
    fn quote(&self, venue: u32, from: usize, to: usize, amount: i128) -> i128 {
        let h = self.hop(venue, from, to);
        match venue {
            SOROSWAP => soroswap_router::Client::new(self.env(), &h.soroswap_router)
                .router_get_amounts_out(&amount, &h.soroswap_path)
                .last()
                .unwrap(),
            AQUARIUS => aqua_router::Client::new(self.env(), &h.aqua_router).estimate_swap(
                &h.aqua_pool_tokens,
                &h.token_in,
                &h.token_out,
                &h.aqua_pool_index,
                &(amount as u128),
            ) as i128,
            _ => phoenix_pool::Client::new(self.env(), &h.pool)
                .simulate_swap(&h.token_in, &amount)
                .ask_amount,
        }
    }

    fn swap(&self, from: usize, to: usize, expected: i128, plan: &[Strand]) {
        let plan = Vec::from_slice(self.env(), plan);
        self.run("swap", from, to, expected, |user, tin, tout| {
            self.client().swap(user, tin, tout, &AMOUNT, &expected, &self.deadline, &plan)
        })
    }

    fn swap_merge(&self, from: usize, to: usize, expected: i128, stages: &[Stage]) {
        let stages = Vec::from_slice(self.env(), stages);
        self.run("swap_merge", from, to, expected, |user, tin, tout| {
            self.client().swap_merge(user, tin, tout, &AMOUNT, &expected, &self.deadline, &stages)
        })
    }

    /// The user pays exactly AMOUNT and receives exactly `expected`, the
    /// executor keeps nothing, and it publishes one event that says so.
    fn run(
        &self,
        entry_point: &str,
        from: usize,
        to: usize,
        expected: i128,
        call: impl Fn(&Address, &Address, &Address) -> i128,
    ) {
        let user = &self.w.user;
        let (tin, tout) = (self.w.token(from), self.w.token(to));
        let (in_before, out_before) = (tin.balance(user), tout.balance(user));
        let out = call(user, &tin.address, &tout.address);
        let events = self.env().events().all().filter_by_contract(&self.executor);
        let event = executor::Swap {
            user: user.clone(),
            token_in: tin.address.clone(),
            token_out: tout.address.clone(),
            amount_in: AMOUNT,
            amount_out_min: expected,
            amount_out: out,
            entry_point: Symbol::new(self.env(), entry_point),
        };
        assert_eq!(events, [event.to_xdr(self.env(), &self.executor)]);
        assert_eq!(out, expected);
        assert_eq!(tin.balance(user), in_before - AMOUNT);
        assert_eq!(tout.balance(user), out_before + out);
        for i in 0..3 {
            assert_eq!(self.w.token(i).balance(&self.executor), 0, "token {i} retained");
        }
    }
}

#[test]
fn each_venue_alone_in_both_directions() {
    for state in STATES {
        for venue in ALL {
            for (from, to) in [(0, 1), (1, 0)] {
                std::println!("{state:?}: venue {venue}, {from} -> {to}");
                let f = setup(state);
                let q = f.quote(venue, from, to, AMOUNT);
                f.swap(from, to, q, &[f.strand(1, &[f.hop(venue, from, to)])]);
                let q = f.quote(venue, from, to, AMOUNT);
                f.swap_merge(from, to, q, &[f.stage(from, &[f.fill(venue, from, to, 1)])]);
            }
        }
    }
}

#[test]
fn every_pair_of_venues_in_two_hops() {
    for state in STATES {
        for first in ALL {
            for second in ALL {
                std::println!("{state:?}: venues {first} -> {second}");
                let f = setup(state);
                let q = f.quote(second, 1, 2, f.quote(first, 0, 1, AMOUNT));
                f.swap(0, 2, q, &[f.strand(1, &[f.hop(first, 0, 1), f.hop(second, 1, 2)])]);
                let q = f.quote(second, 1, 2, f.quote(first, 0, 1, AMOUNT));
                f.swap_merge(0, 2, q, &[
                    f.stage(0, &[f.fill(first, 0, 1, 1)]),
                    f.stage(1, &[f.fill(second, 1, 2, 1)]),
                ]);
            }
        }
    }
}

#[test]
fn split_over_three_venues() {
    for state in STATES {
        let f = setup(state);
        let q = f.quote(SOROSWAP, 0, 1, AMOUNT * 5 / 10)
            + f.quote(AQUARIUS, 0, 1, AMOUNT * 3 / 10)
            + f.quote(PHOENIX, 0, 1, AMOUNT * 2 / 10);
        f.swap(0, 1, q, &[
            f.strand(5, &[f.hop(SOROSWAP, 0, 1)]),
            f.strand(3, &[f.hop(AQUARIUS, 0, 1)]),
            f.strand(2, &[f.hop(PHOENIX, 0, 1)]),
        ]);
    }
}

#[test]
fn fan_in_over_three_venues() {
    for state in STATES {
        let f = setup(state);
        let mid = f.quote(SOROSWAP, 0, 1, AMOUNT * 5 / 10)
            + f.quote(AQUARIUS, 0, 1, AMOUNT * 3 / 10)
            + f.quote(PHOENIX, 0, 1, AMOUNT * 2 / 10);
        let (phoenix, soroswap) = (mid / 4, mid * 2 / 4);
        let q = f.quote(PHOENIX, 1, 2, phoenix)
            + f.quote(SOROSWAP, 1, 2, soroswap)
            + f.quote(AQUARIUS, 1, 2, mid - phoenix - soroswap);
        f.swap_merge(0, 2, q, &[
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
        ]);
    }
}

#[test]
fn no_deadline_is_accepted_by_every_venue() {
    for state in STATES {
        for venue in ALL {
            let mut f = setup(state);
            f.deadline = None;
            let q = f.quote(venue, 0, 1, AMOUNT);
            f.swap(0, 1, q, &[f.strand(1, &[f.hop(venue, 0, 1)])]);
        }
    }
}

/// The executor's own refusals keep their codes against the live venues, and
/// nothing is spent.
#[test]
fn refusals_carry_the_executors_code() {
    for state in STATES {
        for venue in ALL {
            let f = setup(state);
            let user = &f.w.user;
            let (tin, tout) = (&f.w.tokens[0], &f.w.tokens[1]);
            let before = f.w.token(0).balance(user);
            let too_much = f.quote(venue, 0, 1, AMOUNT) + 1;
            let plan = vec![f.env(), f.strand(1, &[f.hop(venue, 0, 1)])];
            let error = |min: i128, deadline: Option<u64>| {
                let r = f.client().try_swap(user, tin, tout, &AMOUNT, &min, &deadline, &plan);
                r.err().unwrap().unwrap()
            };
            assert_eq!(error(too_much, f.deadline), Error::AmountOutMinNotMet.into());
            assert_eq!(error(0, Some(0)), Error::DeadlinePassed.into());
            assert_eq!(f.w.token(0).balance(user), before);
        }
    }
}
