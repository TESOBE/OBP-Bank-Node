// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Whole-app tests: a promise made the way a Bank Node makes it is read, served and checked, and the payment it commits to never shows.

// Shared progress for the app.
use std::sync::{Arc, Mutex};

// Building requests.
use axum::body::Body;
// Request types.
use axum::http::{Request, StatusCode};
// Reading response bodies.
use http_body_util::BodyExt;
// JSON values.
use serde_json::{json, Value};
// Sending one request to the router.
use tower::ServiceExt;

// The nodes' own promise.
use obp_blockchain::PromiseRecord;

// The app's parts.
use crate::{follow, record, store, web};

// The payment details a node hashes into a promise; none may ever reach the pages.
const AMOUNT: &str = "1234.56";
// The originator's name.
const NAME: &str = "Alice Example";
// The beneficiary's account number.
const ACCOUNT: &str = "0123456789";
// The salt the node keeps off the chain.
const SALT: &str = "salt-kept-by-the-corridor-parties";

// The canonical instruction a node would hash.
fn preimage() -> String {
    // Field order does not matter here; only that the same text is hashed and revealed.
    json!({"amount": AMOUNT, "currency": "EUR", "originator_name": NAME, "beneficiary_account": ACCOUNT}).to_string()
}

// The app with one promise read from a block, made exactly as a node writes it.
async fn app_with_one_promise() -> (axum::Router, String) {
    // The promise, through the nodes' own code.
    let promise = PromiseRecord::commit_v1(preimage().as_bytes(), SALT.as_bytes(), chrono::Utc::now());
    // The metadata a node writes: schema, commitment and its timestamp (CardanoBackend::write_notary).
    let metadata = json!({"schema": promise.schema, "commitment": promise.commitment, "ts": "2026-12-04T10:00:00.123456789+00:00"});
    // A nextBlock answer with that transaction in it.
    let response = json!({"direction": "forward", "block": {"id": "block-1", "slot": 140_000_000u64, "height": 5_400_000u64, "transactions": [{
        "id": "aa11",
        "metadata": {"labels": {"5198160": {"json": metadata}}},
        "outputs": [{"address": "addr_test1bank", "value": {"ada": {"lovelace": 1_000_000u64}}}],
        "signatories": [{"key": "c24fef79dfd5e473953f342daa01cd747dfd28ced403e70d90e527d8574d39c2"}]
    }]}});
    // Read it as the reader does.
    let record::Step::Forward(block) = record::parse_step(&response, "preprod").unwrap() else { panic!("expected a forward step") };
    // A fresh store.
    let store = store::Store::open("sqlite::memory:").await.unwrap();
    // Keep the block.
    store.save_block(&block, &[store::Point { slot: block.slot, id: block.id.clone() }]).await.unwrap();
    // The app around it.
    let state = web::AppState { store, progress: Arc::new(Mutex::new(follow::Progress::default())), network: "preprod".into(), explorer_url: "https://preprod.cardanoscan.io".into(), slot_zero_unix: record::slot_zero_unix("preprod").unwrap() };
    // The router, and the commitment to check against.
    (web::router(state), promise.commitment)
}

// Send one request and return the status and body text.
async fn send(app: axum::Router, request: Request<Body>) -> (StatusCode, String) {
    // Through the router.
    let response = app.oneshot(request).await.unwrap();
    // The status.
    let status = response.status();
    // The whole body.
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    // As text.
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

// Whatever the pages can fetch about a promise, the amount, name, account and salt are not in it.
#[tokio::test]
async fn a_promise_never_shows_the_payment() {
    // The app.
    let (app, commitment) = app_with_one_promise().await;
    // Every JSON answer about the record.
    for uri in ["/api/records", "/api/records/aa11", "/api/wallets", "/api/flows", "/api/days/wallets?kind=promise", "/api/days/wallets?kind=ada_settlement", "/api/introductions", "/api/status"] {
        // Fetch it.
        let (status, body) = send(app.clone(), Request::get(uri).body(Body::empty()).unwrap()).await;
        // It answers.
        assert_eq!(status, StatusCode::OK, "{uri}");
        // None of the payment details, nor the salt.
        for secret in [AMOUNT, NAME, ACCOUNT, SALT] {
            // Not even in part.
            assert!(!body.contains(secret), "{uri} shows {secret}");
        }
    }
    // The record itself is there, with its commitment.
    let (_, body) = send(app, Request::get("/api/records/aa11").body(Body::empty()).unwrap()).await;
    // As JSON.
    let served: Value = serde_json::from_str(&body).unwrap();
    // With the commitment the node wrote.
    assert_eq!(served["commitment"], commitment);
}

// A party with the preimage and salt can show the promise matches; a wrong salt does not.
#[tokio::test]
async fn a_reveal_is_checked_against_the_record() {
    // The app.
    let (app, _) = app_with_one_promise().await;
    // The right reveal.
    let right = json!({"tx_id": "aa11", "preimage": preimage(), "salt": SALT});
    // Check it.
    let (status, body) = send(app.clone(), Request::post("/api/verify").header("content-type", "application/json").body(Body::from(right.to_string())).unwrap()).await;
    // It answers.
    assert_eq!(status, StatusCode::OK);
    // And matches.
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["matches"], true);
    // The same text with another salt.
    let wrong = json!({"tx_id": "aa11", "preimage": preimage(), "salt": "guess"});
    // Check it.
    let (_, body) = send(app.clone(), Request::post("/api/verify").header("content-type", "application/json").body(Body::from(wrong.to_string())).unwrap()).await;
    // It does not match.
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["matches"], false);
    // An unknown record.
    let unknown = json!({"tx_id": "bb22", "preimage": "x", "salt": "y"});
    // Is not found.
    let (status, _) = send(app, Request::post("/api/verify").header("content-type", "application/json").body(Body::from(unknown.to_string())).unwrap()).await;
    // 404.
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// Every page is served.
#[tokio::test]
async fn every_page_is_served() {
    // The app.
    let (app, _) = app_with_one_promise().await;
    // Each page and asset.
    for uri in ["/", "/promises", "/settlements", "/introductions", "/records", "/record", "/wallets", "/verify", "/help", "/app.js", "/style.css", "/alive", "/health"] {
        // Fetch it.
        let (status, _) = send(app.clone(), Request::get(uri).body(Body::empty()).unwrap()).await;
        // It answers.
        assert_eq!(status, StatusCode::OK, "{uri}");
    }
}
