// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Router tests: static serving, the node list, and the proxy's pass-through,
//! whitelist, and error mapping — against a stub node bound on an ephemeral
//! port (the proxy goes over real HTTP via reqwest, so `oneshot` alone can't
//! stub the upstream).

use axum::body::{to_bytes, Body};
use axum::extract::Request as AxumRequest;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use tower::ServiceExt;

use crate::proxy::{build_router, AppState};
use crate::NodeConfig;

/// Serve `router` on an ephemeral localhost port, returning its base URL.
async fn spawn_stub(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

/// A stub Bank Node: health, an echo POST, and a 404-with-body endpoint.
fn stub_node() -> Router {
    Router::new()
        .route(
            "/obp-bank-node/v5.1.0/health",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                Json(serde_json::json!({ "status": "healthy", "auth_seen": auth }))
            }),
        )
        .route(
            "/obp-bank-node/v5.1.0/hosts/:obp_host/banks/:bank_id/transaction-requests",
            post(|req: AxumRequest| async move {
                let bytes = to_bytes(req.into_body(), 1024 * 1024).await.unwrap();
                let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                (StatusCode::ACCEPTED, Json(serde_json::json!({ "echo": v }))).into_response()
            }),
        )
        // The settlement capacity report, a fixed answer.
        .route(
            "/obp-bank-node/v5.1.0/settlement-capacity",
            // Any report will do.
            get(|| async { Json(serde_json::json!({ "buffer_percent": 5, "rails": [], "owed": [] })) }),
        )
        // Accepting an introduction echoes the body, so a test can see it arrived.
        .route(
            "/obp-bank-node/v5.1.0/hosts/:obp_host/banks/:bank_id/introductions/:tx_id/accept",
            post(|req: AxumRequest| async move {
                // The body the UI sent.
                let bytes = to_bytes(req.into_body(), 1024 * 1024).await.unwrap();
                // As JSON.
                let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                // Echoed back.
                Json(serde_json::json!({ "echo": v })).into_response()
            }),
        )
        .route(
            "/obp-bank-node/v5.1.0/hosts/:obp_host/banks/:bank_id/settlements/:key",
            get(|| async {
                (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({ "error_code": "OBP-BANK-NODE-NOT-FOUND-001" })),
                )
            }),
        )
}

fn app_with(nodes: Vec<NodeConfig>) -> Router {
    build_router(AppState::new(nodes, Default::default()).unwrap(), None)
}

