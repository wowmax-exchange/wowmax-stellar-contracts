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
    aqua_router, executor, phoenix_pool, phoenix_pool_xlm_usdc, soroswap_router, AquaKind,
    ReleaseStep, World, AQUA_KINDS,
};

const SOROSWAP: u32 = 0;
const AQUARIUS: u32 = 1;
const PHOENIX: u32 = 2;
/// Not venue codes: the other two kinds of Aquarius pool, sent as venue 1.
const AQUARIUS_STABLE: u32 = 101;
const AQUARIUS_CONCENTRATED: u32 = 102;
const ALL: [u32; 5] =
    [SOROSWAP, AQUARIUS, PHOENIX, AQUARIUS_STABLE, AQUARIUS_CONCENTRATED];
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
    /// 2026-12-31, with the Phoenix pool binary of XLM/USDC.
    AquariusBefore,
    /// The same, with the Phoenix pool binary the factory deploys now.
    NewPhoenixPool,
    /// After the whole Aquarius release of 2027-01-01.
    AquariusAfter,
}
const STATES: [Mainnet; 3] =
    [Mainnet::AquariusBefore, Mainnet::NewPhoenixPool, Mainnet::AquariusAfter];

fn setup(state: Mainnet) -> Fixture {
    let w = World::new(match state {
        Mainnet::NewPhoenixPool => phoenix_pool::WASM,
        _ => phoenix_pool_xlm_usdc::WASM,
    });
    if let Mainnet::AquariusAfter = state {
        w.commit_aquarius_release();
        for step in release_steps(true) {
            w.apply_aquarius_step(step);
        }
    }
    let executor = w.env.register(WASM, ());
    let deadline = Some(w.env.ledger().timestamp() + 300);
    Fixture { w, executor, deadline }
}

/// The transactions of the release. The settings contract goes first, as its
/// earlier deadline on mainnet says; the order of the rest is not known, so
/// the suite takes the router first and the router last.
fn release_steps(router_first: bool) -> std::vec::Vec<ReleaseStep> {
    use ReleaseStep::*;
    let each = |f: fn(AquaKind, usize) -> ReleaseStep| {
        AQUA_KINDS.into_iter().flat_map(move |k| [f(k, 0), f(k, 1)])
    };
    let mut rest = std::vec![Router, Plane, Calculator, Feed];
    rest.extend(each(Pool));
    if !router_first {
        rest.reverse();
    }
    let mut steps = std::vec![Config, ActivateRelease];
    steps.extend(rest);
    steps.extend(each(Enroll));
    steps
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
        let aqua_kind = match venue {
            AQUARIUS => Some(AquaKind::Constant),
            AQUARIUS_STABLE => Some(AquaKind::Stable),
            AQUARIUS_CONCENTRATED => Some(AquaKind::Concentrated),
            _ => None,
        };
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
        if let Some(kind) = aqua_kind {
            hop.venue = AQUARIUS;
            hop.aqua_router = self.w.aqua.router.clone();
            (hop.aqua_pool_tokens, hop.aqua_pool_index) = self.w.aqua_pool(kind, pair);
        } else if venue == SOROSWAP {
            hop.pool = self.w.soroswap_pair(pair);
            hop.soroswap_router = self.w.soroswap.router.clone();
            hop.soroswap_path = vec![self.env(), token_in, token_out];
        } else {
            hop.pool = self.w.phoenix_pool(pair);
        }
        hop
    }

    fn fill(&self, venue: u32, from: usize, to: usize, parts: u32) -> Fill {
        let h = self.hop(venue, from, to);
        Fill {
            venue: h.venue,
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
        match h.venue {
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

    /// token 0 over three venues into token 1, and the pooled total over three
    /// venues into token 2. `aquarius` is the kind of Aquarius pool to use.
    fn fan_in(&self, aquarius: u32) {
        let f = self;
        let mid = f.quote(SOROSWAP, 0, 1, AMOUNT * 5 / 10)
            + f.quote(aquarius, 0, 1, AMOUNT * 3 / 10)
            + f.quote(PHOENIX, 0, 1, AMOUNT * 2 / 10);
        let (phoenix, soroswap) = (mid / 4, mid * 2 / 4);
        let q = f.quote(PHOENIX, 1, 2, phoenix)
            + f.quote(SOROSWAP, 1, 2, soroswap)
            + f.quote(aquarius, 1, 2, mid - phoenix - soroswap);
        f.swap_merge(0, 2, q, &[
            f.stage(0, &[
                f.fill(SOROSWAP, 0, 1, 5),
                f.fill(aquarius, 0, 1, 3),
                f.fill(PHOENIX, 0, 1, 2),
            ]),
            f.stage(1, &[
                f.fill(PHOENIX, 1, 2, 1),
                f.fill(SOROSWAP, 1, 2, 2),
                f.fill(aquarius, 1, 2, 1),
            ]),
        ]);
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

/// The Aquarius release is many transactions, and swaps land between them. After
/// each one, every kind of Aquarius pool must still work in both directions,
/// and so must a route that fans out over all venues and back in.
#[test]
fn every_step_of_the_aquarius_release() {
    for router_first in [true, false] {
        let mut f = setup(Mainnet::AquariusBefore);
        f.w.commit_aquarius_release();
        f.deadline = Some(f.env().ledger().timestamp() + 300);
        for step in release_steps(router_first) {
            f.w.apply_aquarius_step(step);
            std::println!("after {step:?}");
            for venue in [AQUARIUS, AQUARIUS_STABLE, AQUARIUS_CONCENTRATED] {
                for (from, to) in [(0, 1), (1, 0)] {
                    let q = f.quote(venue, from, to, AMOUNT);
                    f.swap(from, to, q, &[f.strand(1, &[f.hop(venue, from, to)])]);
                }
                f.fan_in(venue);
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
        for aquarius in [AQUARIUS, AQUARIUS_STABLE, AQUARIUS_CONCENTRATED] {
            setup(state).fan_in(aquarius);
        }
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
