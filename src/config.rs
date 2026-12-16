//! CLI configuration.

use std::time::Duration;

use clap::Parser;

/// Default dispense per request: 10 UNIT on 12-decimal chains (ED is 0.001 UNIT
/// and a transfer fee ~0.00076 UNIT, so this is ~13k transactions of headroom).
pub const DEFAULT_AMOUNT_PLANCKS: u128 = 10_000_000_000_000;

#[derive(Parser, Debug, Clone)]
#[command(
    name = "quip-faucet",
    about = "Concurrent dev faucet for Quip substrate chains"
)]
pub struct Config {
    /// Substrate node WebSocket URL. Repeat to add ordered failover nodes.
    #[arg(long = "node-url", required = true)]
    pub node_urls: Vec<String>,

    /// Funder SURI (the Foundation-appointed FaucetOps.Authority). Pool accounts derive from it.
    #[arg(long, default_value = "//Alice", env = "QUIP_FAUCET_FAUCET_KEY")]
    pub faucet_key: String,

    #[arg(long, default_value = "127.0.0.1")]
    pub listen_host: String,
    #[arg(long, default_value_t = 8087)]
    pub port: u16,

    /// Default funding amount in plancks (overridable per request, up to
    /// `--max-amount-plancks`).
    #[arg(long, default_value_t = DEFAULT_AMOUNT_PLANCKS)]
    pub amount: u128,

    /// Largest `amount` a single request may ask for, in plancks. Defaults to
    /// `--amount` (one dispense), so an accidental large request gets a 400
    /// instead of a payout.
    #[arg(long = "max-amount-plancks")]
    pub max_amount: Option<u128>,

    /// Deny when the destination's free balance exceeds this. Defaults to one
    /// dispense: an account already holding a full hand-out doesn't need more,
    /// while dust (e.g. the existential deposit) stays eligible. Set 0 to deny
    /// any account holding funds.
    #[arg(long = "max-funded-balance-plancks", default_value_t = DEFAULT_AMOUNT_PLANCKS)]
    pub max_funded_balance: u128,

    /// Strict fallback window per destination (used when the balance query fails).
    #[arg(long, default_value_t = 60.0)]
    pub rate_limit_seconds: f64,
    /// Lenient window for confirmed-empty destinations (>= block time).
    #[arg(long, default_value_t = 5.0)]
    pub lenient_rate_limit_seconds: f64,
    /// On a balance-query failure, deny (503) instead of falling back to strict.
    #[arg(long, default_value_t = false)]
    pub balance_query_fail_closed: bool,

    /// Pre-funded `/sign` pool size. 0 disables the pool (`/sign` returns 503).
    #[arg(long, default_value_t = 8)]
    pub pool_size: u32,
    #[arg(long, default_value_t = 64)]
    pub pool_max_size: u32,
    #[arg(long, default_value_t = 100 * DEFAULT_AMOUNT_PLANCKS)]
    pub pool_fund_amount: u128,
    #[arg(long, default_value_t = 10 * DEFAULT_AMOUNT_PLANCKS)]
    pub pool_low_watermark: u128,
    #[arg(long, default_value_t = 20.0)]
    pub pool_cooldown_seconds: f64,
    #[arg(long, default_value_t = 30.0)]
    pub pool_replenish_interval_seconds: f64,
    #[arg(long, default_value_t = 30.0)]
    pub pool_idle_grow_seconds: f64,

    /// Top up the base wallet (via direct signed mint) when its balance drops below this many
    /// dispenses of runway (`base_balance < base_min_txns * amount`).
    #[arg(long, default_value_t = 1000)]
    pub base_min_txns: u64,
    /// Top-up target for the base wallet, in dispenses (must exceed base-min-txns).
    #[arg(long, default_value_t = 10_000)]
    pub base_target_txns: u64,
    /// Seconds between base-wallet balance checks / top-ups.
    #[arg(long, default_value_t = 60.0)]
    pub base_monitor_interval_seconds: f64,

    /// Seconds between base-wallet nonce-lane reconcile checks (self-heal a stuck
    /// future-nonce gap; see `spawn_base_nonce_reconcile`).
    #[arg(long, default_value_t = 20.0)]
    pub base_nonce_reconcile_interval_seconds: f64,
    /// Consecutive reconcile checks showing no on-chain nonce progress while the lane
    /// sits ahead, before the lane is resynced. `checks * interval` must exceed
    /// inclusion latency so normal pipelining never trips it (default 3 * 20s = 60s).
    #[arg(long, default_value_t = 3)]
    pub base_nonce_stall_checks: u32,

