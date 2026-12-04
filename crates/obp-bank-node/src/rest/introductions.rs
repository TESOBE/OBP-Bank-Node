// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Introductions: how two banks agree, on the chain, which wallet each signs with.
//!
//! Bank A's node pays the minimum to bank B's wallet with a salted commitment over the introduction's details (both banks and wallets, and the introduction it answers). Only the commitment is on the chain, so the public sees that two wallets connected but not which banks they are. The node hands back the details and salt, for bank A to give bank B by other means.
//!
//! Bank B's node lists the introductions paid to its wallet. Its operator checks one independently and accepts it, naming the bank, and may give the details and salt, which are then checked against the commitment. Accepting makes the introducing wallet the one this node expects that bank's promises to be signed with, replacing any remembered before, and sends an introduction back as the reply. Accepting a reply sends nothing more.

// Shared state and the HTTP pieces.
use axum::extract::{Path, State};
// Status codes.
use axum::http::StatusCode;
// Building responses.
use axum::response::{IntoResponse, Response};
// JSON in and out.
use axum::Json;
// Request and response bodies.
use serde::{Deserialize, Serialize};
// Log lines.
use tracing::{error, info, warn};

// The introduction record and its commitment scheme.
use obp_blockchain::{verify_commitment, IntroductionRecord};

// The node's state, and the helpers every bank route uses.
use super::handlers::{bank_on_host, error};
use super::{BankNodeState, HostState};
// The stored introductions.
use crate::evidence::IntroductionRow;

// What to introduce this bank to.
#[derive(Debug, Deserialize)]
pub struct IntroduceRequest {
    // The other bank's id, on this OBP host.
    pub to_bank_id: String,
    // The other bank's wallet, which the introduction pays.
    pub to_wallet: String,
}

// An introduction this node sent, with what the other bank needs to check it.
#[derive(Debug, Serialize)]
pub struct SentIntroduction {
    // The transaction on the chain.
    pub tx_id: String,
    // The commitment on the chain.
    pub commitment: String,
    // The salt: give it to the other bank.
    pub salt: String,
    // The details committed to, as JSON text: give them to the other bank.
    pub preimage: String,
    // The bank introduced to.
    pub to_bank_id: String,
    // Its wallet.
    pub to_wallet: String,
    // The introduction this one answers, if it is a reply.
    pub in_reply_to: Option<String>,
}

// What the operator says when accepting an introduction.
#[derive(Debug, Deserialize)]
pub struct AcceptRequest {
    // The bank the operator has confirmed sent it.
    pub bank_id: String,
    // The details the other bank gave, if any.
    pub preimage: Option<String>,
    // The salt the other bank gave, if any.
    pub salt: Option<String>,
}

// An introduction paid to this node's wallet.
#[derive(Debug, Serialize)]
pub struct ReceivedIntroduction {
    // The transaction on the chain.
    pub tx_id: String,
    // The wallet that signed and paid it.
    pub from_wallet: String,
    // The commitment on the chain.
    pub commitment: String,
    // How many blocks deep it is.
    pub depth: u32,
    // The bank it was accepted as, once accepted.
    pub accepted_as: Option<String>,
    // The reply sent when it was accepted, if any.
    pub reply_tx_id: Option<String>,
}

// The two lists.
#[derive(Debug, Serialize)]
pub struct Introductions {
    // Sent by this node, newest first.
    pub sent: Vec<IntroductionRow>,
    // Paid to this node's wallet, oldest first.
    pub received: Vec<ReceivedIntroduction>,
}

// The answer to an accept.
#[derive(Debug, Serialize)]
pub struct Accepted {
    // The introduction accepted.
    pub tx_id: String,
    // As this bank.
    pub accepted_as: String,
    // Whose wallet this node now expects that bank's promises to be signed with.
    pub wallet: String,
    // The introduction sent back, unless this was itself a reply.
    pub reply: Option<SentIntroduction>,
}

// This node's own wallet, or the error to answer with.
fn own_wallet(state: &BankNodeState) -> Result<String, Response> {
    // Only a chain with a wallet can introduce or be introduced to.
    state.chain.wallet_address().ok_or_else(|| error(StatusCode::CONFLICT, "OBP-BANK-NODE-INTRODUCTION-001", "this node's blockchain has no wallet, so it cannot send or accept introductions"))
}

