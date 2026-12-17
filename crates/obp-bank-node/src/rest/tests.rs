// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Integration tests for the south-side REST router.
//!
//! Uses `tower::ServiceExt::oneshot` to call the router directly without
//! binding a TCP socket.

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use tower::ServiceExt;

use super::{build_router, BankNodeState, HostState};
use crate::evidence::{EvidenceStore, NewEvidence};
use crate::obp_client::{ObpAuth, ObpClient};
use crate::outbox::OutboxStore;
use crate::settlement_store::{NewClaim, SettlementStore};

/// Finality depth used across REST tests.
const TEST_FINALITY_DEPTH: u32 = 7;

/// The OBP host the test node is on.
const TEST_HOST: &str = "test-host-a:8080";

/// The URL prefix for the test node's bank on its OBP host: everything bank-scoped is under it.
const BANK: &str = "/obp-bank-node/v5.1.0/hosts/test-host-a:8080/banks/test.bank.id";

/// A router backed by fresh in-memory stores. Each call gets its own stores,
/// so tests are isolated; use [`router_with_state`] when a test needs the same
/// stores across requests.
async fn router() -> axum::Router {
    let (app, _state) = router_with_state().await;
    app
}

async fn router_with_state() -> (axum::Router, BankNodeState) {
    // Port 1 refuses connections — tests that don't exercise Interface B
    // never touch it, and tests that do use `router_with_obp` instead.
    router_with_obp("http://127.0.0.1:1").await
}

async fn router_with_obp(obp_base_url: &str) -> (axum::Router, BankNodeState) {
    // A fresh mock chain no test looks at.
    router_with_chain(obp_base_url, Arc::new(obp_blockchain::mock::MockBackend::new())).await
}

// A router on this mock chain, for tests that put records on it or read what was written.
async fn router_with_chain(obp_base_url: &str, chain: Arc<obp_blockchain::mock::MockBackend>) -> (axum::Router, BankNodeState) {
    let state = BankNodeState {
        // The test node's name.
        name: "test-node".into(),
        outbox: OutboxStore::connect_in_memory().await.unwrap(),
        settlements: SettlementStore::connect_in_memory().await.unwrap(),
        evidence: EvidenceStore::connect_in_memory().await.unwrap(),
        blockchain_label: "mock",
        // The test's mock chain.
        chain,
        // The one OBP host the test node is on.
        hosts: Arc::new(vec![HostState {
            // The OBP host.
            host: TEST_HOST.into(),
            // Its OBP-API.
            obp_api_url: obp_base_url.into(),
            // A client for it.
            obp: Arc::new(ObpClient::new(obp_base_url, ObpAuth::None).unwrap()),
            // Unloaded — routing validation is fail-open unless a test loads it.
            routing: crate::routing::RoutingRegistry::default(),
            // The node's bank there.
            bank_id: "test.bank.id".into(),
            // Its shorthand account.
            account_id: "test-account-id".into(),
            // No per-currency accounts unless a test sets them.
            corridor_accounts: Default::default(),
            // A consumer that never connects in tests.
            interface_c: crate::interface_c::consumer::ConsumerStatus::new(),
        }]),
        finality_depth: TEST_FINALITY_DEPTH,
        chain_health_url: None,
        instance_id: "test-instance".into(),
        started_at: std::time::Instant::now(),
        // No settlement rail in these tests, so capacity is unknown.
        capacity: Arc::new(crate::capacity::SettlementCapacity::new(
            // No rail.
            None,
            // An empty settlement store.
            SettlementStore::connect_in_memory().await.unwrap(),
            // An empty outbox.
            OutboxStore::connect_in_memory().await.unwrap(),
            // No buffer.
            0,
            // Any interval.
            std::time::Duration::from_secs(300),
        )),
    };
    (build_router(state.clone()), state)
}

async fn body_bytes(resp: axum::response::Response) -> Vec<u8> {
    to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap()
        .to_vec()
}

async fn get_with_accept(uri: &str, accept: Option<&str>) -> axum::response::Response {
    let mut req = Request::builder().method(Method::GET).uri(uri);
    if let Some(a) = accept {
        req = req.header("accept", a);
    }
    router().await.oneshot(req.body(Body::empty()).unwrap()).await.unwrap()
}

#[tokio::test]
async fn root_alive_and_health_are_minimal_like_obp_api() {
    let resp = get_with_accept("/alive", None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_bytes(resp).await, b"true");

    let resp = get_with_accept("/health", None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v, serde_json::json!({"status": "ok"}));
}

#[tokio::test]
async fn root_status_is_503_json_with_each_check_when_degraded() {
    // The test state's OBP-API (port 1) refuses connections and its Interface C
    // never connects, so the node is not ready.
    let resp = get_with_accept("/status", Some("application/json")).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["status"], "degraded");
    assert_eq!(v["service"], "OBP-Bank-Node");
    assert_eq!(v["instance_id"], "test-instance");
    assert_eq!(v["checks"]["database"]["status"], "ok");
    assert_eq!(v["checks"]["obp_api"]["status"], "fail");
    assert_eq!(v["checks"]["open_corridor"]["status"], "fail");
    assert_eq!(v["checks"]["blockchain"]["status"], "ok", "the mock has no chain to check");
    assert_eq!(v["checks"]["interface_c"]["status"], "fail");
    assert_eq!(v["outbox"]["detail"], "no transaction requests");
    assert!(v["git_commit"].is_string() && v["uptime_seconds"].is_u64());
}

#[tokio::test]
async fn ready_is_503_when_obp_api_is_unreachable() {
    let resp = get_with_accept("/ready", None).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["status"], "not_ready");
    assert_eq!(v["checks"]["database"]["status"], "ok");
    assert_eq!(v["checks"]["obp_api"]["status"], "fail");
    assert_eq!(v["checks"]["blockchain"]["status"], "ok");
    assert!(v["checks"].get("interface_c").is_none(), "readiness ignores Interface C");
}

#[tokio::test]
async fn ready_is_200_when_stores_obp_api_and_chain_answer() {
    let stub = axum::Router::new().route(
        "/obp/v6.0.0/root",
        axum::routing::get(|| async { axum::Json(serde_json::json!({"version": "v6.0.0"})) }),
    );
    let base = spawn_obp_stub(stub).await;
    let (app, _state) = router_with_obp(&base).await;
    let resp = app
        .oneshot(Request::builder().uri("/ready").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["status"], "ready");
    assert_eq!(v["checks"]["obp_api"]["status"], "ok");
}

