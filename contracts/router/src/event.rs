use soroban_sdk::{contractevent, Address, Symbol};

/// Published once per successful call, after the payout.
///
/// Topics: "swap", user, token_in, token_out. The individual venue swaps are
/// not repeated here, since the venues publish their own events.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Swap {
    /// Who paid token_in and received token_out.
    #[topic]
    pub user: Address,
    #[topic]
    pub token_in: Address,
    #[topic]
    pub token_out: Address,
    pub amount_in: i128,
    /// The minimum the user asked for.
    pub amount_out_min: i128,
    /// What the contract paid out: the value the call returns.
    pub amount_out: i128,
    /// The function called: "swap" or "swap_merge".
    pub entry_point: Symbol,
}