    /// Max seconds `/request` waits to confirm a drip actually landed on-chain
    /// before treating it as a miss (see `ChainClient::submit_lane`). A drip only
    /// returns 200 once its nonce is observed consumed on-chain. On a miss the
    /// faucet returns 502: with the extrinsic hash if the drip is still in the pool
    /// (lane kept), or after healing the lane inline if it was dropped.
    /// Keep this a few seconds below the slowest caller's timeout: the agls site's
    /// server gives up at 20 s. 15 s covers a drip that lands one or two blocks
    /// (6 s each) behind a burst of other transactions (QUI-2682).
    #[arg(long, default_value_t = 15.0)]
    pub drip_confirm_timeout_seconds: f64,
    /// Seconds between on-chain nonce polls while confirming a drip landed.
    #[arg(long, default_value_t = 1.0)]
    pub drip_confirm_poll_seconds: f64,

    /// Allow running against non-dev chains (skips the startup name guard). UNSAFE.
    /// The env var takes truthy values (`1`/`true`); `0`, `false`, or empty keep the
    /// guard on — nodes.quip.network's compose stack always sets it (default `0`),
    /// so the parser must accept falsey values rather than only flag presence.
    #[arg(
        long,
        default_value_t = false,
        env = "QUIP_FAUCET_ALLOW_ANY_CHAIN",
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub allow_any_chain: bool,
}

impl Config {
    pub fn lenient_window(&self) -> Duration {
        Duration::from_secs_f64(self.lenient_rate_limit_seconds)
    }
    pub fn strict_window(&self) -> Duration {
        Duration::from_secs_f64(self.rate_limit_seconds)
    }
    pub fn pool_cooldown(&self) -> Duration {
        Duration::from_secs_f64(self.pool_cooldown_seconds)
    }
    pub fn idle_grow(&self) -> Duration {
        Duration::from_secs_f64(self.pool_idle_grow_seconds)
    }
    /// Per-request `amount` ceiling: `--max-amount-plancks`, else one dispense.
    pub fn max_amount(&self) -> u128 {
        self.max_amount.unwrap_or(self.amount)
    }
    pub fn balance_query_fail_open(&self) -> bool {
        !self.balance_query_fail_closed
    }
    /// Top up the base wallet when its balance falls below this.
    pub fn base_topup_threshold(&self) -> u128 {
        self.amount.saturating_mul(u128::from(self.base_min_txns))
    }
    /// Refill the base wallet up to this on top-up.
    pub fn base_topup_target(&self) -> u128 {
        self.amount
            .saturating_mul(u128::from(self.base_target_txns))
    }
    pub fn base_monitor_interval(&self) -> Duration {
        Duration::from_secs_f64(self.base_monitor_interval_seconds)
    }
    pub fn base_nonce_reconcile_interval(&self) -> Duration {
        Duration::from_secs_f64(self.base_nonce_reconcile_interval_seconds)
    }
    /// Max wait for a drip to be observed on-chain before it counts as a miss.
    pub fn drip_confirm_timeout(&self) -> Duration {
        Duration::from_secs_f64(self.drip_confirm_timeout_seconds)
    }
    /// Poll interval while confirming a drip landed.
    pub fn drip_confirm_poll(&self) -> Duration {
        Duration::from_secs_f64(self.drip_confirm_poll_seconds)
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::Config;

    fn parse(extra: &[&str]) -> Config {
        let mut argv = vec!["quip-faucet", "--node-url", "ws://localhost:9944"];
        argv.extend(extra);
        Config::try_parse_from(argv).expect("config parses")
    }

    #[test]
    fn max_amount_defaults_to_one_dispense() {
        assert_eq!(parse(&[]).max_amount(), super::DEFAULT_AMOUNT_PLANCKS);
        assert_eq!(parse(&["--amount", "5"]).max_amount(), 5);
        assert_eq!(
            parse(&["--amount", "5", "--max-amount-plancks", "50"]).max_amount(),
            50
        );
    }

    /// Env mutation is process-global, so every QUIP_FAUCET_ALLOW_ANY_CHAIN
    /// scenario lives in one sequential test body (no parallel-test races).
    #[test]
    fn allow_any_chain_flag_and_env() {
        assert!(!parse(&[]).allow_any_chain);
        assert!(parse(&["--allow-any-chain"]).allow_any_chain);

        for truthy in ["1", "true", "yes"] {
            std::env::set_var("QUIP_FAUCET_ALLOW_ANY_CHAIN", truthy);
            assert!(parse(&[]).allow_any_chain, "env {truthy:?} should enable");
        }
        // The compose stack defaults the var to "0": it must parse as
        // guard-on — not error out, as clap's default bool parser would.
        for falsey in ["0", "false", ""] {
            std::env::set_var("QUIP_FAUCET_ALLOW_ANY_CHAIN", falsey);
            assert!(
                !parse(&[]).allow_any_chain,
                "env {falsey:?} should stay off"
            );
        }
        std::env::remove_var("QUIP_FAUCET_ALLOW_ANY_CHAIN");
    }
}
