//! Deploys Soroswap, Aquarius and Phoenix from their mainnet binaries into one
//! `Env`, each with a pool for token 0/1 and one for token 1/2.

use soroban_sdk::testutils::{Address as _, Ledger as _};
use soroban_sdk::token::{StellarAssetClient, TokenClient};
use soroban_sdk::{Address, BytesN, Env, String, Symbol, Vec};

macro_rules! import {
    ($($name:ident = $file:literal;)*) => {$(
        pub mod $name {
            soroban_sdk::contractimport!(file = $file);
        }
    )*};
}

import! {
    executor = "../target/wasm32v1-none/release/wowmax_stellar_router.wasm";
    soroswap_factory = "wasm/soroswap_factory.wasm";
    soroswap_pair = "wasm/soroswap_pair.wasm";
    soroswap_router = "wasm/soroswap_router.wasm";
    aqua_router = "wasm/aqua_router.wasm";
    aqua_router_next = "wasm/aqua_router_next.wasm";
    aqua_pool = "wasm/aqua_pool.wasm";
    aqua_pool_stableswap = "wasm/aqua_pool_stableswap.wasm";
    aqua_pool_concentrated = "wasm/aqua_pool_concentrated.wasm";
    aqua_token = "wasm/aqua_token.wasm";
    aqua_plane = "wasm/aqua_plane.wasm";
    aqua_liquidity_calculator = "wasm/aqua_liquidity_calculator.wasm";
    aqua_config_storage = "wasm/aqua_config_storage.wasm";
    aqua_boost_feed = "wasm/aqua_boost_feed.wasm";
    phoenix_factory = "wasm/phoenix_factory.wasm";
    phoenix_pool = "wasm/phoenix_pool.wasm";
    phoenix_pool_xlm_usdc = "wasm/phoenix_pool_xlm_usdc.wasm";
    phoenix_stake = "wasm/phoenix_stake.wasm";
    phoenix_token = "wasm/phoenix_token.wasm";
    phoenix_multihop = "wasm/phoenix_multihop.wasm";
}

/// Reserve on each side of every pool.
const RESERVE: i128 = 10_000_000_0000000;
/// 2026-12-31 00:00 UTC.
const NOW: u64 = 1_798_675_200;
const DAY: u64 = 86_400;

pub struct Soroswap {
    pub router: Address,
    pairs: [Address; 2],
}

pub struct Aquarius {
    pub router: Address,
    admin: Address,
    pools: [(Vec<Address>, BytesN<32>); 2],
}

pub struct Phoenix {
    pools: [Address; 2],
}

pub struct World {
    pub env: Env,
    pub user: Address,
    pub tokens: [Address; 3],
    pub soroswap: Soroswap,
    pub aqua: Aquarius,
    pub phoenix: Phoenix,
}

impl World {
    /// `phoenix_pool` is the pool binary to use: the XLM/USDC pool on mainnet
    /// runs an older one than the factory deploys today.
    pub fn new(phoenix_pool: &[u8]) -> Self {
        let env = Env::default();
        env.mock_all_auths();
        env.cost_estimate().budget().reset_unlimited();
        env.ledger().set_timestamp(NOW);

        let user = Address::generate(&env);
        let provider = Address::generate(&env);
        let tokens = [(); 3].map(|_| new_token(&env));
        for t in &tokens {
            StellarAssetClient::new(&env, t).mint(&provider, &(RESERVE * 10));
            StellarAssetClient::new(&env, t).mint(&user, &RESERVE);
        }
        let pairs = [(&tokens[0], &tokens[1]), (&tokens[1], &tokens[2])];

        let soroswap = Soroswap::deploy(&env, &provider, pairs);
        let aqua = Aquarius::deploy(&env, &provider, pairs);
        let phoenix = Phoenix::deploy(&env, &provider, pairs, phoenix_pool);
        World { user, tokens, soroswap, aqua, phoenix, env }
    }

    pub fn token(&self, i: usize) -> TokenClient<'_> {
        TokenClient::new(&self.env, &self.tokens[i])
    }

    pub fn soroswap_pair(&self, pair: usize) -> Address {
        self.soroswap.pairs[pair].clone()
    }

    pub fn aqua_pool(&self, pair: usize) -> (Vec<Address>, BytesN<32>) {
        self.aqua.pools[pair].clone()
    }

    pub fn phoenix_pool(&self, pair: usize) -> Address {
        self.phoenix.pools[pair].clone()
    }

    /// Replace the Aquarius router the way its admin does it on mainnet:
    /// commit the new binary, wait out the three-day delay, apply.
    pub fn upgrade_aquarius(&self) {
        let env = &self.env;
        let router = aqua_router::Client::new(env, &self.aqua.router);
        let before = router.version();
        let next = env.deployer().upload_contract_wasm(aqua_router_next::WASM);
        router.commit_upgrade(&self.aqua.admin, &next);
        assert!(router.try_apply_upgrade(&self.aqua.admin).is_err(), "no delay");
        env.ledger().set_timestamp(env.ledger().timestamp() + 3 * DAY + 1);
        assert_eq!(router.apply_upgrade(&self.aqua.admin), next);
        assert_ne!(router.version(), before, "the router did not change");
    }
}

fn new_token(env: &Env) -> Address {
    env.register_stellar_asset_contract_v2(Address::generate(env)).address()
}

type Pairs<'a> = [(&'a Address, &'a Address); 2];

