//! Deploys Soroswap, Aquarius and Phoenix from their mainnet binaries into one
//! `Env`, each with pools for token 0/1 and for token 1/2, and replays the
//! Aquarius release of 2027-01-01 on top.

use soroban_sdk::testutils::{Address as _, Ledger as _};
use soroban_sdk::token::{StellarAssetClient, TokenClient};
use soroban_sdk::{Address, BytesN, Env, IntoVal, Map, String, Symbol, Vec};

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
    aqua_pool = "wasm/aqua_pool.wasm";
    aqua_pool_stableswap = "wasm/aqua_pool_stableswap.wasm";
    aqua_pool_concentrated = "wasm/aqua_pool_concentrated.wasm";
    aqua_token = "wasm/aqua_token.wasm";
    aqua_plane = "wasm/aqua_plane.wasm";
    aqua_liquidity_calculator = "wasm/aqua_liquidity_calculator.wasm";
    aqua_config_storage = "wasm/aqua_config_storage.wasm";
    aqua_boost_feed = "wasm/aqua_boost_feed.wasm";
    aqua_gauge = "wasm/aqua_gauge.wasm";
    aqua_vault = "wasm/aqua_vault.wasm";
    aqua_router_next = "wasm/aqua_router_next.wasm";
    aqua_pool_next = "wasm/aqua_pool_next.wasm";
    aqua_pool_stableswap_next = "wasm/aqua_pool_stableswap_next.wasm";
    aqua_pool_concentrated_next = "wasm/aqua_pool_concentrated_next.wasm";
    aqua_token_next = "wasm/aqua_token_next.wasm";
    aqua_plane_next = "wasm/aqua_plane_next.wasm";
    aqua_liquidity_calculator_next = "wasm/aqua_liquidity_calculator_next.wasm";
    aqua_config_storage_next = "wasm/aqua_config_storage_next.wasm";
    aqua_boost_feed_next = "wasm/aqua_boost_feed_next.wasm";
    aqua_gauge_next = "wasm/aqua_gauge_next.wasm";
    aqua_vault_next = "wasm/aqua_vault_next.wasm";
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

/// The three kinds of Aquarius pool. The executor does not tell them apart:
/// it names a pool by its tokens and index, and the router does the rest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AquaKind {
    Constant,
    Stable,
    Concentrated,
}
pub const AQUA_KINDS: [AquaKind; 3] =
    [AquaKind::Constant, AquaKind::Stable, AquaKind::Concentrated];

struct AquaPool {
    tokens: Vec<Address>,
    index: BytesN<32>,
    address: Address,
}

pub struct Aquarius {
    pub router: Address,
    admin: Address,
    config: Address,
    plane: Address,
    calculator: Address,
    feed: Address,
    /// By kind, then by token pair.
    pools: [[AquaPool; 2]; 3],
}

/// One transaction of the Aquarius release.
#[derive(Clone, Copy, Debug)]
pub enum ReleaseStep {
    Config,
    ActivateRelease,
    Router,
    Plane,
    Calculator,
    Feed,
    Pool(AquaKind, usize),
    Enroll(AquaKind, usize),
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

    pub fn aqua_pool(&self, kind: AquaKind, pair: usize) -> (Vec<Address>, BytesN<32>) {
        let pool = &self.aqua.pools[kind as usize][pair];
        (pool.tokens.clone(), pool.index.clone())
    }

    pub fn phoenix_pool(&self, pair: usize) -> Address {
        self.phoenix.pools[pair].clone()
    }

    /// The release the way the Aquarius admin does it on mainnet: every new
    /// binary is committed first, and nothing can be applied for three days.
    pub fn commit_aquarius_release(&self) {
        let (env, aqua) = (&self.env, &self.aqua);
        let admin = &aqua.admin;
        let upload = |wasm: &[u8]| env.deployer().upload_contract_wasm(wasm);
        let (token, gauge) = (upload(aqua_token_next::WASM), upload(aqua_gauge_next::WASM));
        let vault = upload(aqua_vault_next::WASM);

        let config = aqua_config_storage::Client::new(env, &aqua.config);
        let initial = Symbol::new(env, "InitialRelease").to_val();
        config.set_value(admin, &initial, &self.aquarius_release().into_val(env));
        config.commit_upgrade(admin, &upload(aqua_config_storage_next::WASM));
        aqua_router::Client::new(env, &aqua.router)
            .commit_upgrade(admin, &upload(aqua_router_next::WASM));
        aqua_plane::Client::new(env, &aqua.plane)
            .commit_upgrade(admin, &upload(aqua_plane_next::WASM));
        aqua_liquidity_calculator::Client::new(env, &aqua.calculator)
            .commit_upgrade(admin, &upload(aqua_liquidity_calculator_next::WASM));
        aqua_boost_feed::Client::new(env, &aqua.feed)
            .commit_upgrade(admin, &upload(aqua_boost_feed_next::WASM));
        for pair in 0..2 {
            let pool = |kind: AquaKind| &aqua.pools[kind as usize][pair].address;
            aqua_pool::Client::new(env, pool(AquaKind::Constant))
                .commit_upgrade(admin, &upload(aqua_pool_next::WASM), &token, &gauge);
            aqua_pool_stableswap::Client::new(env, pool(AquaKind::Stable))
                .commit_upgrade(admin, &upload(aqua_pool_stableswap_next::WASM), &token, &gauge);
            aqua_pool_concentrated::Client::new(env, pool(AquaKind::Concentrated)).commit_upgrade(
                admin,
                &upload(aqua_pool_concentrated_next::WASM),
                &token,
                &gauge,
                &vault,
            );
        }

        let router = aqua_router::Client::new(env, &aqua.router);
        assert!(router.try_apply_upgrade(admin).is_err(), "no delay");
        env.ledger().set_timestamp(env.ledger().timestamp() + 3 * DAY + 1);
    }

