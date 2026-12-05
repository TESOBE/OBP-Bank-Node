// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! The pages and the JSON they read. Every answer comes from the store, which holds only what is on the public chain; nothing here can reach a node, OBP-API or a key.

// Query strings, path parts, the shared state and JSON bodies.
use axum::extract::{Path, Query, State};
// Status codes and headers.
use axum::http::{header, StatusCode};
// Building responses.
use axum::response::{Html, IntoResponse, Response};
// GET and POST routes.
use axum::routing::{get, post};
// JSON in and out.
use axum::{Json, Router};
// Request bodies are read with serde.
use serde::{Deserialize, Serialize};
// JSON answers built by hand.
use serde_json::json;

// The nodes' own commitment scheme.
use obp_blockchain::compute_commitment;

// How far the reader has got.
use crate::follow::SharedProgress;
// The time of a slot.
use crate::record::slot_time;
// The records read so far.
use crate::store::{RecordFilter, Store};

// The pages, built into the binary.
const INDEX_HTML: &str = include_str!("static/index.html");
// Promises per day and wallet.
const PROMISES_HTML: &str = include_str!("static/promises.html");
// Introductions: which wallets set up a relationship, and whether it was answered.
const INTRODUCTIONS_HTML: &str = include_str!("static/introductions.html");
// Settlements: who paid whom, and per day.
const SETTLEMENTS_HTML: &str = include_str!("static/settlements.html");
// The list of records.
const RECORDS_HTML: &str = include_str!("static/records.html");
// One record.
const RECORD_HTML: &str = include_str!("static/record.html");
// The wallets.
const WALLETS_HTML: &str = include_str!("static/wallets.html");
// Checking a record's details.
const VERIFY_HTML: &str = include_str!("static/verify.html");
// Help.
const HELP_HTML: &str = include_str!("static/help.html");
// The shared script.
const APP_JS: &str = include_str!("static/app.js");
// The shared style.
const STYLE_CSS: &str = include_str!("static/style.css");

// What every handler can reach.
#[derive(Clone)]
pub struct AppState {
    // The records read so far.
    pub store: Store,
    // How far the reader has got.
    pub progress: SharedProgress,
    // mainnet, preprod or preview.
    pub network: String,
    // The block explorer the pages link transactions to.
    pub explorer_url: String,
    // The Unix time of slot 0 on this network, for grouping by day.
    pub slot_zero_unix: i64,
}

// Every route.
pub fn router(state: AppState) -> Router {
    // Pages, assets, then JSON.
    Router::new()
        // Public Information.
        .route("/", get(|| async { Html(INDEX_HTML) }))
        // Promises per day and wallet.
        .route("/promises", get(|| async { Html(PROMISES_HTML) }))
        // Settlements.
        .route("/settlements", get(|| async { Html(SETTLEMENTS_HTML) }))
        // Introductions.
        .route("/introductions", get(|| async { Html(INTRODUCTIONS_HTML) }))
        // The records.
        .route("/records", get(|| async { Html(RECORDS_HTML) }))
        // One record.
        .route("/record", get(|| async { Html(RECORD_HTML) }))
        // The wallets.
        .route("/wallets", get(|| async { Html(WALLETS_HTML) }))
        // Checking a record's details.
        .route("/verify", get(|| async { Html(VERIFY_HTML) }))
        // Help.
        .route("/help", get(|| async { Html(HELP_HTML) }))
        // The script.
        .route("/app.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], APP_JS) }))
        // The style.
        .route("/style.css", get(|| async { ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], STYLE_CSS) }))
        // For monitoring: the process answers.
        .route("/alive", get(|| async { "true" }))
        // For monitoring, in the same shape as the node's.
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        // How far the reader has got, and counts.
        .route("/api/status", get(status))
        // Records, newest first.
        .route("/api/records", get(records))
        // One record.
        .route("/api/records/:tx_id", get(record))
        // The wallets.
        .route("/api/wallets", get(wallets))
        // ADA settlements between wallets.
        .route("/api/flows", get(flows))
        // Every introduction, oldest first.
        .route("/api/introductions", get(introductions))
        // Records of one kind per day and wallet.
        .route("/api/days/wallets", get(days_by_wallet))
        // Check given details and salt against a record's commitment.
        .route("/api/verify", post(verify))
        // Every handler gets the state.
        .with_state(state)
}

// A store problem as a 500 answer.
fn failure(error: anyhow::Error) -> Response {
    // Plain JSON with the reason.
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": error.to_string()}))).into_response()
}

// How far the reader has got, the network, and how many records of each kind.
async fn status(State(state): State<AppState>) -> Response {
    // The counts.
    let counts = match state.store.counts().await { Ok(counts) => counts, Err(error) => return failure(error) };
    // A copy of the progress.
    let progress = state.progress.lock().expect("progress lock").clone();
    // The time of the last block read.
    let read_time = progress.read_slot.and_then(|slot| slot_time(slot, &state.network));
    // All together.
    Json(json!({"network": state.network, "explorer_url": state.explorer_url, "progress": progress, "read_time": read_time, "counts": counts})).into_response()
}