async fn status_json_of(app: axum::Router) -> serde_json::Value {
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/status")
                .header("accept", "application/json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    serde_json::from_slice(&body_bytes(resp).await).unwrap()
}

#[tokio::test]
async fn root_status_incoming_check_is_ok_when_nothing_open() {
    let (app, _state) = router_with_state().await;
    let v = status_json_of(app).await;
    assert_eq!(v["incoming_settlements"]["status"], "ok");
    assert_eq!(v["incoming_settlements"]["detail"], "none need attention");
}

#[tokio::test]
async fn root_status_warns_on_mismatched_incoming_settlement() {
    use crate::settlement_store::{incoming_status, IncomingUpdate};
    let (app, state) = router_with_state().await;
    state
        .settlements
        .record_incoming(TEST_HOST, "test.bank.id", "set-bad", Some("rt.bank.a"), Some("KES"), Some("50.00"), &["tr-1".into()])
        .await
        .unwrap();
    state
        .settlements
        .update_incoming("set-bad", IncomingUpdate {
            status: incoming_status::MISMATCH,
            tx_id: Some("tx-9"),
            asset: None,
            asset_amount: None,
            received_amount: None,
            depth: 0,
            detail: "nothing arrived",
        })
        .await
        .unwrap();
    let v = status_json_of(app).await;
    assert_eq!(v["incoming_settlements"]["status"], "warn");
    let detail = v["incoming_settlements"]["detail"].as_str().unwrap();
    assert!(detail.contains("MISMATCH 1") && detail.contains("set-bad"), "{detail}");
    assert_eq!(v["status"], "degraded", "soft: the overall verdict is the hard checks' alone");
}

#[tokio::test]
async fn root_status_is_html_by_default() {
    let resp = get_with_accept("/status", None).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(resp.headers()["content-type"].to_str().unwrap().starts_with("text/html"));
    let html = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(html.contains("OBP Bank Node Status:"));
    assert!(html.contains("<th>interface_c</th>"));
}

#[tokio::test]
async fn versioned_health_returns_200_with_blockchain_label() {
    let resp = router()
        .await
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/obp-bank-node/v5.1.0/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_bytes(resp).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["status"], "healthy");
    assert_eq!(v["service"], "OBP-Bank-Node");
    assert_eq!(v["blockchain"], "mock");
    // A node that cannot receive AMQP must be visible: the consumer state is
    // part of health (this test state never connects, so "connecting").
    assert_eq!(v["interface_c"], "connecting");
}

#[tokio::test]
async fn initiate_payment_returns_202_with_uuid_and_state_identity() {
    let payload = serde_json::json!({
        "value": { "currency": "KES", "amount": "50000.00" },
        "description": "Invoice payment INV-2026-0042",
        "to": {
            "other_bank_routing_scheme": "OBP",
            "other_bank_routing_address": "ke.01.kcs",
            "other_account_routing_scheme": "OBP",
            "other_account_routing_address": "7bc9a8e4-5d02-40e3-b129-1c3bf89de9f1"
        },
        "originator": {
            "name": "Acme Coffee Ltd",
            "address": "12 Market Street, Nairobi, Kenya",
            "account_routing": { "scheme": "IBAN", "address": "KE12KCBL0000009876543210" }
        }
    });
    let resp = router()
        .await
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{BANK}/transaction-requests"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["status"], "INITIATED");
    assert_eq!(v["type"], "OPEN_CORRIDOR_PROMISE");
    // `from` comes from state (bank identity), not from the URL.
    assert_eq!(v["from"]["bank_id"], "test.bank.id");
    assert_eq!(v["from"]["account_id"], "test-account-id");
    // Inline routing and originator are echoed back (snake_case, OPEN_CORRIDOR_PROMISE).
    assert_eq!(v["to"]["other_bank_routing_scheme"], "OBP");
    assert_eq!(v["originator"]["name"], "Acme Coffee Ltd");
    assert_eq!(v["originator"]["source"], "explicit");
    assert_eq!(v["value"]["currency"], "KES");
    assert_eq!(v["value"]["amount"], "50000.00");
    assert!(!v["transaction_request_id"].as_str().unwrap().is_empty());
    assert!(v["challenge"].is_null());
    assert!(v["promise_id"].is_null());
}

/// A well-formed OPEN_CORRIDOR_PROMISE body, as a starting point for the negative tests.
fn valid_payload() -> serde_json::Value {
    serde_json::json!({
        "value": { "currency": "KES", "amount": "1500.00" },
        "description": "Invoice 4471",
        "to": {
            "other_bank_routing_scheme": "BIC",
            "other_bank_routing_address": "NWBKGB2LXXX",
            "other_account_routing_scheme": "IBAN",
            "other_account_routing_address": "GB29NWBK60161331926819"
        },
        "originator": {
            "name": "Acme Coffee Ltd",
            "address": "12 Market Street, Nairobi, Kenya",
            "account_routing": { "scheme": "IBAN", "address": "KE12KCBL0000009876543210" }
        }
    })
}

