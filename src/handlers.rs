//! axum HTTP handlers: `/health`, `/request` (faucet mints), `/sign` (pool signs).

use std::{future::Future, sync::Arc};

use axum::{extract::State, http::StatusCode, Json};
use quip_protocol_runtime::AccountId;
use serde::Deserialize;
use serde_json::{json, Value};
use sp_core::crypto::Ss58Codec;
use tracing::{error, info, warn};

use crate::{calls, chain::DripPending, client::format_hash, gate::GateDecision, AppState};

type Reply = (StatusCode, Json<Value>);

#[derive(Deserialize)]
pub struct FundRequest {
    pub dest: String,
    pub amount: Option<u128>,
}

pub async fn health(State(state): State<Arc<AppState>>) -> Reply {
    if state.chain.is_ready() {
        reply(StatusCode::OK, json!({ "status": "ok" }))
    } else {
        err(
            StatusCode::SERVICE_UNAVAILABLE,
            "faucet authority, fuse, budget or runtime checks unavailable",
        )
    }
}

fn reply(status: StatusCode, body: Value) -> Reply {
    (status, Json(body))
}

fn err(status: StatusCode, msg: &str) -> Reply {
    reply(status, json!({ "error": msg }))
}

/// pallet-revive `AccountId32Mapper` fallback: an H160 EVM address is backed
/// by the native account `h160 ++ 0xEE * 12`.
fn evm_mapped_account(address: [u8; 20]) -> AccountId {
    let mut bytes = [0xEEu8; 32];
    bytes[..20].copy_from_slice(&address);
    AccountId::from(bytes)
}

/// Parse a dest as SS58, `0x`+64-hex (native AccountId), or `0x`+40-hex (H160
/// EVM address, mapped to its revive-backed native account) into
/// `(account, canonical_key)`.
fn parse_dest(dest: &str) -> Option<(AccountId, String)> {
    let account = match dest.strip_prefix("0x").or_else(|| dest.strip_prefix("0X")) {
        Some(body) => {
            let bytes = hex::decode(body).ok()?;
            match bytes.len() {
                32 => AccountId::from(<[u8; 32]>::try_from(bytes.as_slice()).ok()?),
                20 => evm_mapped_account(<[u8; 20]>::try_from(bytes.as_slice()).ok()?),
                _ => return None,
            }
        }
        None => AccountId::from_ss58check(dest).ok()?,
    };
    let key = format!("0x{}", hex::encode(AsRef::<[u8]>::as_ref(&account)));
    Some((account, key))
}

fn validate(
    req: &FundRequest,
    default_amount: u128,
    max_amount: u128,
) -> Result<(AccountId, String, u128), Reply> {
    let amount = req.amount.unwrap_or(default_amount);
    if amount == 0 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "amount must be a positive integer (plancks)",
        ));
    }
    if amount > max_amount {
        return Err(err(
            StatusCode::BAD_REQUEST,
            &format!("amount exceeds the per-request maximum of {max_amount} plancks"),
        ));
    }
    let (account, key) = parse_dest(&req.dest).ok_or_else(|| {
        err(
            StatusCode::BAD_REQUEST,
            "invalid 'dest': not an SS58 address, 0x+64-hex AccountId, or 0x+40-hex EVM address",
        )
    })?;
    Ok((account, key, amount))
}

fn throttled(retry_after: f64) -> Reply {
    reply(
        StatusCode::TOO_MANY_REQUESTS,
        json!({ "error": "rate limited", "retry_after_seconds": retry_after }),
    )
}