// Records, filtered and newest first.
async fn records(State(state): State<AppState>, Query(filter): Query<RecordFilter>) -> Response {
    // Ask the store.
    match state.store.records(&filter).await {
        // The list.
        Ok(records) => Json(json!({"records": records})).into_response(),
        // A store problem.
        Err(error) => failure(error),
    }
}

// One record.
async fn record(State(state): State<AppState>, Path(tx_id): Path<String>) -> Response {
    // Ask the store.
    match state.store.record(&tx_id).await {
        // Found.
        Ok(Some(record)) => Json(record).into_response(),
        // Not read (yet).
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"error": "This observer has not read an Open Corridor record with this transaction id. Check the id, or wait until the observer has caught up with the chain."}))).into_response(),
        // A store problem.
        Err(error) => failure(error),
    }
}

// Every wallet seen.
async fn wallets(State(state): State<AppState>) -> Response {
    // Ask the store.
    match state.store.wallets().await {
        // The list.
        Ok(wallets) => Json(json!({"wallets": wallets})).into_response(),
        // A store problem.
        Err(error) => failure(error),
    }
}

// ADA settlements between wallets.
async fn flows(State(state): State<AppState>) -> Response {
    // Ask the store.
    match state.store.flows().await {
        // The list.
        Ok(flows) => Json(json!({"flows": flows})).into_response(),
        // A store problem.
        Err(error) => failure(error),
    }
}

// Every introduction, oldest first, with its block time.
async fn introductions(State(state): State<AppState>) -> Response {
    // Ask the store.
    match state.store.introductions().await {
        // Each with its time.
        Ok(found) => Json(json!({"introductions": found.iter().map(|introduction| json!({"tx_id": introduction.tx_id, "from": introduction.from, "to": introduction.to, "slot": introduction.slot, "block_time": slot_time(introduction.slot, &state.network)})).collect::<Vec<_>>()})).into_response(),
        // A store problem.
        Err(error) => failure(error),
    }
}

// Which kind of record to count per wallet.
#[derive(Debug, Deserialize)]
pub struct KindQuery {
    // promise when left out.
    pub kind: Option<String>,
}

// Records of one kind per day and signing wallet.
async fn days_by_wallet(State(state): State<AppState>, Query(query): Query<KindQuery>) -> Response {
    // Promises unless another kind is asked for.
    let kind = query.kind.unwrap_or_else(|| "promise".into());
    // Ask the store.
    match state.store.days_by_wallet(&kind, state.slot_zero_unix).await {
        // The list.
        Ok(days) => Json(json!({"kind": kind, "days": days})).into_response(),
        // A store problem.
        Err(error) => failure(error),
    }
}

// A reveal to check: the record (by transaction id) or a commitment, and the preimage and salt a corridor party holds.
#[derive(Debug, Deserialize)]
pub struct VerifyRequest {
    // The record's transaction id, to take its commitment from.
    pub tx_id: Option<String>,
    // Or the commitment itself.
    pub commitment: Option<String>,
    // The exact text that was hashed.
    pub preimage: String,
    // The salt, as the nodes keep it.
    pub salt: String,
}

// The answer to a check.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct VerifyAnswer {
    // The commitment checked against.
    pub commitment: String,
    // SHA-256 of salt then preimage.
    pub computed: String,
    // Whether they are the same.
    pub matches: bool,
}

// Check a reveal, as the receiving bank's node does: SHA-256 over the salt then the preimage, compared with the commitment.
async fn verify(State(state): State<AppState>, Json(request): Json<VerifyRequest>) -> Response {
    // The commitment to compare with.
    let commitment = match (&request.tx_id, &request.commitment) {
        // From a record.
        (Some(tx_id), _) if !tx_id.trim().is_empty() => match state.store.record(tx_id.trim()).await {
            // A record with a commitment.
            Ok(Some(record)) if record.commitment.is_some() => record.commitment.unwrap_or_default(),
            // A record without one, such as an ADA settlement.
            Ok(Some(_)) => return (StatusCode::BAD_REQUEST, Json(json!({"error": "This record has no fingerprint to check. Only promises, settlement records and exceptions have one."}))).into_response(),
            // No such record.
            Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"error": "This observer has not read an Open Corridor record with this transaction id. Check the id, or wait until the observer has caught up with the chain."}))).into_response(),
            // A store problem.
            Err(error) => return failure(error),
        },
        // Given directly.
        (_, Some(commitment)) if !commitment.trim().is_empty() => commitment.trim().to_lowercase(),
        // Neither.
        _ => return (StatusCode::BAD_REQUEST, Json(json!({"error": "Fill in the record's transaction id, or its fingerprint."}))).into_response(),
    };
    // The nodes hash the salt's and the preimage's bytes as text.
    let computed = compute_commitment(request.preimage.as_bytes(), request.salt.as_bytes());
    // Compare.
    let matches = computed.eq_ignore_ascii_case(&commitment);
    // Answer.
    Json(VerifyAnswer { commitment, computed, matches }).into_response()
}