// A platform error, logged.
fn platform(what: &str, e: impl std::fmt::Display) -> Response {
    // For the operator.
    error!(error = %e, "{what}");
    // For the caller.
    error(StatusCode::INTERNAL_SERVER_ERROR, "OBP-BANK-NODE-PLATFORM-001", what)
}

// Pay an introduction to `to_wallet` and keep it, with the details and salt.
async fn send_introduction(state: &BankNodeState, host_state: &HostState, to_bank_id: &str, to_wallet: &str, in_reply_to: Option<String>) -> Result<SentIntroduction, Response> {
    // The wallet that pays it, and so signs it.
    let from_wallet = own_wallet(state)?;
    // Whole seconds, so the stored details serialise to the same bytes again.
    let introduced_at = chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp(), 0).unwrap_or_else(chrono::Utc::now);
    // The details.
    let record = IntroductionRecord { obp_host: host_state.host.clone(), from_bank_id: host_state.bank_id.clone(), from_wallet, to_bank_id: to_bank_id.to_string(), to_wallet: to_wallet.to_string(), in_reply_to: in_reply_to.clone(), introduced_at };
    // A fresh salt.
    let salt = uuid::Uuid::new_v4().simple().to_string();
    // The commitment over them.
    let commitment = record.commit_v1(salt.as_bytes());
    // The details as text, exactly as committed to.
    let preimage = String::from_utf8(record.canonical_bytes()).map_err(|e| platform("the introduction's details are not text", e))?;
    // Pay it to the other wallet.
    let tx = state.chain.write_introduction(to_wallet, &commitment).await.map_err(|e| {
        // For the operator.
        warn!(to_bank_id, to_wallet, error = %e, "writing an introduction failed");
        // For the caller: the chain refused or could not be reached.
        error(StatusCode::BAD_GATEWAY, "OBP-BANK-NODE-INTRODUCTION-002", format!("the introduction could not be written to the chain: {e}"))
    })?;
    // Kept, so the details and salt can be given again later.
    let row = IntroductionRow { tx_id: tx.tx_id.to_lowercase(), obp_host: host_state.host.clone(), bank_id: host_state.bank_id.clone(), direction: "SENT".into(), other_bank_id: to_bank_id.to_string(), other_wallet: to_wallet.to_string(), commitment: commitment.clone(), salt: Some(salt.clone()), preimage: Some(preimage.clone()), in_reply_to: in_reply_to.clone(), reply_tx_id: None, created_at: chrono::Utc::now().to_rfc3339() };
    // Store it.
    state.evidence.insert_introduction(&row).await.map_err(|e| platform("storing the introduction failed", e))?;
    // Worth a line.
    info!(tx_id = %row.tx_id, to_bank_id, to_wallet, reply = in_reply_to.is_some(), "introduction written");
    // What the other bank needs.
    Ok(SentIntroduction { tx_id: row.tx_id, commitment, salt, preimage, to_bank_id: to_bank_id.to_string(), to_wallet: to_wallet.to_string(), in_reply_to })
}

// POST …/introductions: introduce this bank to another bank's wallet.
pub async fn introduce(State(state): State<BankNodeState>, Path((obp_host, bank_id)): Path<(String, String)>, Json(request): Json<IntroduceRequest>) -> Response {
    // This node's bank on the OBP host named in the URL.
    let host_state = match bank_on_host(&state, &obp_host, &bank_id) {
        // Found.
        Ok(host_state) => host_state,
        // Not this node's bank, or not an OBP host it is on.
        Err(response) => return response,
    };
    // Both fields are needed.
    if request.to_bank_id.trim().is_empty() || request.to_wallet.trim().is_empty() {
        // Say which.
        return error(StatusCode::BAD_REQUEST, "OBP-BANK-NODE-INTRODUCTION-003", "to_bank_id and to_wallet are required");
    }
    // Send it.
    match send_introduction(&state, host_state, request.to_bank_id.trim(), request.to_wallet.trim(), None).await {
        // Written.
        Ok(sent) => (StatusCode::CREATED, Json(sent)).into_response(),
        // Refused.
        Err(response) => response,
    }
}