/// Turn a refusal into a reply, and record it.
///
/// Refusals are logged here rather than in `gate.rs` because this is the single
/// funnel both routes pass through, and the only place that knows *which* route
/// was refused. `RateLimited` and `Degraded` answer identically on the wire but
/// are separated in the record: the second one means the balance query failed and
/// the gate fell back to its strict window, which is a fact about the chain
/// connection, not about the caller.
fn map_gate(decision: &GateDecision, route: &str, dest_account: &str) -> Option<Reply> {
    match decision {
        GateDecision::Allow => None,
        GateDecision::RateLimited { retry_after } => {
            info!(
                route,
                dest_account,
                retry_after_seconds = retry_after,
                outcome = "rate_limited",
                "faucet refused"
            );
            Some(throttled(*retry_after))
        }
        GateDecision::Degraded { retry_after } => {
            info!(
                route,
                dest_account,
                retry_after_seconds = retry_after,
                outcome = "degraded",
                "faucet refused"
            );
            Some(throttled(*retry_after))
        }
        GateDecision::InFlight => {
            info!(route, dest_account, outcome = "in_flight", "faucet refused");
            Some(reply(
                StatusCode::TOO_MANY_REQUESTS,
                json!({ "error": "request already in flight for this dest" }),
            ))
        }
        GateDecision::Funded { free } => {
            info!(
                route,
                dest_account,
                free_balance_plancks = %free,
                outcome = "already_funded",
                "faucet refused"
            );
            // Not 403: a Flux host blocks the sender from this port for minutes after
            // seeing one, and behind FDM the sender is the load balancer.
            Some(reply(
                StatusCode::CONFLICT,
                json!({ "error": "destination already funded", "free_balance_plancks": free }),
            ))
        }
        GateDecision::Unavailable => {
            info!(
                route,
                dest_account,
                outcome = "balance_check_unavailable",
                "faucet refused"
            );
            Some(reply(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "error": "balance check unavailable" }),
            ))
        }
    }
}

/// Run a request in a task of its own, and wait for its reply.
///
/// axum drops a handler at its next `await` when the caller hangs up. A drip waits
/// up to `drip_confirm_timeout` for a block, so callers with a shorter timeout do
/// that routinely, and everything after the wait was skipped: the destination
/// stayed reserved, and so refused as "in flight", until a restart, and the
/// transfer that had already been submitted never got its audit record (QUI-2860).
/// Dropping a `JoinHandle` detaches the task instead of stopping it.
async fn run_to_end(
    route: &'static str,
    work: impl Future<Output = Reply> + Send + 'static,
) -> Reply {
    tokio::spawn(work).await.unwrap_or_else(|join_err| {
        error!(route, "request task failed: {join_err}");
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "request failed; see faucet logs",
        )
    })
}

pub async fn request(State(state): State<Arc<AppState>>, Json(req): Json<FundRequest>) -> Reply {
    run_to_end("/request", handle_request(state, req)).await
}

async fn handle_request(state: Arc<AppState>, req: FundRequest) -> Reply {
    if !state.chain.is_ready() {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "faucet unavailable; see operator logs",
        );
    }
    let (account, key, amount) = match validate(&req, state.cfg.amount, state.cfg.max_amount()) {
        Ok(parsed) => parsed,
        Err(resp) => return resp,
    };

    let decision = state.gate.check(&key, &account, &state.chain).await;
    if let Some(resp) = map_gate(&decision, "/request", &key) {
        return resp;
    }

    // Allowed + reserved. Transfer from the base wallet (its nonce lane lets these
    // pipeline concurrently; the authority is only used to top the base wallet up).
    let call = calls::transfer_keep_alive(account, amount);
    let result = state
        .chain
        .submit_lane(
            &state.base.pair,
            &state.base.account,
            &state.base.nonce,
            call,
            state.cfg.drip_confirm_timeout(),
            state.cfg.drip_confirm_poll(),
        )
        .await;
    state.gate.release(&key);

    match result {
        Ok(hash) => {
            state.gate.commit(&key);
            let extrinsic_hash = format_hash(&hash);
            // The audit record. `amount` is u128 and `tracing` has no native
            // value for it, so it goes over as an exact decimal string rather
            // than being narrowed. The extrinsic hash was previously returned to
            // the caller and never logged, which left the record unable to name
            // the transaction it describes.
            info!(
                route = "/request",
                dest = %req.dest,
                dest_account = %key,
                amount_plancks = %amount,
                extrinsic_hash = %extrinsic_hash,
                outcome = "dispensed",
                "faucet dispensed"
            );
            reply(
                StatusCode::OK,
                json!({ "extrinsic_hash": extrinsic_hash, "amount": amount, "dest": req.dest, "dest_account": key }),
            )
        }
        Err(submit_err) => {
            if let Some(pending) = submit_err.downcast_ref::<DripPending>() {
                // Accepted and still queued: it will most likely land in a block or
                // two (QUI-2682). Count the address as funded so it can't queue a
                // second drip meanwhile, and keep 502 (agls reads it as
                // "unconfirmed: check the balance"), but name the transaction.
                state.gate.commit(&key);
                let extrinsic_hash = format_hash(&pending.hash);
                warn!(
                    route = "/request",
                    dest = %req.dest,
                    dest_account = %key,
                    amount_plancks = %amount,
                    extrinsic_hash = %extrinsic_hash,
                    outcome = "pending",
                    "/request drip pending: {submit_err:#}"
                );
                return reply(
                    StatusCode::BAD_GATEWAY,
                    json!({
                        "error": "submitted but not yet included; check the balance before requesting again",
                        "extrinsic_hash": extrinsic_hash,
                    }),
                );
            }
            error!(
                route = "/request",
                dest = %req.dest,
                dest_account = %key,
                amount_plancks = %amount,
                outcome = "submit_failed",
                "/request submit failed: {submit_err:#}"
            );
            err(StatusCode::BAD_GATEWAY, "transfer failed; see faucet logs")
        }
    }
}