async fn post_initiate(payload: serde_json::Value) -> axum::response::Response {
    router()
        .await
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{BANK}/transaction-requests"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// A router whose routing registry is loaded with the demo schemes — routing
/// validation is live (unlike the default fail-open unloaded registry).
async fn router_with_routing() -> axum::Router {
    let (app, state) = router_with_state().await;
    // The test OBP host's registry.
    state.hosts[0].routing.load(vec![
        crate::obp_client::ObpRoutingScheme {
            scheme: "OBP".into(),
            status: "ACTIVE".into(),
            address_pattern: "^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$".into(),
            example_address: "rt.bank.b".into(),
        },
        crate::obp_client::ObpRoutingScheme {
            scheme: "BIC".into(),
            status: "ACTIVE".into(),
            address_pattern: "^[A-Z]{6}[A-Z0-9]{2}([A-Z0-9]{3})?$".into(),
            example_address: "NWBKGB2LXXX".into(),
        },
        crate::obp_client::ObpRoutingScheme {
            scheme: "IBAN".into(),
            status: "ACTIVE".into(),
            address_pattern: "^[A-Z]{2}[0-9]{2}[A-Z0-9]{1,30}$".into(),
            example_address: "GB29NWBK60161331926819".into(),
        },
    ]);
    app
}

async fn post_initiate_to(
    app: axum::Router,
    payload: serde_json::Value,
) -> axum::response::Response {
    app.oneshot(
        Request::builder()
            .method(Method::POST)
            .uri(format!("{BANK}/transaction-requests"))
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&payload).unwrap()))
            .unwrap(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn initiate_payment_accepts_valid_routing_when_registry_loaded() {
    // valid_payload uses BIC + IBAN — both registered with matching addresses.
    let resp = post_initiate_to(router_with_routing().await, valid_payload()).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn initiate_payment_rejects_unknown_routing_scheme() {
    let mut payload = valid_payload();
    payload["to"]["other_account_routing_scheme"] = serde_json::json!("SORT_CODE");
    let resp = post_initiate_to(router_with_routing().await, payload).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-BANK-NODE-ROUTING-002");
    assert!(v["message"].as_str().unwrap().contains("SORT_CODE"));
}

#[tokio::test]
async fn initiate_payment_rejects_address_not_matching_scheme_pattern() {
    let mut payload = valid_payload();
    // A BIC must be 8 or 11 chars — this one is malformed.
    payload["to"]["other_bank_routing_address"] = serde_json::json!("not-a-bic");
    let resp = post_initiate_to(router_with_routing().await, payload).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-BANK-NODE-ROUTING-003");
    // The message carries the scheme's example address so callers can self-correct.
    assert!(v["message"].as_str().unwrap().contains("NWBKGB2LXXX"));
}

#[tokio::test]
async fn initiate_payment_skips_routing_validation_while_registry_unloaded() {
    // Default router: registry never loaded — fail-open, unknown scheme passes.
    let mut payload = valid_payload();
    payload["to"]["other_bank_routing_scheme"] = serde_json::json!("TOTALLY_UNKNOWN");
    let resp = post_initiate(payload).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn versioned_status_reports_identity_and_corridor_accounts() {
    let resp = router_with_corridor_accounts()
        .await
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/obp-bank-node/v5.1.0/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["service"], "OBP-Bank-Node");
    // The bank's identity is per OBP host now.
    assert_eq!(v["hosts"][0]["account_id"], "test-account-id");
    // Both per-currency accounts.
    assert_eq!(v["hosts"][0]["corridor_accounts"]["NGN"], "settlement-ngn");
    assert_eq!(v["finality_depth"], TEST_FINALITY_DEPTH);
    // The node lists the one OBP host it is on.
    assert_eq!(v["hosts"].as_array().unwrap().len(), 1);
    // Named by its host and port.
    assert_eq!(v["hosts"][0]["host"], "test-host-a:8080");
    // And this bank's identity and corridor accounts there.
    assert_eq!(v["hosts"][0]["bank_id"], "test.bank.id");
    // The per-currency accounts are repeated on the OBP host.
    assert_eq!(v["hosts"][0]["corridor_accounts"]["KES"], "settlement-kes");
}

/// A router whose bank sends per-currency: KES and NGN map to their corridor
/// accounts; any other currency must be refused with ROUTING-001.
async fn router_with_corridor_accounts() -> axum::Router {
    let (_, mut state) = router_with_state().await;
    // The test OBP host's accounts.
    std::sync::Arc::make_mut(&mut state.hosts)[0].corridor_accounts = [
        ("KES".to_string(), "settlement-kes".to_string()),
        ("NGN".to_string(), "settlement-ngn".to_string()),
    ]
    .into();
    build_router(state)
}

#[tokio::test]
async fn initiate_payment_books_on_the_currency_corridor_account() {
    let mut payload = valid_payload();
    payload["value"]["currency"] = serde_json::json!("NGN");
    let resp = post_initiate_to(router_with_corridor_accounts().await, payload).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["from"]["account_id"], "settlement-ngn");
}

#[tokio::test]
async fn initiate_payment_resolves_currency_case_insensitively() {
    let mut payload = valid_payload();
    payload["value"]["currency"] = serde_json::json!("kes");
    let resp = post_initiate_to(router_with_corridor_accounts().await, payload).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["from"]["account_id"], "settlement-kes");
}

#[tokio::test]
async fn initiate_payment_rejects_currency_without_corridor_account() {
    let mut payload = valid_payload();
    payload["value"]["currency"] = serde_json::json!("USD");
    let resp = post_initiate_to(router_with_corridor_accounts().await, payload).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-BANK-NODE-ROUTING-001");
    assert!(v["message"].as_str().unwrap().contains("USD"));
}

#[tokio::test]
async fn initiate_payment_rejects_zero_amount() {
    let mut payload = valid_payload();
    payload["value"]["amount"] = serde_json::json!("0.00");
    let resp = post_initiate(payload).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-40008");
}

#[tokio::test]
async fn initiate_payment_rejects_negative_amount() {
    let mut payload = valid_payload();
    payload["value"]["amount"] = serde_json::json!("-5.00");
    let resp = post_initiate(payload).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-40008");
}

#[tokio::test]
async fn initiate_payment_rejects_non_numeric_amount() {
    let mut payload = valid_payload();
    payload["value"]["amount"] = serde_json::json!("lots");
    let resp = post_initiate(payload).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-10001");
}

#[tokio::test]
async fn initiate_payment_rejects_empty_routing_field() {
    let mut payload = valid_payload();
    payload["to"]["other_account_routing_address"] = serde_json::json!("");
    let resp = post_initiate(payload).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-10001");
}

#[tokio::test]
async fn initiate_payment_rejects_empty_originator_name() {
    let mut payload = valid_payload();
    payload["originator"]["name"] = serde_json::json!("  ");
    let resp = post_initiate(payload).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-BANK-NODE-ORIGINATOR-001");
}

#[tokio::test]
async fn initiate_payment_rejects_missing_originator_block() {
    let mut payload = valid_payload();
    payload.as_object_mut().unwrap().remove("originator");
    let resp = post_initiate(payload).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-10001");
}