fn node(name: &str, base_url: &str) -> NodeConfig {
    NodeConfig {
        name: name.into(),
        base_url: base_url.into(),
        bearer_token: None,
    }
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn get_req(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

#[tokio::test]
async fn index_and_assets_are_served() {
    let app = app_with(vec![node("a", "http://127.0.0.1:1")]);
    let resp = app.clone().oneshot(get_req("/")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ct = resp.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .to_string();
    assert!(ct.starts_with("text/html"));

    let resp = app.clone().oneshot(get_req("/app.js")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = app.clone().oneshot(get_req("/style.css")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

// The rationale page is served, with what Open Corridor changes.
#[tokio::test]
async fn rationale_page_is_served() {
    // A UI with one node, which is never called here.
    let app = app_with(vec![node("a", "http://127.0.0.1:1")]);
    // Ask for the page.
    let resp = app.oneshot(get_req("/rationale")).await.unwrap();
    // It is there.
    assert_eq!(resp.status(), StatusCode::OK);
    // Read the page as text.
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let page = String::from_utf8(bytes.to_vec()).unwrap();
    // It holds the list.
    assert!(page.contains("What Open Corridor changes"));
}

// The help page is served, with the script that restarts the nodes and UIs.
#[tokio::test]
async fn help_page_is_served() {
    // A UI with one node, which is never called here.
    let app = app_with(vec![node("a", "http://127.0.0.1:1")]);
    // Ask for the page.
    let resp = app.oneshot(get_req("/help")).await.unwrap();
    // It is there.
    assert_eq!(resp.status(), StatusCode::OK);
    // Read the page as text.
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    // Turn the bytes into a string.
    let page = String::from_utf8(bytes.to_vec()).unwrap();
    // It lists the restart script.
    assert!(page.contains("dev/restart_nodes.sh"));
}

// The Network page is served, and holds the container app.js draws into.
#[tokio::test]
async fn network_page_is_served() {
    // A UI with one node, which is never called here.
    let app = app_with(vec![node("a", "http://127.0.0.1:1")]);
    // Ask for the page.
    let resp = app.oneshot(get_req("/network")).await.unwrap();
    // It is there.
    assert_eq!(resp.status(), StatusCode::OK);
    // Read the page.
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    // As text.
    let page = String::from_utf8(bytes.to_vec()).unwrap();
    // app.js draws the network into this element.
    assert!(page.contains(r#"id="network-view""#));
}

#[tokio::test]
async fn api_nodes_lists_configured_nodes_in_order() {
    let app = app_with(vec![
        node("node-a", "http://127.0.0.1:1"),
        node("node-b", "http://127.0.0.1:1"),
    ]);
    let resp = app.oneshot(get_req("/api/nodes")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v[0]["name"], "node-a");
    assert_eq!(v[1]["name"], "node-b");
}

#[tokio::test]
async fn duplicate_node_names_are_refused() {
    assert!(AppState::new(
        vec![
            node("same", "http://127.0.0.1:1"),
            node("same", "http://127.0.0.1:2"),
        ],
        Default::default()
    )
    .is_err());
}

#[tokio::test]
async fn ui_defaults_are_served_verbatim() {
    let defaults = std::collections::HashMap::from([
        ("other_bank".to_string(), "rt.bank.b".to_string()),
        ("other_bank_id".to_string(), "rt.bank.b".to_string()),
    ]);
    let app = build_router(
        AppState::new(vec![node("node-a", "http://127.0.0.1:1")], defaults).unwrap(),
        None,
    );
    let resp = app.oneshot(get_req("/api/ui-defaults")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["other_bank"], "rt.bank.b");
    assert_eq!(v["other_bank_id"], "rt.bank.b");
}

#[tokio::test]
async fn ui_defaults_default_to_an_empty_object() {
    let app = app_with(vec![node("node-a", "http://127.0.0.1:1")]);
    let resp = app.oneshot(get_req("/api/ui-defaults")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v, serde_json::json!({}));
}

#[tokio::test]
async fn proxy_passes_get_through_to_the_node() {
    let base = spawn_stub(stub_node()).await;
    let app = app_with(vec![node("node-a", &base)]);
    let resp = app
        .oneshot(get_req("/api/nodes/node-a/health"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["status"], "healthy");
    // No bearer configured — no Authorization header reaches the node.
    assert_eq!(v["auth_seen"], "");
}

// The settlement capacity report is passed through, so the page can show whether the node can settle.
#[tokio::test]
async fn proxy_passes_the_settlement_capacity_report_through() {
    // A stub node.
    let base = spawn_stub(stub_node()).await;
    // The app in front of it.
    let app = app_with(vec![node("node-a", &base)]);
    // Ask for the report through the app.
    let resp = app.oneshot(get_req("/api/nodes/node-a/settlement-capacity")).await.unwrap();
    // Allowed.
    assert_eq!(resp.status(), StatusCode::OK);
    // The node's answer.
    assert_eq!(body_json(resp).await["buffer_percent"], 5);
}

#[tokio::test]
async fn proxy_attaches_configured_bearer_token() {
    let base = spawn_stub(stub_node()).await;
    let mut n = node("node-a", &base);
    n.bearer_token = Some("s3cret".into());
    let app = app_with(vec![n]);
    let resp = app
        .oneshot(get_req("/api/nodes/node-a/health"))
        .await
        .unwrap();
    let v = body_json(resp).await;
    assert_eq!(v["auth_seen"], "Bearer s3cret");
}

#[tokio::test]
async fn proxy_forwards_post_body_and_relays_status() {
    let base = spawn_stub(stub_node()).await;
    let app = app_with(vec![node("node-a", &base)]);
    let payload = serde_json::json!({ "value": { "currency": "KES", "amount": "500.00" } });
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/nodes/node-a/hosts/localhost:8080/banks/rt.bank.a4/transaction-requests")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let v = body_json(resp).await;
    assert_eq!(v["echo"], payload);
}

#[tokio::test]
async fn proxy_relays_upstream_error_status_and_body() {
    let base = spawn_stub(stub_node()).await;
    let app = app_with(vec![node("node-a", &base)]);
    let resp = app
        .oneshot(get_req("/api/nodes/node-a/hosts/localhost:8080/banks/rt.bank.a4/settlements/nope"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let v = body_json(resp).await;
    assert_eq!(v["error_code"], "OBP-BANK-NODE-NOT-FOUND-001");
}

#[tokio::test]
async fn proxy_refuses_unknown_node() {
    let app = app_with(vec![node("node-a", "http://127.0.0.1:1")]);
    let resp = app
        .oneshot(get_req("/api/nodes/ghost/health"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let v = body_json(resp).await;
    assert_eq!(v["error_code"], "OBP-BANK-NODE-UI-UNKNOWN-NODE");
}

#[tokio::test]
async fn proxy_refuses_paths_outside_the_whitelist() {
    // Never proxied: not a south-side read/trigger endpoint.
    let base = spawn_stub(stub_node()).await;
    let app = app_with(vec![node("node-a", &base)]);
    for uri in [
        "/api/nodes/node-a/outbox",
        // The old URLs, without the OBP host and bank, are not proxied.
        "/api/nodes/node-a/transaction-requests",
        "/api/nodes/node-a/hosts/localhost:8080/banks/rt.bank.a4/transaction-requests/x/y",
        "/api/nodes/node-a/hosts/localhost:8080/banks/rt.bank.a4/settlements/k/corridor/deeper",
        // A bank-scoped path needs both the OBP host and the bank.
        "/api/nodes/node-a/hosts/localhost:8080/transaction-requests",
    ] {
        let resp = app.clone().oneshot(get_req(uri)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "GET {uri}");
        let v = body_json(resp).await;
        assert_eq!(
            v["error_code"], "OBP-BANK-NODE-UI-PATH-NOT-ALLOWED",
            "GET {uri}"
        );
    }
    // POST is only allowed on the trigger endpoints and introductions.
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/nodes/node-a/hosts/localhost:8080/banks/rt.bank.a4/evidence")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn proxy_maps_unreachable_node_to_502() {
    // Port 1 refuses connections.
    let app = app_with(vec![node("node-a", "http://127.0.0.1:1")]);
    let resp = app
        .oneshot(get_req("/api/nodes/node-a/health"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let v = body_json(resp).await;
    assert_eq!(v["error_code"], "OBP-BANK-NODE-UI-UPSTREAM-001");
}

// A stub node that answers only its root `/health`, as the real node does.
fn stub_node_with_root_health() -> Router {
    // Only the root liveness endpoint.
    Router::new().route("/health", get(|| async { Json(serde_json::json!({ "status": "ok" })) }))
}

// Read a response body as text.
async fn body_text(resp: axum::response::Response) -> String {
    // The whole body.
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    // As UTF-8 text.
    String::from_utf8(bytes.to_vec()).unwrap()
}

// A GET request that asks for JSON.
fn get_json_req(uri: &str) -> Request<Body> {
    // Accept JSON, as a monitor would.
    Request::builder().uri(uri).header(header::ACCEPT, "application/json").body(Body::empty()).unwrap()
}

// `/alive` answers `true` as uncached JSON, even when the node is down.
#[tokio::test]
async fn alive_answers_true_without_touching_the_node() {
    // Port 1 refuses connections, so a call to the node would fail.
    let app = app_with(vec![node("node-a", "http://127.0.0.1:1")]);
    // Ask, without any login.
    let resp = app.oneshot(get_req("/alive")).await.unwrap();
    // It answers.
    assert_eq!(resp.status(), StatusCode::OK);
    // As JSON.
    assert!(resp.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("application/json"));
    // Not to be cached.
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    // The body is `true`.
    assert_eq!(body_text(resp).await, "true");
}

// `/health` is this app's own liveness, not the node's: ok even when the node is down.
#[tokio::test]
async fn health_answers_ok_without_touching_the_node() {
    // Port 1 refuses connections, so a forwarded request would give 502.
    let app = app_with(vec![node("node-a", "http://127.0.0.1:1")]);
    // Ask, without any login.
    let resp = app.oneshot(get_req("/health")).await.unwrap();
    // It answers.
    assert_eq!(resp.status(), StatusCode::OK);
    // As JSON.
    assert!(resp.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("application/json"));
    // Not to be cached.
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    // The body is OBP-API's.
    assert_eq!(body_text(resp).await, r#"{"status":"ok"}"#);
}

// `/status` as JSON is 200 and ok when every node answers, with the build details and OBP-API reported as disabled.
#[tokio::test]
async fn status_is_ok_when_the_nodes_answer() {
    // A node that answers its root `/health`.
    let base = spawn_stub(stub_node_with_root_health()).await;
    // A UI fronting it, with no setup page.
    let app = app_with(vec![node("node-a", &base)]);
    // Ask for JSON, without any login.
    let resp = app.oneshot(get_json_req("/status")).await.unwrap();
    // Ready.
    assert_eq!(resp.status(), StatusCode::OK);
    // Not to be cached.
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    // Read the report.
    let report = body_json(resp).await;
    // Overall ok.
    assert_eq!(report["status"], "ok");
    // This app.
    assert_eq!(report["service"], "OBP-Bank-Node-UI");
    // The build details are present.
    assert!(report["git_commit"].is_string() && report["instance_id"].is_string() && report["uptime_seconds"].is_u64());
    // The node check passed.
    assert_eq!(report["checks"]["nodes"]["status"], "ok");
    // It names the node.
    assert!(report["checks"]["nodes"]["detail"].as_str().unwrap().starts_with("node-a: "));
    // No obp_api block, so no OBP-API check.
    assert_eq!(report["obp_api"]["status"], "disabled");
}

// `/status` is 503 and degraded when a node does not answer.
#[tokio::test]
async fn status_is_503_when_a_node_is_unreachable() {
    // One node that answers and one on port 1, which refuses connections.
    let base = spawn_stub(stub_node_with_root_health()).await;
    // A UI fronting both.
    let app = app_with(vec![node("node-a", &base), node("node-b", "http://127.0.0.1:1")]);
    // Ask for JSON.
    let resp = app.oneshot(get_json_req("/status")).await.unwrap();
    // Not ready.
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    // Read the report.
    let report = body_json(resp).await;
    // Overall degraded.
    assert_eq!(report["status"], "degraded");
    // The node check failed.
    assert_eq!(report["checks"]["nodes"]["status"], "fail");
    // The detail names the node that did not answer.
    assert!(report["checks"]["nodes"]["detail"].as_str().unwrap().contains("node-b: "));
}

// `/status` answers HTML when the request does not ask for JSON, as a browser's does not.
#[tokio::test]
async fn status_answers_html_by_default() {
    // A node that answers.
    let base = spawn_stub(stub_node_with_root_health()).await;
    // A UI fronting it.
    let app = app_with(vec![node("node-a", &base)]);
    // A browser-like Accept header that does not list application/json.
    let request = Request::builder().uri("/status").header(header::ACCEPT, "text/html,application/xhtml+xml,*/*;q=0.8").body(Body::empty()).unwrap();
    // Ask.
    let resp = app.oneshot(request).await.unwrap();
    // Ready.
    assert_eq!(resp.status(), StatusCode::OK);
    // As HTML.
    assert!(resp.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/html"));
    // Not to be cached.
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    // The page says which app it is and how it went.
    assert!(body_text(resp).await.contains("OBP Bank Node UI Status"));
}

// The introductions page is served, with the elements app.js draws into.
#[tokio::test]
async fn introductions_page_is_served() {
    // A UI with one node, which is never called here.
    let app = app_with(vec![node("a", "http://127.0.0.1:1")]);
    // Ask for the page.
    let resp = app.oneshot(get_req("/introductions")).await.unwrap();
    // It is there.
    assert_eq!(resp.status(), StatusCode::OK);
    // Read the page.
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    // As text.
    let page = String::from_utf8(bytes.to_vec()).unwrap();
    // The form and the tables.
    assert!(page.contains(r#"id="introduce-form""#) && page.contains(r#"id="introductions-view""#));
}

// Accepting an introduction goes through the proxy to the node, body and all.
#[tokio::test]
async fn proxy_forwards_accepting_an_introduction() {
    // A stub node.
    let base = spawn_stub(stub_node()).await;
    // The UI in front of it.
    let app = app_with(vec![node("node-a", &base)]);
    // What the operator sends.
    let payload = serde_json::json!({ "bank_id": "rt.bank.a4", "preimage": null, "salt": null });
    // Accept through the proxy.
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/nodes/node-a/hosts/localhost:8080/banks/rt.bank.b4/introductions/abc123/accept")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    // Passed on.
    assert_eq!(resp.status(), StatusCode::OK);
    // With the same body.
    assert_eq!(body_json(resp).await["echo"], payload);
}