pub async fn sign(State(state): State<Arc<AppState>>, Json(req): Json<FundRequest>) -> Reply {
    run_to_end("/sign", handle_sign(state, req)).await
}

async fn handle_sign(state: Arc<AppState>, req: FundRequest) -> Reply {
    if !state.chain.is_ready() {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "faucet unavailable; see operator logs",
        );
    }
    let (account, key, amount) = match validate(&req, state.cfg.amount, state.cfg.max_amount()) {
        Ok(parsed) => parsed,
        Err(resp) => return resp,
    };

    let decision = state.gate.check(&key, &account, &state.chain).await;
    if let Some(resp) = map_gate(&decision, "/sign", &key) {
        return resp;
    }

    let allocated = match state.pool.allocate(amount) {
        Some(allocated) => allocated,
        None => {
            state.gate.release(&key);
            return reply(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "error": "faucet pool temporarily exhausted" }),
            );
        }
    };

    // Fresh on-chain nonce for the pool account (no local counter → no gap).
    let nonce = match state.chain.next_index(&allocated.account).await {
        Ok(nonce) => nonce,
        Err(nonce_err) => {
            error!("/sign nonce fetch failed: {nonce_err:#}");
            state.pool.release(allocated.index);
            state.gate.release(&key);
            return err(StatusCode::BAD_GATEWAY, "sign failed; see faucet logs");
        }
    };
    state.pool.note_nonce(allocated.last_nonce, nonce);

    let call = calls::transfer_keep_alive(account, amount);
    let signed = state
        .pool
        .sign_with(allocated.index, &state.chain, call, nonce);
    state.gate.release(&key);

    match signed {
        Some((signed_extrinsic, hash)) => {
            // Optimistic: a handed-out tx is equivalent to funding.
            state.gate.commit(&key);
            state.pool.complete(allocated.index, amount, nonce);
            let extrinsic_hash = format_hash(&hash);
            // `/sign` hand-outs were entirely invisible before this. The signed
            // extrinsic itself is deliberately NOT logged: it is a replayable
            // artifact, and the hash identifies it just as well.
            info!(
                route = "/sign",
                dest = %req.dest,
                dest_account = %key,
                amount_plancks = %amount,
                extrinsic_hash = %extrinsic_hash,
                from = %allocated.account.to_ss58check(),
                nonce,
                outcome = "signed",
                "faucet signed"
            );
            reply(
                StatusCode::OK,
                json!({
                    "signed_extrinsic": signed_extrinsic,
                    "extrinsic_hash": extrinsic_hash,
                    "nonce": nonce,
                    "from": allocated.account.to_ss58check(),
                    "amount": amount,
                    "dest": req.dest,
                    "dest_account": key,
                    "mode": "hybrid",
                }),
            )
        }
        None => {
            state.pool.release(allocated.index);
            err(StatusCode::BAD_GATEWAY, "sign failed; see faucet logs")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Write, net::TcpStream, time::Duration};

    use axum::{routing::post, Router};
    use tokio::sync::mpsc;

    use super::*;

    /// Serve one route whose work reports when it starts and when it ends, hang up
    /// on it halfway, and tell whether the work still got to its end.
    async fn ends_after_hangup(detached: bool) -> bool {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let app = Router::new().route(
            "/",
            post(move || {
                let work = async move {
                    tx.send("started").expect("test is listening");
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    tx.send("ended").expect("test is listening");
                    err(StatusCode::OK, "")
                };
                async move {
                    if detached {
                        run_to_end("/", work).await
                    } else {
                        work.await
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move { axum::serve(listener, app).await });

        let mut caller = TcpStream::connect(addr).expect("connect");
        caller
            .write_all(b"POST / HTTP/1.1\r\nhost: faucet\r\ncontent-length: 0\r\n\r\n")
            .expect("send");
        assert_eq!(rx.recv().await, Some("started"));
        drop(caller);

        let ended = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await;
        server.abort();
        matches!(ended, Ok(Some("ended")))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_ends_even_if_its_caller_hangs_up() {
        // The first line is why `run_to_end` exists: without it, axum stops the work.
        assert!(!ends_after_hangup(false).await);
        assert!(ends_after_hangup(true).await);
    }

    #[tokio::test]
    async fn a_request_that_panics_answers_500() {
        let reply = run_to_end("/", async { panic!("on purpose") }).await;
        assert_eq!(reply.0, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn parse_dest_accepts_ss58() {
        let account = AccountId::from([7u8; 32]);
        let ss58 = account.to_ss58check();
        let (parsed, key) = parse_dest(&ss58).expect("SS58 dest should parse");
        assert_eq!(parsed, account);
        assert_eq!(key, format!("0x{}", hex::encode([7u8; 32])));
    }

    #[test]
    fn parse_dest_accepts_native_hex() {
        let dest = format!("0x{}", hex::encode([3u8; 32]));
        let (parsed, key) = parse_dest(&dest).expect("64-hex dest should parse");
        assert_eq!(parsed, AccountId::from([3u8; 32]));
        assert_eq!(key, dest);
    }

    #[test]
    fn parse_dest_maps_evm_address_to_revive_account() {
        // 0x7a718C...4CF9 ++ 0xEE * 12 — the pallet-revive fallback account.
        let (parsed, key) = parse_dest("0x7a718C27469499AaE7c652C0D1A95BD14eCa4CF9")
            .expect("40-hex EVM dest should parse");
        let expected = "7a718c27469499aae7c652c0d1a95bd14eca4cf9eeeeeeeeeeeeeeeeeeeeeeee";
        assert_eq!(
            key,
            format!("0x{expected}"),
            "H160 must map to h160 ++ 0xEE*12"
        );
        assert_eq!(
            AsRef::<[u8]>::as_ref(&parsed),
            hex::decode(expected).unwrap().as_slice()
        );
    }

    #[test]
    fn parse_dest_evm_hex_is_case_insensitive() {
        let lower = parse_dest("0x7a718c27469499aae7c652c0d1a95bd14eca4cf9");
        let checksummed = parse_dest("0x7a718C27469499AaE7c652C0D1A95BD14eCa4CF9");
        assert_eq!(lower.map(|(_, key)| key), checksummed.map(|(_, key)| key));
    }

    fn fund(amount: Option<u128>) -> FundRequest {
        FundRequest {
            dest: format!("0x{}", hex::encode([1u8; 32])),
            amount,
        }
    }

    #[test]
    fn validate_caps_amount() {
        let over = validate(&fund(Some(11)), 10, 10).expect_err("over the cap");
        assert_eq!(over.0, StatusCode::BAD_REQUEST);
        assert!(over.1 .0["error"].as_str().unwrap().contains("10 plancks"));

        assert_eq!(validate(&fund(Some(10)), 10, 10).unwrap().2, 10);
        assert_eq!(validate(&fund(None), 10, 10).unwrap().2, 10);
        // A raised --max-amount-plancks admits a larger request.
        assert_eq!(validate(&fund(Some(50)), 10, 50).unwrap().2, 50);
    }

    #[test]
    fn parse_dest_rejects_bad_lengths_and_input() {
        assert!(parse_dest("0xabcd").is_none());
        assert!(parse_dest(&format!("0x{}", "ab".repeat(21))).is_none());
        assert!(parse_dest("0xnot-hex-at-all").is_none());
        assert!(parse_dest("").is_none());
        assert!(parse_dest("not-an-address").is_none());
    }

    #[test]
    fn already_funded_replies_409_with_the_balance() {
        let (status, Json(body)) = map_gate(&GateDecision::Funded { free: 42 }, "/request", "0xab")
            .expect("a funded dest is refused");
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], "destination already funded");
        assert_eq!(body["free_balance_plancks"], 42);
    }
}
