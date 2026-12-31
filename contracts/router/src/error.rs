use soroban_sdk::contracterror;

/// Why a call was refused.
///
/// A venue's or token's own contract error reaches the caller unchanged when
/// it fails inside a route, so these codes start at 7000, above every code
/// Soroswap, Aquarius, Phoenix and the Stellar Asset Contract use: a code from
/// 7000 up is the executor's verdict, a lower one is the venue's or token's.
/// Codes are part of the interface and are never renumbered.
#[contracterror]
#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    // ---- arguments ----
    /// amount_in is zero or negative.
    AmountInNotPositive = 7001,
    /// amount_out_min is negative.
    AmountOutMinNegative = 7002,
    /// token_in and token_out are the same token.
    SameToken = 7003,
    /// The ledger time is past the deadline.
    DeadlinePassed = 7004,

    // ---- plan ----
    /// The plan has no strands, or no stages.
    EmptyPlan = 7010,
    /// A strand has no hops, or a stage has no fills.
    EmptyBranch = 7011,
    /// A strand or fill has parts == 0.
    ZeroWeight = 7012,
    /// A strand's or fill's share of the amount rounds down to zero.
    ShareRoundsToZero = 7013,
    /// A hop or fill would swap a token for itself.
    SameTokenHop = 7014,
    /// A strand does not start at token_in.
    WrongFirstToken = 7015,
    /// A hop does not take the token the previous hop produced.
    BrokenHopChain = 7016,
    /// A strand does not end at token_out.
    WrongLastToken = 7017,
    /// A stage names a token this call has none of.
    StageTokenNotHeld = 7018,
    /// The plan would leave a token other than token_out in the contract.
    UnspentToken = 7019,
    /// venue is not 0 (Soroswap), 1 (Aquarius) or 2 (Phoenix).
    UnknownVenue = 7020,
    /// soroswap_path is not exactly [token_in, token_out] of the hop.
    SoroswapPathMismatch = 7021,
    /// aqua_pool_tokens does not have exactly two tokens.
    AquariusPoolNotPair = 7022,
    /// aqua_pool_tokens are not the two tokens of the hop.
    AquariusTokensMismatch = 7023,

    // ---- execution ----
    /// The contract was credited less, or more, than amount_in.
    InputNotReceived = 7030,
    /// A venue did not take exactly the amount it was handed.
    InputNotConsumed = 7031,
    /// A venue delivered nothing.
    NoOutput = 7032,
    /// The total output is below amount_out_min.
    AmountOutMinNotMet = 7033,
    /// The contract gained less token_out than the plan produced.
    AccountingMismatch = 7034,
    /// The Soroswap router returned no amounts.
    EmptyVenueResponse = 7035,
}