// GET …/introductions: those sent, and those paid to this node's wallet.
pub async fn list(State(state): State<BankNodeState>, Path((obp_host, bank_id)): Path<(String, String)>) -> Response {
    // This node's bank on the OBP host named in the URL.
    let host_state = match bank_on_host(&state, &obp_host, &bank_id) {
        // Found.
        Ok(host_state) => host_state,
        // Not this node's bank, or not an OBP host it is on.
        Err(response) => return response,
    };
    // What this node keeps.
    let rows = match state.evidence.introductions(&host_state.host, &host_state.bank_id).await {
        // Read.
        Ok(rows) => rows,
        // A local problem.
        Err(e) => return platform("listing introductions failed", e),
    };
    // What the chain shows paid to this node's wallet.
    let paid_to_me = match state.chain.records_paid_to_me(IntroductionRecord::SCHEMA_V1).await {
        // Read.
        Ok(found) => found,
        // The chain cannot be read now.
        Err(e) => return error(StatusCode::BAD_GATEWAY, "OBP-BANK-NODE-INTRODUCTION-004", format!("the chain could not be read: {e}")),
    };
    // Each, with whether it was accepted.
    let received = paid_to_me.into_iter().map(|(tx_id, record)| {
        // The accepted row for it, if any.
        let accepted = rows.iter().find(|row| row.direction == "ACCEPTED" && row.tx_id == tx_id);
        // The view.
        ReceivedIntroduction { tx_id: tx_id.clone(), from_wallet: record.signer_address, commitment: record.commitment, depth: record.depth, accepted_as: accepted.map(|row| row.other_bank_id.clone()), reply_tx_id: accepted.and_then(|row| row.reply_tx_id.clone()) }
    }).collect();
    // The sent ones.
    let sent = rows.into_iter().filter(|row| row.direction == "SENT").collect();
    // Both lists.
    Json(Introductions { sent, received }).into_response()
}