impl Soroswap {
    fn deploy(env: &Env, provider: &Address, pairs: Pairs) -> Self {
        let factory_id = env.register(soroswap_factory::WASM, ());
        let factory = soroswap_factory::Client::new(env, &factory_id);
        let pair_hash = env.deployer().upload_contract_wasm(soroswap_pair::WASM);
        factory.initialize(&Address::generate(env), &pair_hash);
        let router_id = env.register(soroswap_router::WASM, ());
        let router = soroswap_router::Client::new(env, &router_id);
        router.initialize(&factory_id);
        let pairs = pairs.map(|(a, b)| {
            let deadline = env.ledger().timestamp() + 60;
            router.add_liquidity(a, b, &RESERVE, &RESERVE, &0, &0, provider, &deadline);
            factory.get_pair(a, b)
        });
        Soroswap { router: router_id, pairs }
    }
}

impl Aquarius {
    fn deploy(env: &Env, provider: &Address, pairs: Pairs) -> Self {
        let admin = Address::generate(env);
        let role = || Address::generate(env);
        let (emergency_admin, operations_admin) = (role(), role());
        let upload = |wasm: &[u8]| env.deployer().upload_contract_wasm(wasm);

        let router_id = env.register(aqua_router::WASM, ());
        let router = aqua_router::Client::new(env, &router_id);
        router.init_admin(&admin);
        let emergency = Symbol::new(env, "EmergencyAdmin");
        router.commit_transfer_ownership(&admin, &emergency, &emergency_admin);
        router.apply_transfer_ownership(&admin, &emergency);
        router.set_privileged_addrs(
            &admin,
            &role(),
            &operations_admin,
            &role(),
            &Vec::from_array(env, [role()]),
            &role(),
        );

        router.set_pool_hash(&admin, &upload(aqua_pool::WASM));
        router.set_stableswap_pool_hash(&admin, &upload(aqua_pool_stableswap::WASM));
        router.set_concentrated_pool_hash(&admin, &upload(aqua_pool_concentrated::WASM));
        router.set_token_hash(&admin, &upload(aqua_token::WASM));

        let config = env.register(aqua_config_storage::WASM, (&admin, &emergency_admin));
        router.init_config_storage(&admin, &config);
        let plane = env.register(aqua_plane::WASM, ());
        aqua_plane::Client::new(env, &plane).init_admin(&admin);
        router.set_pools_plane(&admin, &plane);
        let calculator_id = env.register(aqua_liquidity_calculator::WASM, ());
        let calculator = aqua_liquidity_calculator::Client::new(env, &calculator_id);
        calculator.init_admin(&admin);
        calculator.set_pools_plane(&admin, &plane);
        router.set_liquidity_calculator(&admin, &calculator_id);

        let reward_token = new_token(env);
        router.set_reward_token(&admin, &reward_token);
        let feed =
            env.register(aqua_boost_feed::WASM, (&admin, &operations_admin, &emergency_admin));
        router.set_reward_boost_config(&admin, &new_token(env), &feed);
        // Half of the pool fee goes to the protocol, as on mainnet.
        router.set_protocol_fee_fraction(&admin, &5_000);
        let creation_fee = 300_000_0000000u128;
        router.configure_init_pool_payment(
            &admin, &reward_token, &creation_fee, &creation_fee, &creation_fee, &role(),
        );

        let pools = pairs.map(|(a, b)| {
            let sorted = if a < b { [a.clone(), b.clone()] } else { [b.clone(), a.clone()] };
            let tokens = Vec::from_array(env, sorted);
            StellarAssetClient::new(env, &reward_token).mint(provider, &(creation_fee as i128));
            let (index, _) = router.init_standard_pool(provider, &tokens, &30);
            let amounts = Vec::from_array(env, [RESERVE as u128; 2]);
            router.deposit(provider, &tokens, &index, &amounts, &0);
            (tokens, index)
        });
        Aquarius { router: router_id, admin, pools }
    }
}

impl Phoenix {
    fn deploy(env: &Env, provider: &Address, pairs: Pairs, pool_wasm: &[u8]) -> Self {
        let upload = |wasm: &[u8]| env.deployer().upload_contract_wasm(wasm);
        let pool_hash = upload(pool_wasm);
        let factory_id = env.register(
            phoenix_factory::WASM,
            phoenix_factory::Args::__constructor(
                provider,
                &upload(phoenix_multihop::WASM),
                &pool_hash,
                &pool_hash, // stable pools, not created here
                &upload(phoenix_stake::WASM),
                &upload(phoenix_token::WASM),
                &Vec::from_array(env, [provider.clone()]),
                &7,
            ),
        );
        let factory = phoenix_factory::Client::new(env, &factory_id);
        let pools = pairs.map(|(a, b)| {
            let (token_a, token_b) =
                if a < b { (a.clone(), b.clone()) } else { (b.clone(), a.clone()) };
            // The settings of the XLM/USDC pool on mainnet.
            let init = phoenix_factory::LiquidityPoolInitInfo {
                admin: provider.clone(),
                default_slippage_bps: 2_500,
                fee_recipient: Address::generate(env),
                max_allowed_slippage_bps: 10_000,
                max_allowed_spread_bps: 10_000,
                max_referral_bps: 5_000,
                swap_fee_bps: 50,
                stake_init_info: phoenix_factory::StakeInitInfo {
                    manager: provider.clone(),
                    max_complexity: 10,
                    min_bond: 10,
                    min_reward: 5,
                },
                token_init_info: phoenix_factory::TokenInitInfo { token_a, token_b },
            };
            let pool = factory.create_liquidity_pool(
                provider,
                &init,
                &String::from_str(env, "Pool"),
                &String::from_str(env, "PHO/TEST"),
                &phoenix_factory::PoolType::Xyk,
                &None,
                &100,
                &1_000,
                &None,
            );
            phoenix_pool::Client::new(env, &pool).provide_liquidity(
                provider,
                &Some(RESERVE),
                &None,
                &Some(RESERVE),
                &None,
                &None,
                &None,
                &false,
            );
            pool
        });
        Phoenix { pools }
    }
}
