//! Real-Aquarius fixture: a live Aquarius router with its pool, plane,
//! calculator and token contracts, deployed from the upstream wasm in
//! `adapters/aqua/aqua_contracts/` into an existing `Env`.
//!
//! It takes the `Env` from the caller rather than creating one, so that
//! Aquarius pools can sit next to Soroswap and Phoenix pools over the same
//! tokens and a single route can cross all three.

use soroban_sdk::{testutils::Address as _, Address, BytesN, Env, Symbol, Vec};

pub mod router {
    soroban_sdk::contractimport!(
        file = "../adapters/aqua/aqua_contracts/soroban_liquidity_pool_router_contract.wasm"
    );
}
pub use router::Client as AquaRouter;

pub mod token {
    soroban_sdk::contractimport!(
        file = "../adapters/aqua/aqua_contracts/soroban_token_contract.wasm"
    );
}

pub mod standard_pool {
    soroban_sdk::contractimport!(
        file = "../adapters/aqua/aqua_contracts/soroban_liquidity_pool_contract.wasm"
    );
}

pub mod stableswap_pool {
    soroban_sdk::contractimport!(
        file = "../adapters/aqua/aqua_contracts/soroban_liquidity_pool_stableswap_contract.wasm"
    );
}

mod pool_plane {
    soroban_sdk::contractimport!(
        file = "../adapters/aqua/aqua_contracts/soroban_liquidity_pool_plane_contract.wasm"
    );
}

mod liquidity_calculator {
    soroban_sdk::contractimport!(
        file = "../adapters/aqua/aqua_contracts/soroban_liquidity_pool_liquidity_calculator_contract.wasm"
    );
}

mod reward_boost_feed {
    soroban_sdk::contractimport!(
        file = "../adapters/aqua/aqua_contracts/soroban_locker_feed_contract.wasm"
    );
}

const POOL_CREATION_FEE: i128 = 1_0000000;

/// One seeded constant-product pool.
#[derive(Clone)]
pub struct AquaPool {
    /// The pool's token vector in the order Aquarius stores it.
    pub tokens: Vec<Address>,
    /// The pool hash the router looks the pool up by.
    pub index: BytesN<32>,
    pub address: Address,
}

pub struct AquaFixture<'a> {
    pub env: Env,
    pub router: AquaRouter<'a>,
    reward_token: token::Client<'a>,
}

impl<'a> AquaFixture<'a> {
    pub fn deploy(env: &Env) -> Self {
        let admin = Address::generate(env);
        let rewards_admin = Address::generate(env);
        let operations_admin = Address::generate(env);
        let pause_admin = Address::generate(env);
        let emergency_pause_admin = Address::generate(env);
        let emergency_admin = Address::generate(env);

        let new_token = || {
            let issuer = Address::generate(env);
            token::Client::new(env, &env.register_stellar_asset_contract_v2(issuer).address())
        };
        let reward_token = new_token();
        let reward_boost_token = new_token();

        let router = AquaRouter::new(env, &env.register(router::WASM, ()));
        router.init_admin(&admin);
        router.set_privileged_addrs(
            &admin,
            &rewards_admin,
            &operations_admin,
            &pause_admin,
            &Vec::from_array(env, [emergency_pause_admin.clone()]),
        );

        let upload = |wasm: &[u8]| env.deployer().upload_contract_wasm(wasm);
        router.set_pool_hash(&admin, &upload(standard_pool::WASM));
        router.set_stableswap_pool_hash(&admin, &upload(stableswap_pool::WASM));
        router.set_token_hash(&admin, &upload(token::WASM));
        router.set_reward_token(&admin, &reward_token.address);
        router.configure_init_pool_payment(
            &admin,
            &reward_token.address,
            &(POOL_CREATION_FEE as u128),
            &(POOL_CREATION_FEE as u128),
            &Address::generate(env),
        );

        let boost_feed = env.register(
            reward_boost_feed::WASM,
            reward_boost_feed::Args::__constructor(
                &admin,
                &operations_admin,
                &emergency_pause_admin,
            ),
        );
        router.set_reward_boost_config(&admin, &reward_boost_token.address, &boost_feed);

        let role = Symbol::new(env, "EmergencyAdmin");
        router.commit_transfer_ownership(&admin, &role, &emergency_admin);
        router.apply_transfer_ownership(&admin, &role);

        let plane = env.register(pool_plane::WASM, ());
        router.set_pools_plane(&admin, &plane);
        let calculator =
            liquidity_calculator::Client::new(env, &env.register(liquidity_calculator::WASM, ()));
        calculator.init_admin(&admin);
        calculator.set_pools_plane(&admin, &plane);
        router.set_liquidity_calculator(&admin, &calculator.address);

        AquaFixture { env: env.clone(), router, reward_token }
    }

    /// Create a 0.3% constant-product pool and seed it with `amount_a` /
    /// `amount_b`, which `provider` must already hold.
    pub fn create_pool(
        &self,
        provider: &Address,
        token_a: &Address,
        amount_a: i128,
        token_b: &Address,
        amount_b: i128,
    ) -> AquaPool {
        // Aquarius requires the token vector sorted by contract id.
        let (tokens, amounts) = if token_a < token_b {
            ([token_a.clone(), token_b.clone()], [amount_a as u128, amount_b as u128])
        } else {
            ([token_b.clone(), token_a.clone()], [amount_b as u128, amount_a as u128])
        };
        let tokens = Vec::from_array(&self.env, tokens);

        self.reward_token.mint(provider, &POOL_CREATION_FEE);
        let (index, address) = self.router.init_standard_pool(provider, &tokens, &30);
        self.router.deposit(
            provider,
            &tokens,
            &index,
            &Vec::from_array(&self.env, amounts),
            &0,
        );
        AquaPool { tokens, index, address }
    }
}