// POST …/introductions/{tx_id}/accept: accept an introduction paid to this node's wallet, as the bank the operator has confirmed sent it.
pub async fn accept(State(state): State<BankNodeState>, Path((obp_host, bank_id, tx_id)): Path<(String, String, String)>, Json(request): Json<AcceptRequest>) -> Response {
    // This node's bank on the OBP host named in the URL.
    let host_state = match bank_on_host(&state, &obp_host, &bank_id) {
        // Found.
        Ok(host_state) => host_state,
        // Not this node's bank, or not an OBP host it is on.
        Err(response) => return response,
    };
    // The bank must be named.
    let accepted_as = request.bank_id.trim();
    // Without it there is nothing to accept the wallet as.
    if accepted_as.is_empty() {
        // Say so.
        return error(StatusCode::BAD_REQUEST, "OBP-BANK-NODE-INTRODUCTION-003", "bank_id is required: the bank you have confirmed sent this introduction");
    }
    // Chain ids compare in lower case.
    let tx_id = tx_id.to_lowercase();
    // Accepting again answers the same.
    match state.evidence.introduction(&tx_id).await {
        // Already accepted.
        Ok(Some(row)) if row.direction == "ACCEPTED" => return Json(Accepted { tx_id: row.tx_id, accepted_as: row.other_bank_id, wallet: row.other_wallet, reply: None }).into_response(),
        // This node's own introduction cannot be accepted by itself.
        Ok(Some(_)) => return error(StatusCode::BAD_REQUEST, "OBP-BANK-NODE-INTRODUCTION-005", "this is an introduction this node sent"),
        // Not seen before.
        Ok(None) => {}
        // A local problem.
        Err(e) => return platform("reading introductions failed", e),
    }
    // This node's wallet.
    let my_wallet = match own_wallet(&state) {
        // Known.
        Ok(wallet) => wallet,
        // None.
        Err(response) => return response,
    };
    // The introduction as the chain has it.
    let record = match state.chain.find_record(&tx_id).await {
        // On the chain.
        Ok(Some(record)) => record,
        // Not seen.
        Ok(None) => return error(StatusCode::NOT_FOUND, "OBP-BANK-NODE-INTRODUCTION-006", "no introduction with this transaction id has been seen on the chain"),
        // The chain cannot be read now.
        Err(e) => return error(StatusCode::BAD_GATEWAY, "OBP-BANK-NODE-INTRODUCTION-004", format!("the chain could not be read: {e}")),
    };
    // It must be an introduction paid to this node.
    if record.schema != IntroductionRecord::SCHEMA_V1 || record.paid_to != my_wallet {
        // Not one to accept.
        return error(StatusCode::BAD_REQUEST, "OBP-BANK-NODE-INTRODUCTION-007", "this transaction is not an introduction paid to this node's wallet");
    }
    // Deep enough to rely on.
    if record.depth < state.finality_depth {
        // Try again later.
        return error(StatusCode::CONFLICT, "OBP-BANK-NODE-INTRODUCTION-008", format!("the introduction is {} of {} blocks deep; accept it once it is deeper", record.depth, state.finality_depth));
    }
    // Whether it answers one of this node's introductions, so no reply is sent back.
    let mut is_reply = false;
    // Details and salt given: check them against the commitment.
    if let (Some(preimage), Some(salt)) = (request.preimage.as_deref(), request.salt.as_deref()) {
        // They must give the commitment on the chain.
        if !verify_commitment(preimage.as_bytes(), salt.as_bytes(), &record.commitment) {
            // They do not.
            return error(StatusCode::BAD_REQUEST, "OBP-BANK-NODE-INTRODUCTION-009", "the details and salt do not give the commitment on the chain");
        }
        // The details themselves.
        let details: IntroductionRecord = match serde_json::from_str(preimage) {
            // Read.
            Ok(details) => details,
            // Not an introduction's details.
            Err(e) => return error(StatusCode::BAD_REQUEST, "OBP-BANK-NODE-INTRODUCTION-009", format!("the details are not an introduction: {e}")),
        };
        // They must name the wallet that signed it, this node's wallet, and the bank being accepted.
        if details.from_wallet != record.signer_address || details.to_wallet != my_wallet || details.from_bank_id != accepted_as {
            // Say what disagrees.
            return error(StatusCode::BAD_REQUEST, "OBP-BANK-NODE-INTRODUCTION-009", format!("the details name bank {} with wallet {} introducing itself to {}, which is not this introduction accepted as {accepted_as}", details.from_bank_id, details.from_wallet, details.to_wallet));
        }
        // A reply says so in its details.
        is_reply = details.in_reply_to.is_some();
    }
    // Without details, it is a reply if this node already introduced itself to that wallet.
    if !is_reply {
        // This bank's introductions.
        match state.evidence.introductions(&host_state.host, &host_state.bank_id).await {
            // Any sent to the introducing wallet.
            Ok(rows) => is_reply = rows.iter().any(|row| row.direction == "SENT" && row.other_wallet == record.signer_address),
            // A local problem.
            Err(e) => return platform("reading introductions failed", e),
        }
    }
    // From now on, that bank's promises must be signed with this wallet.
    if let Err(e) = state.evidence.set_promise_signer(accepted_as, &record.signer_address).await {
        // Nothing accepted.
        return platform("remembering the accepted wallet failed", e);
    }
    // Worth a line.
    info!(tx_id = %tx_id, bank_id = accepted_as, wallet = %record.signer_address, "introduction accepted: this wallet now signs that bank's promises");
    // Send one back, unless this was the reply to ours.
    let reply = if is_reply {
        // Nothing to send.
        None
    } else {
        // The reply names the introduction it answers.
        match send_introduction(&state, host_state, accepted_as, &record.signer_address, Some(tx_id.clone())).await {
            // Sent.
            Ok(sent) => Some(sent),
            // The acceptance stands; the reply can be sent again with POST …/introductions.
            Err(response) => {
                // For the operator.
                warn!(tx_id = %tx_id, "the introduction was accepted, but the reply could not be written");
                // For the caller.
                return response;
            }
        }
    };
    // Keep the acceptance.
    let row = IntroductionRow { tx_id: tx_id.clone(), obp_host: host_state.host.clone(), bank_id: host_state.bank_id.clone(), direction: "ACCEPTED".into(), other_bank_id: accepted_as.to_string(), other_wallet: record.signer_address.clone(), commitment: record.commitment.clone(), salt: request.salt.clone(), preimage: request.preimage.clone(), in_reply_to: None, reply_tx_id: reply.as_ref().map(|sent| sent.tx_id.clone()), created_at: chrono::Utc::now().to_rfc3339() };
    // Store it.
    if let Err(e) = state.evidence.insert_introduction(&row).await {
        // The wallet is remembered already; only the record of accepting is missing.
        return platform("storing the acceptance failed", e);
    }
    // Done.
    Json(Accepted { tx_id, accepted_as: accepted_as.to_string(), wallet: record.signer_address, reply }).into_response()
}