#[tokio::test]
async fn initiate_payment_rejects_malformed_json() {
    let resp = router()
        .await
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{BANK}/transaction-requests"))
                .header("content-type", "application/json")
                .body(Body::from("{not json"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-10001");
}

#[tokio::test]
async fn get_unknown_transaction_request_returns_404() {
    let resp = router()
        .await
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{BANK}/transaction-requests/does-not-exist"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-BANK-NODE-NOT-FOUND-001");
}

#[tokio::test]
async fn initiate_then_get_returns_persisted_initiated_row() {
    // Same router/state across both requests so the GET sees the POST's row.
    let (app, _state) = router_with_state().await;

    let post = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{BANK}/transaction-requests"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&valid_payload()).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post.status(), StatusCode::ACCEPTED);
    let posted: serde_json::Value = serde_json::from_slice(&body_bytes(post).await).unwrap();
    let id = posted["transaction_request_id"].as_str().unwrap();

    let get = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{BANK}/transaction-requests/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(get).await).unwrap();
    assert_eq!(v["transaction_request_id"], id);
    // No dispatcher runs in this test, so the row is still at INITIATED.
    assert_eq!(v["status"], "INITIATED");
    assert!(v["promise_id"].is_null());
    // The stored payload is projected back onto the status view (the /app
    // position view nets these fields without consulting OBP-API).
    assert_eq!(v["value"]["currency"], "KES");
    assert_eq!(v["value"]["amount"], "1500.00");
    assert_eq!(v["other_bank_id"], "NWBKGB2LXXX");
    assert_eq!(v["description"], "Invoice 4471");
}

#[tokio::test]
async fn list_transaction_requests_returns_empty_array() {
    let resp = router()
        .await
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{BANK}/transaction-requests"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert!(v.is_array());
    assert_eq!(v.as_array().unwrap().len(), 0);
}

// ---------- settlement store read endpoints ----------

async fn get_json(app: axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    (status, v)
}