    /// The binaries the release names, as committed on mainnet.
    fn aquarius_release(&self) -> Map<aqua_config_storage_next::Family, BytesN<32>> {
        use aqua_config_storage_next::Family;
        let upload = |wasm: &[u8]| self.env.deployer().upload_contract_wasm(wasm);
        Map::from_array(
            &self.env,
            [
                (Family::Constant, upload(aqua_pool_next::WASM)),
                (Family::Stable, upload(aqua_pool_stableswap_next::WASM)),
                (Family::Concentrated, upload(aqua_pool_concentrated_next::WASM)),
                (Family::LpToken, upload(aqua_token_next::WASM)),
                (Family::Gauge, upload(aqua_gauge_next::WASM)),
                (Family::Vault, upload(aqua_vault_next::WASM)),
            ],
        )
    }

    pub fn apply_aquarius_step(&self, step: ReleaseStep) {
        let (env, aqua) = (&self.env, &self.aqua);
        let admin = &aqua.admin;
        match step {
            ReleaseStep::Config => {
                aqua_config_storage::Client::new(env, &aqua.config).apply_upgrade(admin);
            }
            ReleaseStep::ActivateRelease => {
                let config = aqua_config_storage_next::Client::new(env, &aqua.config);
                assert!(config.get_active_release().is_none());
                config.apply_initial_release(admin, &self.aquarius_release());
                assert!(config.get_active_release().is_some());
            }
            ReleaseStep::Router => {
                let router = aqua_router::Client::new(env, &aqua.router);
                let before = router.version();
                router.apply_upgrade(admin);
                assert_ne!(router.version(), before);
            }
            ReleaseStep::Plane => {
                aqua_plane::Client::new(env, &aqua.plane).apply_upgrade(admin);
            }
            ReleaseStep::Calculator => {
                aqua_liquidity_calculator::Client::new(env, &aqua.calculator).apply_upgrade(admin);
            }
            ReleaseStep::Feed => {
                aqua_boost_feed::Client::new(env, &aqua.feed).apply_upgrade(admin);
            }
            // `apply_upgrade` and `version` are the same call for all kinds.
            ReleaseStep::Pool(kind, pair) => {
                let pool =
                    aqua_pool::Client::new(env, &aqua.pools[kind as usize][pair].address);
                let before = pool.version();
                pool.apply_upgrade(admin);
                assert_ne!(pool.version(), before);
            }
            ReleaseStep::Enroll(kind, pair) => {
                let pool =
                    aqua_pool_next::Client::new(env, &aqua.pools[kind as usize][pair].address);
                pool.enroll_shared_release(admin);
                assert!(pool.get_shared_release_owner().is_some());
            }
        }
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
        let settings = aqua_config_storage::Client::new(env, &config);
        for (key, wasm) in [("GaugeWASM", aqua_gauge::WASM), ("VaultWASM", aqua_vault::WASM)] {
            let key = Vec::from_array(env, [Symbol::new(env, key)]).to_val();
            settings.set_value(&admin, &key, &upload(wasm).to_val());
        }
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

        let pools = AQUA_KINDS.map(|kind| {
            pairs.map(|(a, b)| {
                let sorted = if a < b { [a.clone(), b.clone()] } else { [b.clone(), a.clone()] };
                let tokens = Vec::from_array(env, sorted);
                let fee_token = StellarAssetClient::new(env, &reward_token);
                fee_token.mint(provider, &(creation_fee as i128));
                let (index, address) = match kind {
                    AquaKind::Constant => router.init_standard_pool(provider, &tokens, &30),
                    AquaKind::Stable => router.init_stableswap_pool(provider, &tokens, &10),
                    AquaKind::Concentrated => {
                        router.init_concentrated_pool(provider, &tokens, &30)
                    }
                };
                let amounts = Vec::from_array(env, [RESERVE as u128; 2]);
                router.deposit(provider, &tokens, &index, &amounts, &0);
                AquaPool { tokens, index, address }
            })
        });
        Aquarius {
            router: router_id, admin, config, plane, calculator: calculator_id, feed, pools,
        }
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
