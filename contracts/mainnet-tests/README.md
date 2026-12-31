# Router against the binaries live on mainnet

`contracts/router` has its own tests against real Soroswap, Aquarius and Phoenix
contracts, but those are older builds. This crate takes the router wasm that
`make build` produced and runs it against the binaries that were live on
mainnet on 2026-12-31.

```bash
cd contracts
make test-mainnet      # part of `make test`
```

It is a workspace of its own because it needs soroban-sdk 29: the live Aquarius
contracts are built for protocol 29 and do not load in the test host of version
25. The version in `../Cargo.toml` decides the bytes of the router, so it stays.

## What is covered

Through `swap` and `swap_merge`: every venue alone in both directions, every
ordered pair of venues in two hops, a split over all three, and a fan-out with
fan-in. Every output must equal the venues' own quotes, the user must pay
exactly `amount_in`, and the executor must end with nothing and publish one
event. A minimum one unit above the quote and an expired deadline must fail with
the executor's own code.

Everything runs in three states of mainnet:

| State | Aquarius router | Phoenix pool |
|---|---|---|
| `Today` | live | as the XLM/USDC pool |
| `NewPhoenixPool` | live | as the factory deploys now |
| `AquariusUpgraded` | the next version | as the XLM/USDC pool |

The Aquarius admin committed the next router for upgrade, to be applied no
earlier than 2027-01-01 08:34:36 UTC. The suite upgrades its router the same
way: commit, wait three days, apply.

The Phoenix pools use the settings of the XLM/USDC pool on mainnet, and Aquarius
takes the same protocol share of the fee. What is not reproduced is the state of
the live pools: reserves, prices and other assets.

## Where the binaries come from

Fetched with `stellar contract fetch --network mainnet` by contract id or by
the hash that contract names in its storage. The Soroswap factory comes from
the project's repository; the router and the pair in the same folder there are
byte-identical to the live ones. `wasm/SHA256SUMS` has the full digests, which
`make test-mainnet` checks first.

| File | sha256 (first 16) | Source |
|---|---|---|
| `soroswap_router` | `4c3db3ebd2d6a2ab` | contract `CAG5LRYQ5JVEUI5TEID72EYOVX44TTUJT5BQR2J6J77FH65PCCFAJDDH` |
| `soroswap_pair` | `18051456816b66f1` | contract `CAM7DY53G63XA4AJRS24Z6VFYAFSSF76C3RZ45BE5YU3FQS5255OOABP` |
| `soroswap_factory` | `5db738b05d914812` | `public/mainnet-deployment-2024-03/` in [soroswap/core](https://github.com/soroswap/core) |
| `aqua_router` | `b369fb31aea78d4b` | contract `CBQDHNBFBZYE4MKPWBSJOPIYLW4SFSXAXUTSXJN76GNKYVYPCKWC6QUK` |
| `aqua_router_next` | `279e70c6e54208ba` | its `FutureWASM`, committed for upgrade |
| `aqua_pool` | `ba2e2579b70bb3bf` | contract `CA6GAFOJCW4MGQQBUCQUSA3CLIH25G4SNKB2JHYKZCVWZTNW5VXMSC4O`, also `ConstantPoolHash` of the router |
| `aqua_pool_stableswap` | `616d95d8dd8ffde2` | `StableSwapPoolHash` of the router |
| `aqua_pool_concentrated` | `ea1bcc8e68fded88` | `ConcentratedPoolHash` of the router |
| `aqua_token` | `72eb5d52c532e78c` | `TokenHash` of the router |
| `aqua_plane` | `bca81fb667f18e8a` | contract `CCABO2IQYDWRGGQ4DYQ73CV3ZFDBRZTEQNDDJMFT7JZO54CLS4RYJROY`, `PoolPlane` |
| `aqua_liquidity_calculator` | `357cead0cec3eeb6` | contract `CCUKQWLMXZRSIRM7EV5LSQ32KTAKKZDQT4K724Z2OBCZVPC3RRXEO6G4`, `LiquidityCalculator` |
| `aqua_config_storage` | `497976cf49e777e5` | contract `CAUJNVN5DWOBCKLV5KPR3KRQBKRI7L2X7VOUAWF5FDISVSQNXCEYITPJ`, `ConfigStorage` |
| `aqua_boost_feed` | `3f605ed5a9e5e0ed` | contract `CBKCROE56TU2FTT3C5CVN676PYVLTOQUQDHHH57GLWDY5VOKSCZPGOFN`, `RewardBoostFeed` |
| `phoenix_factory` | `8fbd78ede40e9d72` | contract `CB4SVAWJA6TSRNOJZ7W2AWFW46D5VR4ZMFZKDIKXEINZCZEGZCJZCKMI` |
| `phoenix_pool_xlm_usdc` | `167ab414a226427d` | contract `CBHCRSVX3ZZ7EGTSYMKPEFGZNWRVCSESQR3UABET4MIW52N4EVU6BIZX`, the XLM/USDC pool |
| `phoenix_pool` | `13b158655e403969` | `lp_wasm_hash` of the factory: what new pools get |
| `phoenix_stake` | `649715de2b14df3c` | `stake_wasm_hash` of the factory |
| `phoenix_token` | `36569aa188be6573` | `token_wasm_hash` of the factory |
| `phoenix_multihop` | `67ba2a36d61df770` | contract `CCLZRD4E72T7JCZCN3P7KNPYNXFYKQCL64ECLX7WP5GNVYPYJGU2IO2G`, `multihop_address` |

Venues upgrade, so this is a snapshot. To see whether one has moved on, fetch it
again and compare the digest:

```bash
stellar contract fetch --network mainnet --out-file /tmp/aqua_router.wasm \
  --id CBQDHNBFBZYE4MKPWBSJOPIYLW4SFSXAXUTSXJN76GNKYVYPCKWC6QUK
sha256sum /tmp/aqua_router.wasm
```