#[tokio::test]
async fn settlements_list_empty_and_unknown_key_404() {
    let (app, _state) = router_with_state().await;
    let (status, v) = get_json(app.clone(), &format!("{BANK}/settlements")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v.as_array().unwrap().len(), 0);

    let (status, v) = get_json(app, &format!("{BANK}/settlements/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(v["error_code"], "OBP-BANK-NODE-NOT-FOUND-001");
}

#[tokio::test]
async fn settlement_row_is_readable_by_key_or_settlement_id() {
    let (app, state) = router_with_state().await;
    state
        .settlements
        .claim(NewClaim {
            idempotency_key: "idem-9",
            // The test OBP host.
            obp_host: TEST_HOST,
            // The test node's bank there.
            bank_id: "test.bank.id",
            settlement_id: Some("settle-9"),
            snapshot_id: None,
            currency: "KES",
            net_amount_minor: 100_000,
            creditor_address: "addr_test1creditor",
            purpose: Some("PLATFORM_FEE"),
        })
        .await
        .unwrap();
    state
        .settlements
        .mark_submitted(
            "idem-9",
            "tx-9",
            "cardano",
            "ADA",
            "47125000",
            Some(&obp_blockchain::settlement::FxQuote {
                asset: "ADA".into(),
                currency: "KES".into(),
                minor_per_whole_asset: 2122,
                as_of: chrono::Utc::now(),
                source: "stub".into(),
            }),
        )
        .await
        .unwrap();
    state.settlements.record_depth("idem-9", 2).await.unwrap();

    let (status, v) = get_json(app.clone(), &format!("{BANK}/settlements/idem-9")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["status"], "SUBMITTED");
    assert_eq!(v["tx_id"], "tx-9");
    assert_eq!(v["depth"], 2);
    assert_eq!(v["finality_depth"], TEST_FINALITY_DEPTH);
    assert_eq!(v["net_amount_minor"], "100000");
    // The settle-time rate is surfaced for the UI's rate column.
    assert_eq!(v["fx_minor_per_whole_asset"], "2122");
    assert_eq!(v["fx_source"], "stub");
    assert!(v["fx_as_of"].as_str().is_some());
    // Fee-sweep settlements are labeled for the UI.
    assert_eq!(v["purpose"], "PLATFORM_FEE");

    // Same row via settlement_id, and present in the list.
    let (status, by_sid) =
        get_json(app.clone(), &format!("{BANK}/settlements/settle-9")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_sid["idempotency_key"], "idem-9");
    let (_, list) = get_json(app, &format!("{BANK}/settlements")).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
}

// ---------- evidence store read endpoints ----------

#[tokio::test]
async fn evidence_endpoints_serve_triplet_and_cbs_result() {
    let (app, state) = router_with_state().await;
    state
        .evidence
        .upsert(NewEvidence {
            transaction_request_id: "obp-tr-1",
            // The test OBP host.
            obp_host: TEST_HOST,
            // The test node's bank there.
            bank_id: "test.bank.id",
            promise_commitment: "c0ffee",
            promise_salt: "5a17",
            promise_preimage: r#"{"amount":"500.00"}"#,
            promise_id: Some("cardano-tx-1"),
            promise_blockchain: Some("cardano"),
            verified: true,
            currency: Some("KES"),
            amount: Some("500.00"),
            originator_name: Some("Acme Coffee Ltd"),
            beneficiary_name: Some("Bea Beneficiary"),
            beneficiary_account_routing_scheme: Some("OBP"),
            beneficiary_account_routing_address: Some("acct-77"),
            return_of_transaction_request_id: None,
            raw_message: "{}",
        })
        .await
        .unwrap();
    state
        .evidence
        .record_cbs_result("obp-tr-1", "DELIVERED", Some("CBS-77"))
        .await
        .unwrap();

    let (status, v) = get_json(app.clone(), &format!("{BANK}/evidence/obp-tr-1")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["promise_commitment"], "c0ffee");
    assert_eq!(v["promise_salt"], "5a17");
    assert_eq!(v["verified"], true);
    assert_eq!(v["cbs_status"], "DELIVERED");
    assert_eq!(v["cbs_reference"], "CBS-77");
    assert_eq!(v["beneficiary_name"], "Bea Beneficiary");
    assert_eq!(v["beneficiary_account_routing_scheme"], "OBP");
    assert_eq!(v["beneficiary_account_routing_address"], "acct-77");

    let (_, list) = get_json(app.clone(), &format!("{BANK}/evidence")).await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    let (status, v) = get_json(app, &format!("{BANK}/evidence/unknown")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(v["error_code"], "OBP-BANK-NODE-NOT-FOUND-001");
}

// ---------- settle trigger + corridor proxy ----------

/// Spin up an OBP-API stand-in and return its base URL.
async fn spawn_obp_stub(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

fn obp_settle_result() -> serde_json::Value {
    serde_json::json!({
        "settlement_id": "settle-42",
        "settlement_transaction_request_id": "obp-tr-settle",
        "transaction_id": "txn-1",
        "debtor_bank_id": "test.bank.id",
        "creditor_bank_id": "other.bank",
        "currency": "KES",
        "net_amount": "1000.00",
        "covered_transaction_request_ids": ["obp-tr-a", "obp-tr-theirs"],
        "credit_notifications_enqueued": 2,
        "settlement_instructions_enqueued": 1
    })
}

async fn post_settle(
    app: axum::Router,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{BANK}/settlements"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    (status, v)
}

#[tokio::test]
async fn request_settlement_calls_obp_and_stamps_covered_outbox_rows() {
    use axum::routing::post as axum_post;
    let stub = axum::Router::new().route(
        "/obp/v7.0.0/banks/test.bank.id/open-corridor/settlements",
        axum_post(
            |axum::Json(body): axum::Json<serde_json::Value>| async move {
                assert_eq!(body["other_bank_id"], "other.bank");
                assert_eq!(body["currency"], "KES");
                (StatusCode::CREATED, axum::Json(obp_settle_result()))
            },
        ),
    );
    let base = spawn_obp_stub(stub).await;
    let (app, state) = router_with_obp(&base).await;

    // A local outbound row whose OBP TR id is in the covered list, and one
    // that is not.
    for (id, obp_id) in [("tr-a", "obp-tr-a"), ("tr-b", "obp-tr-b")] {
        state
            .outbox
            .insert(crate::outbox::NewEntry {
                transaction_request_id: id,
                // The test OBP host.
                obp_host: TEST_HOST,
                bank_id: "test.bank.id",
                account_id: "test-account-id",
                request_payload: "{}",
                commitment_salt: "aa",
            })
            .await
            .unwrap();
        state.outbox.mark_submitted(id, Some(obp_id)).await.unwrap();
    }

    let (status, v) = post_settle(
        app,
        serde_json::json!({ "other_bank_id": "other.bank", "currency": "KES" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    // OBP's result is passed through, plus the local stamping count.
    assert_eq!(v["settlement_id"], "settle-42");
    assert_eq!(v["net_amount"], "1000.00");
    assert_eq!(v["covered_outbox_rows_stamped"], 1);

    // The covered row carries the linkage; the uncovered one does not.
    let a = state.outbox.get("tr-a").await.unwrap().unwrap();
    assert_eq!(a.settlement_id.as_deref(), Some("settle-42"));
    assert!(a.settled_at.is_some());
    assert!(state
        .outbox
        .get("tr-b")
        .await
        .unwrap()
        .unwrap()
        .settlement_id
        .is_none());
}

#[tokio::test]
async fn request_settlement_validates_body_locally() {
    let (app, _state) = router_with_state().await;
    let (status, v) = post_settle(
        app.clone(),
        serde_json::json!({ "other_bank_id": "", "currency": "KES" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(v["error_code"], "OBP-10001");

    // Settling against yourself is refused before any OBP call.
    let (status, v) = post_settle(
        app,
        serde_json::json!({ "other_bank_id": "test.bank.id", "currency": "KES" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(v["error_code"], "OBP-10001");
}

#[tokio::test]
async fn request_settlement_passes_obp_rejection_through() {
    use axum::routing::post as axum_post;
    let stub = axum::Router::new().route(
        "/obp/v7.0.0/banks/:bank/open-corridor/settlements",
        axum_post(|| async {
            (
                StatusCode::FORBIDDEN,
                axum::Json(serde_json::json!({
                    "code": 403,
                    "message": "OBP-20006: User is missing one or more roles: CanSettleOpenCorridor"
                })),
            )
        }),
    );
    let base = spawn_obp_stub(stub).await;
    let (app, _state) = router_with_obp(&base).await;

    let (status, v) = post_settle(
        app,
        serde_json::json!({ "other_bank_id": "other.bank", "currency": "KES" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(v["error_code"], "OBP-20006");
}

#[tokio::test]
async fn request_settlement_upstream_down_is_502() {
    let (app, _state) = router_with_state().await; // OBP base points at a refused port
    let (status, v) = post_settle(
        app,
        serde_json::json!({ "other_bank_id": "other.bank", "currency": "KES" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(v["error_code"], "OBP-BANK-NODE-INTERFACE-B-001");
}

#[tokio::test]
async fn corridor_settlement_proxies_obp_and_stamps_linkage() {
    use axum::routing::get as axum_get;
    let stub = axum::Router::new().route(
        "/obp/v7.0.0/banks/test.bank.id/open-corridor/settlements/settle-42",
        axum_get(|| async {
            axum::Json(serde_json::json!({
                "settlement_id": "settle-42",
                "ledger_status": "COMPLETED",
                "settlement_status": "FINAL",
                "settlement_depth": 15,
                "covered_transaction_request_ids": ["obp-tr-a"],
                "messages": []
            }))
        }),
    );
    let base = spawn_obp_stub(stub).await;
    let (app, state) = router_with_obp(&base).await;

    // This node did NOT trigger the settlement — its row gets stamped by the
    // corridor status read instead.
    state
        .outbox
        .insert(crate::outbox::NewEntry {
            transaction_request_id: "tr-a",
            // The test OBP host.
            obp_host: TEST_HOST,
            bank_id: "test.bank.id",
            account_id: "test-account-id",
            request_payload: "{}",
            commitment_salt: "aa",
        })
        .await
        .unwrap();
    state
        .outbox
        .mark_submitted("tr-a", Some("obp-tr-a"))
        .await
        .unwrap();

    let (status, v) = get_json(app, &format!("{BANK}/settlements/settle-42/corridor")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["settlement_status"], "FINAL");

    let rec = state.outbox.get("tr-a").await.unwrap().unwrap();
    assert_eq!(rec.settlement_id.as_deref(), Some("settle-42"));
    // The status endpoint now surfaces the linkage.
}

#[tokio::test]
async fn corridor_settlement_passes_404_through() {
    use axum::routing::get as axum_get;
    let stub = axum::Router::new().route(
        "/obp/v7.0.0/banks/:bank/open-corridor/settlements/:id",
        axum_get(|| async {
            (
                StatusCode::NOT_FOUND,
                axum::Json(serde_json::json!({
                    "code": 404,
                    "message": "OBP-40058: No Open Corridor settlement with this SETTLEMENT_ID exists for this bank."
                })),
            )
        }),
    );
    let base = spawn_obp_stub(stub).await;
    let (app, _state) = router_with_obp(&base).await;

    let (status, v) = get_json(app, &format!("{BANK}/settlements/nope/corridor")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(v["error_code"], "OBP-40058");
}

#[tokio::test]
async fn transaction_request_status_surfaces_settlement_linkage() {
    let (app, state) = router_with_state().await;
    state
        .outbox
        .insert(crate::outbox::NewEntry {
            transaction_request_id: "tr-linked",
            // The test OBP host.
            obp_host: TEST_HOST,
            bank_id: "test.bank.id",
            account_id: "test-account-id",
            request_payload: "{}",
            commitment_salt: "aa",
        })
        .await
        .unwrap();
    state
        .outbox
        .mark_submitted("tr-linked", Some("obp-tr-x"))
        .await
        .unwrap();
    state
        .outbox
        .mark_settled(TEST_HOST, &["obp-tr-x".into()], "settle-7")
        .await
        .unwrap();

    let (status, v) = get_json(app, &format!("{BANK}/transaction-requests/tr-linked")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["settlement_id"], "settle-7");
    assert!(!v["settled_at"].is_null());
}

fn idempotent_payment_body(amount: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "value": { "currency": "KES", "amount": amount },
        "description": "Invoice INV-7",
        "to": {
            "other_bank_routing_scheme": "OBP",
            "other_bank_routing_address": "ke.01.kcs",
            "other_account_routing_scheme": "OBP",
            "other_account_routing_address": "acct-7"
        },
        "originator": {
            "name": "Acme Coffee Ltd",
            "address": "12 Market Street, Nairobi, Kenya",
            "account_routing": { "scheme": "IBAN", "address": "KE12KCBL0000009876543210" }
        }
    }))
    .unwrap()
}

async fn post_payment(app: axum::Router, key: Option<&str>, body: Vec<u8>) -> axum::response::Response {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(format!("{BANK}/transaction-requests"))
        .header("content-type", "application/json");
    if let Some(k) = key {
        req = req.header("idempotency-key", k);
    }
    app.oneshot(req.body(Body::from(body)).unwrap()).await.unwrap()
}

#[tokio::test]
async fn initiate_payment_replays_same_idempotency_key_with_same_id() {
    let (app, _state) = router_with_state().await;
    let first = post_payment(app.clone(), Some("inv-7"), idempotent_payment_body("100.00")).await;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    assert!(first.headers().get("idempotency-replayed").is_none());
    let first: serde_json::Value = serde_json::from_slice(&body_bytes(first).await).unwrap();

    let again = post_payment(app, Some("inv-7"), idempotent_payment_body("100.00")).await;
    assert_eq!(again.status(), StatusCode::ACCEPTED);
    assert_eq!(again.headers().get("idempotency-replayed").unwrap(), "true");
    let again: serde_json::Value = serde_json::from_slice(&body_bytes(again).await).unwrap();
    assert_eq!(again["transaction_request_id"], first["transaction_request_id"], "no second payment");
    assert_eq!(again["status"], "INITIATED");
}

#[tokio::test]
async fn initiate_payment_rejects_same_key_with_different_body_422() {
    let (app, _state) = router_with_state().await;
    assert_eq!(post_payment(app.clone(), Some("inv-8"), idempotent_payment_body("100.00")).await.status(), StatusCode::ACCEPTED);
    let resp = post_payment(app, Some("inv-8"), idempotent_payment_body("999.00")).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(resp).await).unwrap();
    assert_eq!(v["error_code"], "OBP-BANK-NODE-IDEMPOTENCY-001");
}

#[tokio::test]
async fn initiate_payment_without_key_creates_distinct_rows() {
    let (app, state) = router_with_state().await;
    for _ in 0..2 {
        assert_eq!(post_payment(app.clone(), None, idempotent_payment_body("100.00")).await.status(), StatusCode::ACCEPTED);
    }
    assert_eq!(state.outbox.count_by_status().await.unwrap().iter().map(|(_, n)| n).sum::<i64>(), 2);
}

#[tokio::test]
async fn initiate_payment_rejects_an_overlong_idempotency_key() {
    let (app, _state) = router_with_state().await;
    let key = "k".repeat(256);
    let resp = post_payment(app, Some(&key), idempotent_payment_body("100.00")).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

// ---------- banks (getBanks relay) ----------

#[tokio::test]
async fn banks_relays_obp_get_banks_unchanged() {
    // Bring in axum's GET routing for the OBP-API stand-in.
    use axum::routing::get as axum_get;
    // OBP-API stand-in answering getBanks with two banks and their routings.
    let stub = axum::Router::new().route(
        // getBanks is called at v6.0.0, where each bank carries its attributes.
        "/obp/v6.0.0/banks",
        // Answer with a fixed body, shaped like OBP-API's.
        axum_get(|| async {
            // The two banks the node should relay.
            axum::Json(serde_json::json!({
                "banks": [
                    { "bank_id": "test.bank.id", "full_name": "Test Bank",
                      "bank_routings": [{ "scheme": "OBP", "address": "test.bank.id" }] },
                    { "bank_id": "other.bank", "full_name": "Other Bank",
                      "bank_routings": [{ "scheme": "BIC", "address": "OTHRKENX" }] }
                ]
            }))
        }),
    );
    // Start the stand-in and get its base URL.
    let base = spawn_obp_stub(stub).await;
    // A node pointed at the stand-in.
    let (app, _state) = router_with_obp(&base).await;

    // Call the node's south-side banks endpoint.
    let (status, v) = get_json(app, "/obp-bank-node/v5.1.0/hosts/test-host-a:8080/banks").await;
    // The call succeeds.
    assert_eq!(status, StatusCode::OK);
    // Both banks come back, in OBP-API's order.
    assert_eq!(v["banks"].as_array().unwrap().len(), 2);
    // The other bank's routing pair is relayed unchanged.
    assert_eq!(v["banks"][1]["bank_routings"][0]["address"], "OTHRKENX");
}

#[tokio::test]
async fn banks_upstream_down_is_502() {
    // A node whose OBP-API base points at a refused port.
    let (app, _state) = router_with_state().await;
    // Call the node's south-side banks endpoint.
    let (status, v) = get_json(app, "/obp-bank-node/v5.1.0/hosts/test-host-a:8080/banks").await;
    // No answer from OBP-API is the node's 502.
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    // With the usual Interface B error code.
    assert_eq!(v["error_code"], "OBP-BANK-NODE-INTERFACE-B-001");
}

// An OBP host the node is not on is a 404 that says so.
#[tokio::test]
async fn an_unknown_obp_host_is_not_found() {
    // The test node, on test-host-a:8080 only.
    let (app, _state) = router_with_state().await;
    // Ask for payments on another OBP host.
    let (status, v) = get_json(app, "/obp-bank-node/v5.1.0/hosts/elsewhere.example/banks/test.bank.id/transaction-requests").await;
    // Not found.
    assert_eq!(status, StatusCode::NOT_FOUND);
    // With the usual code.
    assert_eq!(v["error_code"], "OBP-BANK-NODE-NOT-FOUND-001");
    // Naming the OBP host.
    assert!(v["message"].as_str().unwrap().contains("elsewhere.example"), "{v}");
}

// A BANK_ID that is not the node's bank on that OBP host is a 404 that names the right one.
#[tokio::test]
async fn another_bank_on_a_known_obp_host_is_not_found() {
    // The test node, whose bank on test-host-a:8080 is test.bank.id.
    let (app, _state) = router_with_state().await;
    // Ask for another bank's payments there.
    let (status, v) = get_json(app, "/obp-bank-node/v5.1.0/hosts/test-host-a:8080/banks/other.bank/transaction-requests").await;
    // Not found.
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The message names the bank the node does serve there.
    assert!(v["message"].as_str().unwrap().contains("test.bank.id"), "{v}");
}

// Posting a payment for another bank is refused the same way, and nothing is stored.
#[tokio::test]
async fn a_payment_for_another_bank_is_refused_and_not_stored() {
    // The test node and its stores.
    let (app, state) = router_with_state().await;
    // Send a valid payment, but name another bank in the URL.
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/obp-bank-node/v5.1.0/hosts/test-host-a:8080/banks/other.bank/transaction-requests")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&valid_payload()).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    // Not found.
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    // Nothing reached the outbox.
    assert!(state.outbox.list(TEST_HOST, "test.bank.id", 10).await.unwrap().is_empty());
    // Nor under the other bank's name.
    assert!(state.outbox.list(TEST_HOST, "other.bank", 10).await.unwrap().is_empty());
}

// The node lists the OBP hosts it is on, with its bank on each.
#[tokio::test]
async fn hosts_lists_each_obp_host_with_the_nodes_bank() {
    // The test node.
    let (app, _state) = router_with_state().await;
    // Its OBP hosts.
    let (status, v) = get_json(app, "/obp-bank-node/v5.1.0/hosts").await;
    // Found.
    assert_eq!(status, StatusCode::OK);
    // One OBP host.
    assert_eq!(v["hosts"].as_array().unwrap().len(), 1);
    // Named by host and port.
    assert_eq!(v["hosts"][0]["host"], TEST_HOST);
    // With the node's bank there.
    assert_eq!(v["hosts"][0]["bank_id"], "test.bank.id");
}

// A list only shows rows made on its own OBP host, and a row made elsewhere is not found by id.
#[tokio::test]
async fn rows_made_on_another_obp_host_are_not_shown() {
    // The test node and its stores.
    let (app, state) = router_with_state().await;
    // A row made on another OBP host, with the same bank id there.
    state
        .outbox
        .insert(crate::outbox::NewEntry {
            // Its id.
            transaction_request_id: "tr-elsewhere",
            // Another OBP host.
            obp_host: "test-host-b:8081",
            // The same bank id, to show the OBP host alone keeps them apart.
            bank_id: "test.bank.id",
            // Any account.
            account_id: "acct-b",
            // Any payload.
            request_payload: "{}",
            // Any salt.
            commitment_salt: "s",
        })
        .await
        .unwrap();
    // The test OBP host's list.
    let (status, list) = get_json(app.clone(), &format!("{BANK}/transaction-requests")).await;
    // Found.
    assert_eq!(status, StatusCode::OK);
    // Without the other OBP host's row.
    assert!(list.as_array().unwrap().is_empty(), "{list}");
    // Asking for that row by id on the test OBP host.
    let (status, _) = get_json(app, &format!("{BANK}/transaction-requests/tr-elsewhere")).await;
    // Not found here.
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// POST a JSON body and read the status and JSON answer.
async fn post_json(app: axum::Router, uri: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    // The request.
    let request = Request::builder().method(Method::POST).uri(uri).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
    // Sent.
    let response = app.oneshot(request).await.unwrap();
    // Its status.
    let status = response.status();
    // Its body as JSON.
    (status, serde_json::from_slice(&body_bytes(response).await).unwrap())
}

// Bank A's introduction to this test node, as bank A's node would make it, with its salt.
fn introduction_from_bank_a() -> (obp_blockchain::IntroductionRecord, String) {
    // The details.
    let record = obp_blockchain::IntroductionRecord { obp_host: TEST_HOST.into(), from_bank_id: "rt.bank.a".into(), from_wallet: "addr_test1bank_a".into(), to_bank_id: "test.bank.id".into(), to_wallet: obp_blockchain::mock::MOCK_WALLET.into(), in_reply_to: None, introduced_at: chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap() };
    // With a salt.
    (record, "salt-of-bank-a".into())
}

// Put bank A's introduction on the mock chain, at this depth.
fn put_introduction(chain: &obp_blockchain::mock::MockBackend, depth: u32) {
    // The details and salt.
    let (record, salt) = introduction_from_bank_a();
    // As the chain shows it: the commitment, signed by and paid from bank A's wallet, paid to this node.
    chain.put_record("intro-from-a", obp_blockchain::OnChainRecord { schema: obp_blockchain::IntroductionRecord::SCHEMA_V1.into(), commitment: record.commit_v1(salt.as_bytes()), signer_address: "addr_test1bank_a".into(), depth, paid_to: obp_blockchain::mock::MOCK_WALLET.into() });
}

// Introducing this bank pays the other wallet with a commitment, and hands back details and salt that reproduce it.
#[tokio::test]
async fn an_introduction_is_written_with_its_details_and_salt() {
    // A mock chain to read back.
    let chain = Arc::new(obp_blockchain::mock::MockBackend::new());
    // The node on it.
    let (app, _) = router_with_chain("http://127.0.0.1:1", chain.clone()).await;
    // Introduce this bank to bank B.
    let (status, sent) = post_json(app.clone(), &format!("{BANK}/introductions"), serde_json::json!({"to_bank_id": "rt.bank.b", "to_wallet": "addr_test1bank_b"})).await;
    // Written.
    assert_eq!(status, StatusCode::CREATED, "{sent}");
    // Paid to bank B's wallet, with the commitment.
    assert_eq!(chain.written_introductions(), vec![("addr_test1bank_b".to_string(), sent["commitment"].as_str().unwrap().to_string())]);
    // The details and salt reproduce the commitment.
    assert!(obp_blockchain::verify_commitment(sent["preimage"].as_str().unwrap().as_bytes(), sent["salt"].as_str().unwrap().as_bytes(), sent["commitment"].as_str().unwrap()));
    // The details name both banks; the chain sees only the commitment.
    assert!(sent["preimage"].as_str().unwrap().contains("rt.bank.b"));
    // Listed as sent.
    let (_, listed) = get_json(app, &format!("{BANK}/introductions")).await;
    // With its id.
    assert_eq!(listed["sent"][0]["tx_id"], sent["tx_id"]);
}

// Accepting an introduction with its details remembers the wallet for that bank and sends one back.
#[tokio::test]
async fn accepting_an_introduction_remembers_the_wallet_and_replies() {
    // A mock chain.
    let chain = Arc::new(obp_blockchain::mock::MockBackend::new());
    // Bank A's introduction on it, deep enough.
    put_introduction(&chain, TEST_FINALITY_DEPTH);
    // The node on it.
    let (app, state) = router_with_chain("http://127.0.0.1:1", chain.clone()).await;
    // The details and salt bank A gave.
    let (record, salt) = introduction_from_bank_a();
    // Accept it as bank A.
    let (status, accepted) = post_json(app.clone(), &format!("{BANK}/introductions/intro-from-a/accept"), serde_json::json!({"bank_id": "rt.bank.a", "preimage": String::from_utf8(record.canonical_bytes()).unwrap(), "salt": salt})).await;
    // Accepted.
    assert_eq!(status, StatusCode::OK, "{accepted}");
    // Bank A's promises must now be signed by its wallet.
    assert_eq!(state.evidence.promise_signer("rt.bank.a").await.unwrap().as_deref(), Some("addr_test1bank_a"));
    // A reply went back to bank A's wallet, naming the introduction it answers.
    assert_eq!(chain.written_introductions().len(), 1);
    // To bank A.
    assert_eq!(chain.written_introductions()[0].0, "addr_test1bank_a");
    // Naming it.
    assert!(accepted["reply"]["preimage"].as_str().unwrap().contains("intro-from-a"));
    // Listed as received and accepted.
    let (_, listed) = get_json(app.clone(), &format!("{BANK}/introductions")).await;
    // As bank A.
    assert_eq!(listed["received"][0]["accepted_as"], "rt.bank.a");
    // Accepting again changes nothing and sends nothing.
    let (status, _) = post_json(app, &format!("{BANK}/introductions/intro-from-a/accept"), serde_json::json!({"bank_id": "rt.bank.a"})).await;
    // Same answer.
    assert_eq!(status, StatusCode::OK);
    // Still one reply.
    assert_eq!(chain.written_introductions().len(), 1);
}

// An introduction is not accepted before it is deep enough, nor with details that do not match it.
#[tokio::test]
async fn an_introduction_is_refused_when_shallow_or_its_details_do_not_match() {
    // A mock chain.
    let chain = Arc::new(obp_blockchain::mock::MockBackend::new());
    // Bank A's introduction, one block deep.
    put_introduction(&chain, 1);
    // The node on it.
    let (app, state) = router_with_chain("http://127.0.0.1:1", chain.clone()).await;
    // Too shallow.
    let (status, _) = post_json(app.clone(), &format!("{BANK}/introductions/intro-from-a/accept"), serde_json::json!({"bank_id": "rt.bank.a"})).await;
    // Try later.
    assert_eq!(status, StatusCode::CONFLICT);
    // Now deep enough.
    put_introduction(&chain, TEST_FINALITY_DEPTH);
    // The right details with the wrong salt.
    let (record, _) = introduction_from_bank_a();
    // Refused.
    let (status, _) = post_json(app.clone(), &format!("{BANK}/introductions/intro-from-a/accept"), serde_json::json!({"bank_id": "rt.bank.a", "preimage": String::from_utf8(record.canonical_bytes()).unwrap(), "salt": "guess"})).await;
    // As not matching.
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // The right details, accepted as the wrong bank.
    let (status, _) = post_json(app, &format!("{BANK}/introductions/intro-from-a/accept"), serde_json::json!({"bank_id": "rt.bank.z", "preimage": String::from_utf8(record.canonical_bytes()).unwrap(), "salt": "salt-of-bank-a"})).await;
    // Refused too.
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Nothing remembered, nothing sent.
    assert_eq!(state.evidence.promise_signer("rt.bank.a").await.unwrap(), None);
    // No reply.
    assert!(chain.written_introductions().is_empty());
}

// Accepting the reply to this node's own introduction sends nothing more.
#[tokio::test]
async fn accepting_a_reply_sends_nothing_back() {
    // A mock chain.
    let chain = Arc::new(obp_blockchain::mock::MockBackend::new());
    // The node on it.
    let (app, _) = router_with_chain("http://127.0.0.1:1", chain.clone()).await;
    // This node introduced itself to bank A first.
    let (status, _) = post_json(app.clone(), &format!("{BANK}/introductions"), serde_json::json!({"to_bank_id": "rt.bank.a", "to_wallet": "addr_test1bank_a"})).await;
    // Sent.
    assert_eq!(status, StatusCode::CREATED);
    // Bank A's answer arrives, deep enough.
    put_introduction(&chain, TEST_FINALITY_DEPTH);
    // Accepted without details.
    let (status, accepted) = post_json(app, &format!("{BANK}/introductions/intro-from-a/accept"), serde_json::json!({"bank_id": "rt.bank.a"})).await;
    // Accepted.
    assert_eq!(status, StatusCode::OK, "{accepted}");
    // No reply to a reply.
    assert!(accepted["reply"].is_null());
    // Only the first introduction was written.
    assert_eq!(chain.written_introductions().len(), 1);
}
