// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! The `/setup` operator page: reconcile a running OBP host against
//! the app config's declarative `setup` block.
//!
//! Every desired item (routing scheme, bank, account, FX rate, broker
//! registration, role grant, and the node's Consumer: Platform App, Scopes,
//! view access) renders as a check — `GET`-only, no side
//! effects — plus an explicit apply action that mirrors what
//! `dev/setup_obp.sh` sends. Applies are idempotent: "already exists"
//! responses (OBP-30515 schemes, OBP-30216 entitlements, existing accounts)
//! count as success, so re-applying a converged OBP host is a no-op.
//!
//! The page acts as the logged-in administrator (see `oidc.rs`) with that
//! user's entitlements — there is no service credential. It never creates
//! users and never touches email validation: accounts and grants that name
//! an `owner_username`/`username` require the user to already exist, and a
//! missing user is reported as an error, not provisioned.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::warn;

use crate::oidc::{self, Oidc};
use crate::{ObpApiConfig, SetupConfig, SetupNode, SetupRouting};

const SETUP_HTML: &str = include_str!("static/setup.html");
const SETUP_JS: &str = include_str!("static/setup.js");
const ACCOUNTS_HTML: &str = include_str!("static/accounts.html");
const ACCOUNTS_JS: &str = include_str!("static/accounts.js");

#[derive(Clone)]
pub struct SetupState(Arc<Inner>);

struct Inner {
    cfg: ObpApiConfig,
    setup: SetupConfig,
    oidc: Oidc,
    http: reqwest::Client,
}

impl SetupState {
    pub fn new(cfg: ObpApiConfig, setup: SetupConfig) -> anyhow::Result<Self> {
        let http = crate::tls::http_client_builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()?;
        Ok(SetupState(Arc::new(Inner {
            oidc: Oidc::new(cfg.clone(), http.clone()),
            cfg,
            setup,
            http,
        })))
    }

    // OBP-API's base URL, for the soft check on the root `/status` page.
    pub fn obp_api_base_url(&self) -> &str {
        // As configured in the obp_api block.
        &self.0.cfg.base_url
    }

    fn obp_url(&self, path: &str) -> String {
        format!("{}{}", self.0.cfg.base_url.trim_end_matches('/'), path)
    }

    /// One OBP-API call as the session's admin; returns status + JSON body
    /// (`{}` when the body is not JSON).
    async fn obp(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Value), String> {
        let url = self.obp_url(path);
        let mut req = self
            .0
            .http
            .request(method.as_str().parse().unwrap(), &url);
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        if let Some(body) = body {
            req = req.json(body);
        }
        let resp = req.send().await.map_err(|e| format!("{url}: {e}"))?;
        let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let body = resp.json::<Value>().await.unwrap_or_else(|_| json!({}));
        Ok((status, body))
    }
}

/// Routes for the setup page. With no `obp_api` config the page and its API
/// answer with an explicit "not configured" instead of vanishing, so the
/// header link never 404s mysteriously.
pub fn router(state: Option<SetupState>) -> Router {
    match state {
        Some(state) => Router::new()
            .route("/setup", get(|| async { Html(SETUP_HTML) }))
            .route(
                "/setup.js",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/javascript")],
                        SETUP_JS,
                    )
                }),
            )
            .route("/accounts", get(|| async { Html(ACCOUNTS_HTML) }))
            .route(
                "/accounts.js",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/javascript")],
                        ACCOUNTS_JS,
                    )
                }),
            )
            .route("/setup/login", get(login))
            .route("/setup/callback", get(callback))
            .route("/setup/logout", post(logout))
            .route("/api/setup/me", get(me))
            .route("/api/setup/status", get(status))
            .route("/api/setup/account-directory", get(account_directory))
            .route("/api/setup/apply", post(apply))
            .route("/api/setup/request-entitlement", post(request_entitlement))
            .route("/api/setup/test-account", post(test_account))
            .with_state(state),
        None => {
            let not_configured = || async {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({
                        "error_code": "OBP-BANK-NODE-UI-SETUP-NOT-CONFIGURED",
                        "message": "add an obp_api block to the app config to enable the setup page",
                    })),
                )
            };
            Router::new()
                .route(
                    "/setup",
                    get(|| async {
                        Html(
                            "<h1>Setup not configured</h1>\
                             <p>Add an <code>obp_api</code> block to the app config \
                             to enable this page.</p>",
                        )
                    }),
                )
                .route(
                    "/accounts",
                    get(|| async {
                        Html(
                            "<h1>Accounts not configured</h1>\
                             <p>Add an <code>obp_api</code> block to the app config \
                             to enable this page.</p>",
                        )
                    }),
                )
                .route("/api/setup/me", get(not_configured))
                .route("/api/setup/status", get(not_configured))
                .route("/api/setup/account-directory", get(not_configured))
                .route("/api/setup/apply", post(not_configured))
                .route("/api/setup/test-account", post(not_configured))
        }
    }
}

// ---------------------------------------------------------------------------
// Login flow

#[derive(Deserialize)]
struct LoginParams {
    /// Same-app path to return to after the callback (`/setup`, `/accounts`).
    #[serde(default)]
    next: Option<String>,
}

async fn login(State(state): State<SetupState>, Query(params): Query<LoginParams>) -> Response {
    // Only same-app absolute paths — the callback redirect must never leave
    // the app ("//host" would).
    let next = match params.next.as_deref() {
        Some(p) if p.starts_with('/') && !p.starts_with("//") => p.to_string(),
        _ => "/setup".to_string(),
    };
    match state.0.oidc.begin_login(next).await {
        Ok(url) => Redirect::temporary(&url).into_response(),
        Err(e) => error(
            StatusCode::BAD_GATEWAY,
            "OBP-BANK-NODE-UI-SETUP-OIDC-001",
            format!("cannot start login: {e:#}"),
        ),
    }
}

#[derive(Deserialize)]
struct CallbackParams {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

async fn callback(
    State(state): State<SetupState>,
    Query(params): Query<CallbackParams>,
) -> Response {
    if let Some(err) = params.error {
        return error(
            StatusCode::BAD_GATEWAY,
            "OBP-BANK-NODE-UI-SETUP-OIDC-002",
            format!(
                "provider refused the login: {err} {}",
                params.error_description.unwrap_or_default()
            ),
        );
    }
    let (Some(code), Some(oauth_state)) = (params.code, params.state) else {
        return error(
            StatusCode::BAD_REQUEST,
            "OBP-BANK-NODE-UI-SETUP-OIDC-003",
            "callback is missing code or state".into(),
        );
    };
    match state.0.oidc.complete_login(&oauth_state, &code).await {
        Ok((session_id, next)) => (
            [(header::SET_COOKIE, oidc::session_cookie(&session_id))],
            Redirect::to(&next),
        )
            .into_response(),
        Err(e) => error(
            StatusCode::BAD_GATEWAY,
            "OBP-BANK-NODE-UI-SETUP-OIDC-004",
            format!("code exchange failed: {e:#}"),
        ),
    }
}

async fn logout(State(state): State<SetupState>, headers: HeaderMap) -> Response {
    if let Some(sid) = oidc::session_id_from_cookies(&headers) {
        state.0.oidc.logout(&sid);
    }
    (
        [(header::SET_COOKIE, oidc::clear_session_cookie())],
        Json(json!({ "logged_out": true })),
    )
        .into_response()
}

/// The session's access token, or the 401 the API handlers return without it.
async fn require_token(state: &SetupState, headers: &HeaderMap) -> Result<String, Response> {
    let token = match oidc::session_id_from_cookies(headers) {
        Some(sid) => state.0.oidc.access_token(&sid).await,
        None => None,
    };
    token.ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error_code": "OBP-BANK-NODE-UI-SETUP-LOGIN-REQUIRED",
                "message": "log in to OBP-API to use this page",
                "login_url": "/setup/login",
            })),
        )
            .into_response()
    })
}

// ---------------------------------------------------------------------------
// Current user

struct Me {
    user_id: String,
    username: String,
    entitlements: Vec<MeEntitlement>,
}

struct MeEntitlement {
    /// Empty for system roles.
    bank_id: String,
    role: String,
    /// "manual", "create_just_in_time_entitlements", or the virtual markers
    /// "super_admin_user_ids" / "oidc_operator_user_ids". Empty when the
    /// running OBP-API predates the field.
    created_by_process: String,
    /// user_id of the granter when a person made the grant; absent for
    /// system processes, virtual entitlements, and pre-field rows.
    granted_by_user_id: Option<String>,
}

async fn fetch_me(state: &SetupState, token: &str) -> Result<Me, String> {
    // v6.0.0 (not v5.1.0): its entitlements list includes the VIRTUAL
    // entitlements of `super_admin_user_ids` users (CanCreateEntitlementAt
    // One/AnyBank, CanGetAnyUser, marked created_by_process
    // "super_admin_user_ids") — without them a super admin's granting
    // rights show as missing here while grants succeed anyway.
    let (status, body) = state
        .obp(Method::GET, "/obp/v6.0.0/users/current", Some(token), None)
        .await?;
    if !status.is_success() {
        return Err(format!("GET /users/current returned {status}: {body}"));
    }
    let entitlements = body["entitlements"]["list"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|e| MeEntitlement {
                    bank_id: e["bank_id"].as_str().unwrap_or("").to_string(),
                    role: e["role_name"].as_str().unwrap_or("").to_string(),
                    created_by_process: e["created_by_process"]
                        .as_str()
                        .unwrap_or("")
                        .to_string(),
                    granted_by_user_id: e["granted_by_user_id"]
                        .as_str()
                        .map(|s| s.to_string()),
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Me {
        user_id: body["user_id"].as_str().unwrap_or("").to_string(),
        username: body["username"].as_str().unwrap_or("").to_string(),
        entitlements,
    })
}

async fn me(State(state): State<SetupState>, headers: HeaderMap) -> Response {
    let token = match require_token(&state, &headers).await {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    match fetch_me(&state, &token).await {
        Ok(me) => Json(json!({
            "logged_in": true,
            "user_id": me.user_id,
            "username": me.username,
            "entitlements": me.entitlements.iter().map(|e| json!({
                "bank_id": e.bank_id,
                "role_name": e.role,
                "created_by_process": e.created_by_process,
                "granted_by_user_id": e.granted_by_user_id,
            })).collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(e) => error(
            StatusCode::BAD_GATEWAY,
            "OBP-BANK-NODE-UI-SETUP-OBP-001",
            e,
        ),
    }
}

// ---------------------------------------------------------------------------
// Checks

/// Admin roles the configured applies will need, derived from the setup
/// block: `(bank_id, role)` with empty bank_id for system roles.
/// The bank attribute that marks a bank as an Open Corridor participant.
/// getBanks lists every bank on the OBP host; callers keep the ones that
/// carry this attribute with the value `true`.
pub const PARTICIPANT_ATTRIBUTE: &str = "OPEN_CORRIDOR_PARTICIPANT";

fn required_admin_roles(setup: &SetupConfig) -> Vec<(String, String)> {
    let mut roles = Vec::new();
    if !setup.routing_schemes.is_empty() {
        roles.push((String::new(), "CanCreateRoutingScheme".to_string()));
    }
    if let Some(bank) = &setup.bank {
        roles.push((String::new(), "CanCreateBank".to_string()));
        // Marking the bank as an Open Corridor participant.
        roles.push((bank.id.clone(), "CanCreateBankAttribute".to_string()));
        if !bank.accounts.is_empty() {
            roles.push((bank.id.clone(), "CanCreateAccount".to_string()));
            // The account checks read the bank's account directory.
            roles.push((
                bank.id.clone(),
                "CanGetAccountDirectoryAtOneBank".to_string(),
            ));
            // Routings on boot-provisioned accounts are attached via Update
            // Account when the create refuses with already-exists.
            if bank.accounts.iter().any(|a| !a.routings.is_empty()) {
                roles.push((bank.id.clone(), "CanUpdateAccount".to_string()));
            }
        }
        if !bank.fx.is_empty() {
            roles.push((bank.id.clone(), "CanCreateFxRate".to_string()));
        }
        if bank.broker.is_some() {
            roles.push((
                bank.id.clone(),
                "CanConfigureAmqpBankBroker".to_string(),
            ));
        }
        if !bank.role_grants.is_empty() {
            roles.push((
                bank.id.clone(),
                "CanCreateEntitlementAtOneBank".to_string(),
            ));
        }
        if let Some(node) = &bank.node {
            // Finding the node's Consumer by name, and its Platform App mark.
            roles.push((String::new(), "CanGetConsumers".to_string()));
            roles.push((String::new(), "CanGetPlatformApps".to_string()));
            roles.push((String::new(), "CanCreatePlatformApp".to_string()));
            if !node.scopes.is_empty() {
                // Reading another Consumer's Scopes (v4.0.0 Get Scopes for Consumer).
                roles.push((
                    String::new(),
                    "CanGetEntitlementsForAnyUserAtAnyBank".to_string(),
                ));
                roles.push((bank.id.clone(), "CanCreateScopeAtOneBank".to_string()));
            }
            if !node.corridor_accounts.is_empty() {
                roles.push((String::new(), "CanCreateCustomView".to_string()));
            }
        }
    }
    roles
}

/// `required_role` = `(bank_id, role)` the item's Apply needs (empty bank_id
/// for system roles). The UI offers "Request role" next to Apply with it —
/// an admin without the role files an OBP entitlement request instead of
/// self-granting.
fn item(
    id: String,
    section: &str,
    title: String,
    status: &str,
    detail: String,
    required_role: (&str, &str),
) -> Value {
    json!({
        "id": id,
        "section": section,
        "title": title,
        "status": status,
        "detail": detail,
        "required_role": { "bank_id": required_role.0, "role": required_role.1 },
    })
}

/// Classify a check response: 404 (or an OBP not-found business code) means
/// "missing"; success means "ok"; anything else is surfaced verbatim.
fn classify(status: StatusCode, body: &Value, ok_detail: String) -> (&'static str, String) {
    if status.is_success() {
        return ("ok", ok_detail);
    }
    let message = body["message"].as_str().unwrap_or("").to_string();
    // OBP-40054 = no AMQP broker registered — absence, not failure (OBP-API
    // reports it as 400).
    if status == StatusCode::NOT_FOUND
        || message.contains("not found")
        || message.contains("NotFound")
        || message.contains("OBP-40054")
    {
        return ("missing", message);
    }
    ("error", format!("{status}: {message}"))
}

async fn status(State(state): State<SetupState>, headers: HeaderMap) -> Response {
    let token = match require_token(&state, &headers).await {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let setup = &state.0.setup;
    let mut items: Vec<Value> = Vec::new();

    // OBP-API root — reachability + version, no auth involved.
    let api = match state.obp(Method::GET, "/obp/v5.1.0/root", None, None).await {
        Ok((status, body)) if status.is_success() => json!({
            "status": "ok",
            "version": body["version"],
            "git_commit": body["git_commit"],
        }),
        Ok((status, body)) => json!({ "status": "error", "detail": format!("{status}: {body}") }),
        Err(e) => json!({ "status": "error", "detail": e }),
    };

    // The admin's own entitlements vs what the applies below will need.
    let me = match fetch_me(&state, &token).await {
        Ok(me) => me,
        Err(e) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "OBP-BANK-NODE-UI-SETUP-OBP-001",
                e,
            )
        }
    };
    for (bank_id, role) in required_admin_roles(setup) {
        // System-level CanCreateEntitlementAtAnyBank satisfies the per-bank
        // granting requirement — OBP checks the same implication.
        let satisfied_by = me.entitlements.iter().find(|e| {
            (e.bank_id == bank_id && e.role == role)
                || (role == "CanCreateEntitlementAtOneBank"
                    && e.bank_id.is_empty()
                    && e.role == "CanCreateEntitlementAtAnyBank")
        });
        items.push(item(
            format!("myrole:{bank_id}:{role}"),
            "me",
            format!(
                "{role} {}",
                if bank_id.is_empty() {
                    "(system)".to_string()
                } else {
                    format!("({bank_id})")
                }
            ),
            if satisfied_by.is_some() { "ok" } else { "missing" },
            match satisfied_by {
                // Provenance: created_by_process, plus the granter when a
                // person made the grant.
                Some(e) => match &e.granted_by_user_id {
                    Some(granter) => {
                        format!("{} · granted by {}", e.created_by_process, granter)
                    }
                    None => e.created_by_process.clone(),
                },
                None => "Apply (self-grant)".to_string(),
            },
            (&bank_id, &role),
        ));
    }

    // Routing schemes. The title carries the scheme's category — BANK
    // schemes address a bank (BIC), ACCOUNT schemes an account (IBAN, OBP);
    // both halves of a payment's routing pairs are validated against them.
    for scheme in &setup.routing_schemes {
        let name = scheme["scheme"].as_str().unwrap_or("?");
        let kind = match scheme["category"].as_str().unwrap_or("") {
            "ACCOUNT" => "Account routing scheme",
            "BANK" => "Bank routing scheme",
            _ => "Routing scheme",
        };
        let (status_str, detail) = match state
            .obp(
                Method::GET,
                &format!("/obp/v7.0.0/routing-schemes/{name}"),
                Some(&token),
                None,
            )
            .await
        {
            Ok((status, body)) => {
                let (s, d) = classify(
                    status,
                    &body,
                    format!("status {}", body["status"].as_str().unwrap_or("?")),
                );
                if s == "ok" && body["status"] != scheme["status"] {
                    (
                        "differs",
                        format!(
                            "registered but status is {} (want {})",
                            body["status"], scheme["status"]
                        ),
                    )
                } else {
                    (s, d)
                }
            }
            Err(e) => ("error", e),
        };
        items.push(item(
            format!("scheme:{name}"),
            "schemes",
            format!("{kind} {name}"),
            status_str,
            detail,
            ("", "CanCreateRoutingScheme"),
        ));
    }

    // The own bank, its accounts / FX rates / broker registration, and the
    // role grants at it.
    if let Some(bank) = &setup.bank {
        let b = &bank.id;
        // One read of the bank answers both the bank check and the participant check.
        let bank_read = state
            .obp(
                Method::GET,
                &format!("/obp/v5.1.0/banks/{b}"),
                Some(&token),
                None,
            )
            .await;
        let (status_str, detail) = match &bank_read {
            Ok((status, body)) => classify(
                *status,
                body,
                format!("{}", body["full_name"].as_str().unwrap_or("")),
            ),
            Err(e) => ("error", e.clone()),
        };
        items.push(item(
            format!("bank:{b}"),
            "banks",
            format!("Bank {b}"),
            status_str,
            detail,
            ("", "CanCreateBank"),
        ));

        // The bank is marked as an Open Corridor participant, so that getBanks
        // callers (the Bank Node UI's bank pickers) can tell it apart from
        // banks on the OBP host that are not in the corridor.
        let (status_str, detail) = match &bank_read {
            // The bank exists: look for the attribute among its active attributes.
            Ok((status, body)) if status.is_success() => {
                // True when the bank carries OPEN_CORRIDOR_PARTICIPANT = true.
                let marked = body["attributes"].as_array().is_some_and(|list| {
                    // Any attribute with that name and the value true.
                    list.iter().any(|attribute| {
                        // Same name.
                        attribute["name"].as_str() == Some(PARTICIPANT_ATTRIBUTE)
                            // And the value true, in any letter case.
                            && attribute["value"].as_str().is_some_and(|v| v.eq_ignore_ascii_case("true"))
                    })
                });
                // Report what was found.
                if marked {
                    ("ok", format!("{PARTICIPANT_ATTRIBUTE} = true"))
                } else {
                    ("missing", format!("no {PARTICIPANT_ATTRIBUTE} attribute"))
                }
            }
            // The bank itself is missing: create it first.
            Ok(_) => ("missing", "create the bank first".to_string()),
            // OBP-API did not answer.
            Err(e) => ("error", e.clone()),
        };
        items.push(item(
            format!("participant:{b}"),
            "banks",
            format!("Bank {b} is an Open Corridor participant"),
            status_str,
            detail,
            (b.as_str(), "CanCreateBankAttribute"),
        ));

        // One directory listing answers every account check. The per-account
        // GETs need a view on the account, which the admin does not hold on
        // accounts owned by the node service users; the directory endpoint is
        // role-based (CanGetAccountDirectoryAtOneBank) and view-independent.
        let directory = state
            .obp(
                Method::GET,
                &format!("/obp/v6.0.0/banks/{b}/account-directory?limit=500"),
                Some(&token),
                None,
            )
            .await;
        for account in &bank.accounts {
            let a = &account.id;
            let (status_str, detail) = match &directory {
                Ok((status, body)) if status.is_success() => {
                    let found = body["accounts"].as_array().and_then(|list| {
                        list.iter()
                            .find(|e| e["account_id"].as_str() == Some(a.as_str()))
                    });
                    match found {
                        Some(entry) => {
                            // Configured routings must all be present (the
                            // directory also lists the implicit OBP one).
                            let missing: Vec<String> = account
                                .routings
                                .iter()
                                .filter(|r| {
                                    !entry["account_routings"]
                                        .as_array()
                                        .map(|list| {
                                            list.iter().any(|a| {
                                                a["scheme"].as_str() == Some(r.scheme.as_str())
                                                    && a["address"].as_str()
                                                        == Some(r.address.as_str())
                                            })
                                        })
                                        .unwrap_or(false)
                                })
                                .map(|r| r.scheme.clone())
                                .collect();
                            if missing.is_empty() {
                                ("ok", entry["label"].as_str().unwrap_or("").to_string())
                            } else {
                                ("differs", format!("missing routing: {}", missing.join(", ")))
                            }
                        }
                        None => ("missing", String::new()),
                    }
                }
                Ok((_, body)) => {
                    let message = body["message"].as_str().unwrap_or("").to_string();
                    if message.contains("OBP-20006") {
                        (
                            "unverified",
                            format!("cannot list accounts; Apply is idempotent — {message}"),
                        )
                    } else if message.contains("OBP-30001") {
                        // Without the bank its accounts cannot exist either.
                        ("missing", format!("bank {b} not created yet"))
                    } else {
                        ("error", message)
                    }
                }
                Err(e) => ("error", e.clone()),
            };
            items.push(item(
                format!("account:{b}/{a}"),
                "banks",
                format!("Account {b} / {a}"),
                status_str,
                detail,
                (b, "CanCreateAccount"),
            ));
        }

        for fx in &bank.fx {
            let (from, to) = (&fx.from_currency, &fx.to_currency);
            let (status_str, detail) = match state
                .obp(
                    Method::GET,
                    &format!("/obp/v5.1.0/banks/{b}/fx/{from}/{to}"),
                    Some(&token),
                    None,
                )
                .await
            {
                Ok((status, body)) => {
                    if status.is_success() {
                        ("ok", format!("rate {}", body["conversion_value"]))
                    } else {
                        let message = body["message"].as_str().unwrap_or("").to_string();
                        // OBP-10004 = no rate for this currency pair; OBP-30001
                        // = no bank yet. Anything else (auth, scope) proves
                        // nothing about the rate.
                        if message.contains("OBP-10004") {
                            ("missing", message)
                        } else if message.contains("OBP-30001") {
                            ("missing", format!("bank {b} not created yet"))
                        } else {
                            ("error", message)
                        }
                    }
                }
                Err(e) => ("error", e),
            };
            items.push(item(
                format!("fx:{b}:{from}:{to}"),
                "banks",
                format!("FX {from}→{to} ({b})"),
                status_str,
                detail,
                (b, "CanCreateFxRate"),
            ));
        }

        if let Some(broker) = &bank.broker {
            let (status_str, detail) = match state
                .obp(
                    Method::GET,
                    &format!("/obp/v7.0.0/banks/{b}/amqp-broker"),
                    Some(&token),
                    None,
                )
                .await
            {
                Ok((status, body)) if status.is_success() => {
                    // Compare the desired fields OBP-API reads back (it never
                    // returns the password, so that stays unchecked).
                    let mismatched: Vec<String> = broker
                        .as_object()
                        .map(|o| {
                            o.iter()
                                .filter(|(k, v)| *k != "password" && body[*k] != **v)
                                .map(|(k, _)| k.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    if mismatched.is_empty() {
                        ("ok", format!("vhost {}", body["virtual_host"]))
                    } else {
                        ("differs", format!("differs on: {}", mismatched.join(", ")))
                    }
                }
                Ok((status, body)) => classify(status, &body, String::new()),
                Err(e) => ("error", e),
            };
            items.push(item(
                format!("broker:{b}"),
                "banks",
                format!("AMQP broker ({b})"),
                status_str,
                detail,
                (b, "CanConfigureAmqpBankBroker"),
            ));
        }

        // Role grants at the own bank for pre-existing users (never
        // created here).
        for grant in &bank.role_grants {
            let (status_str, detail) = match lookup_user(&state, &token, &grant.username).await {
                Ok(UserLookup::Found(user)) => {
                    let held = user["entitlements"]["list"]
                        .as_array()
                        .map(|list| {
                            list.iter().any(|e| {
                                e["bank_id"].as_str().unwrap_or("") == *b
                                    && e["role_name"].as_str().unwrap_or("") == grant.role
                            })
                        })
                        .unwrap_or(false);
                    if held {
                        ("ok", String::new())
                    } else {
                        ("missing", String::new())
                    }
                }
                Ok(other) => ("error", other.refusal(&grant.username)),
                Err(e) => ("error", e),
            };
            items.push(item(
                format!("grant:{}@{}:{}", grant.username, b, grant.role),
                "grants",
                format!("{} for {} ({})", grant.role, grant.username, b),
                status_str,
                detail,
                // Granting an entitlement to another user needs granting
                // rights at the bank (or superadmin).
                (b, "CanCreateEntitlementAtOneBank"),
            ));
        }

        if let Some(node) = &bank.node {
            items.extend(node_items(&state, &token, b, node).await);
        }
    }

    Json(json!({
        "bank": setup.bank.as_ref().map(|b| b.id.clone()),
        "generated_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "obp_api": {
            "base_url": state.0.cfg.base_url,
            "oauth_provider": state.0.cfg.oauth_provider,
        },
        "api": api,
        "me": { "user_id": me.user_id, "username": me.username },
        "items": items,
    }))
    .into_response()
}

// ---------------------------------------------------------------------------
// Account directory

/// `GET /api/setup/account-directory` — the configured bank's account
/// directory, for the `/accounts` page. The directory endpoint is role-based
/// (CanGetAccountDirectoryAtOneBank) and view-independent, so it lists
/// accounts the admin holds no view on; OBP-API's status and body are
/// relayed verbatim.
async fn account_directory(State(state): State<SetupState>, headers: HeaderMap) -> Response {
    let token = match require_token(&state, &headers).await {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let Some(bank) = &state.0.setup.bank else {
        return error(
            StatusCode::NOT_FOUND,
            "OBP-BANK-NODE-UI-SETUP-NO-BANK",
            "add setup.bank to the app config to list its account directory".into(),
        );
    };
    match state
        .obp(
            Method::GET,
            &format!("/obp/v6.0.0/banks/{}/account-directory?limit=500", bank.id),
            Some(&token),
            None,
        )
        .await
    {
        Ok((status, body)) => (status, Json(body)).into_response(),
        Err(e) => error(
            StatusCode::BAD_GATEWAY,
            "OBP-BANK-NODE-UI-SETUP-OBP-001",
            e,
        ),
    }
}

// ---------------------------------------------------------------------------
// Applies

#[derive(Deserialize)]
struct ApplyRequest {
    id: String,
}

/// Resolve an existing username to a user_id — a missing user is an error by
/// design (this page never registers users).
async fn resolve_user_id(state: &SetupState, token: &str, username: &str) -> Result<String, String> {
    match lookup_user(state, token, username).await? {
        UserLookup::Found(user) => user["user_id"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| format!("no user_id in the response for {username}")),
        other => Err(other.refusal(username)),
    }
}

/// What OBP-API knows about a username.
enum UserLookup {
    /// The one user with that username.
    Found(Value),
    NotFound,
    /// The same username exists at several identity providers.
    Several(usize),
    /// OBP-API refused the lookup (for example the admin lacks CanGetAnyUser).
    Refused(StatusCode, Value),
}

impl UserLookup {
    /// Why no single user came back, for the page.
    fn refusal(&self, username: &str) -> String {
        match self {
            UserLookup::Found(_) => String::new(),
            UserLookup::NotFound => format!(
                "user {username} does not exist — service users are provisioned outside this app"
            ),
            UserLookup::Several(n) => format!(
                "{n} users are named {username}, at different identity providers — this page cannot tell which one is meant"
            ),
            UserLookup::Refused(status, body) => format!(
                "cannot look up user {username} — {status}: {}",
                body["message"].as_str().unwrap_or("")
            ),
        }
    }
}

/// The path of `GET /obp/v7.0.0/users` filtered to one username.
fn users_by_username_path(username: &str) -> String {
    let query = reqwest::Url::parse_with_params("http://obp/", [("username", username)])
        .ok()
        .and_then(|url| url.query().map(str::to_owned))
        .unwrap_or_default();
    format!("/obp/v7.0.0/users?{query}")
}

/// Look a user up by username. OBP-API matches the username exactly, but the
/// same username can exist at several identity providers, and deleted users
/// are listed too; only one live user counts as found.
async fn lookup_user(state: &SetupState, token: &str, username: &str) -> Result<UserLookup, String> {
    let (status, body) = state
        .obp(Method::GET, &users_by_username_path(username), Some(token), None)
        .await?;
    if !status.is_success() {
        return Ok(UserLookup::Refused(status, body));
    }
    let users: Vec<&Value> = body["users"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter(|u| u["username"].as_str() == Some(username))
                .filter(|u| u["is_deleted"].as_bool() != Some(true))
                .collect()
        })
        .unwrap_or_default();
    Ok(match users.as_slice() {
        [] => UserLookup::NotFound,
        [user] => UserLookup::Found((*user).clone()),
        several => UserLookup::Several(several.len()),
    })
}

/// With an `account_id` the account is created under that id (PUT — the
/// configured corridor accounts have meaningful ids); without one OBP-API
/// generates the id (POST) and returns it in the response. Both are the
/// v7.0.0 Create Account, whose response carries the implicit OBP routing.
async fn create_account(
    state: &SetupState,
    token: &str,
    me: &Me,
    bank_id: &str,
    account_id: Option<&str>,
    label: &str,
    currency: &str,
    owner_username: Option<&str>,
    routings: &[SetupRouting],
) -> Result<(StatusCode, Value), String> {
    let owner = match owner_username {
        Some(username) => resolve_user_id(state, token, username).await?,
        None => me.user_id.clone(),
    };
    let (method, path) = match account_id {
        Some(a) => (
            Method::PUT,
            format!("/obp/v7.0.0/banks/{bank_id}/accounts/{a}"),
        ),
        None => (Method::POST, format!("/obp/v7.0.0/banks/{bank_id}/accounts")),
    };
    let routings_json: Vec<Value> = routings
        .iter()
        .map(|r| json!({ "scheme": r.scheme, "address": r.address }))
        .collect();
    let (status, body) = state
        .obp(
            method,
            &path,
            Some(token),
            Some(&json!({
                "user_id": owner,
                "label": label,
                "product_code": "OPEN_CORRIDOR",
                "balance": { "currency": currency, "amount": "0" },
                "branch_id": "",
                "account_routings": routings_json.clone(),
            })),
        )
        .await?;
    // Boot-provisioned accounts (the OBP-* settlement pair) already exist, so
    // the create refuses — attach the configured routings via Update Account
    // instead. Only when routings are configured: the update replaces the
    // account's routing list wholesale.
    if !routings.is_empty() && body["message"].as_str().unwrap_or("").contains("OBP-30208") {
        if let Some(a) = account_id {
            return state
                .obp(
                    Method::PUT,
                    &format!("/obp/v5.1.0/management/banks/{bank_id}/accounts/{a}"),
                    Some(token),
                    Some(&json!({
                        "label": label,
                        "type": "OPEN_CORRIDOR",
                        "branch_id": "",
                        "account_routings": routings_json,
                    })),
                )
                .await;
        }
    }
    Ok((status, body))
}

// ---------------------------------------------------------------------------
// The node's Consumer

fn node_of<'a>(setup: &'a SetupConfig, bank_id: &str) -> Option<&'a SetupNode> {
    setup
        .bank
        .as_ref()
        .filter(|b| b.id == bank_id)
        .and_then(|b| b.node.as_ref())
}

fn consumer_missing(node: &SetupNode) -> String {
    format!(
        "Consumer {} not found: create it with dev/create_consumers.sh (or in the API Manager)",
        node.consumer_name
    )
}

/// The consumer_id of the Consumer named `name`, which differs on every
/// OBP host. `Ok(None)` when there is no such Consumer.
async fn find_consumer(state: &SetupState, token: &str, name: &str) -> Result<Option<String>, String> {
    let (status, body) = state
        .obp(
            Method::GET,
            "/obp/v6.0.0/management/consumers?limit=1000",
            Some(token),
            None,
        )
        .await?;
    if !status.is_success() {
        return Err(format!(
            "cannot list Consumers ({status}): {}",
            body["message"].as_str().unwrap_or("")
        ));
    }
    Ok(body["consumers"].as_array().and_then(|list| {
        list.iter()
            .filter(|c| c["app_name"].as_str() == Some(name))
            .find_map(|c| c["consumer_id"].as_str().map(|s| s.to_string()))
    }))
}

/// The checks for the node's Consumer: it exists, it is a Platform App, it
/// holds its Scopes at this bank, and it has access to the node's view on
/// each corridor account.
async fn node_items(state: &SetupState, token: &str, b: &str, node: &SetupNode) -> Vec<Value> {
    let mut items = Vec::new();
    let name = &node.consumer_name;
    let consumer = find_consumer(state, token, name).await;
    let consumer_id = match &consumer {
        Ok(Some(id)) => Some(id.clone()),
        _ => None,
    };
    let (status_str, detail) = match &consumer {
        Ok(Some(id)) => ("ok", format!("consumer_id {id}")),
        // No Apply: the page doesn't create Consumers.
        Ok(None) => ("error", consumer_missing(node)),
        Err(e) => ("error", e.clone()),
    };
    items.push(item(
        format!("consumer:{b}"),
        "node",
        format!("Consumer {name}"),
        status_str,
        detail,
        ("", "CanGetConsumers"),
    ));
    let needs_consumer = || ("error", format!("needs the Consumer {name} first"));

    // Marked as a Platform App, and whether it has declared its Scopes.
    let (status_str, detail) = match &consumer_id {
        None => needs_consumer(),
        Some(id) => match state
            .obp(Method::GET, "/obp/v7.0.0/management/platform-apps", Some(token), None)
            .await
        {
            Ok((status, body)) if status.is_success() => {
                let app = body["platform_apps"].as_array().and_then(|list| {
                    list.iter().find(|a| a["consumer_id"].as_str() == Some(id.as_str()))
                });
                match app {
                    Some(app) => (
                        "ok",
                        match app["state"].as_str().unwrap_or("") {
                            "not_declared" => "marked; the node declares its Scopes when it starts".to_string(),
                            "missing" => "marked; it has declared Scopes it does not hold".to_string(),
                            other => format!("marked, declaration {other}"),
                        },
                    ),
                    None => ("missing", String::new()),
                }
            }
            Ok((status, body)) => classify(status, &body, String::new()),
            Err(e) => ("error", e),
        },
    };
    items.push(item(
        format!("platformapp:{b}"),
        "node",
        format!("Platform App {}", node.label),
        status_str,
        detail,
        ("", "CanCreatePlatformApp"),
    ));

    // Its Scopes at this bank, read in one call.
    let held = match &consumer_id {
        None => None,
        Some(id) => Some(
            state
                .obp(
                    Method::GET,
                    &format!("/obp/v5.1.0/consumers/{id}/scopes"),
                    Some(token),
                    None,
                )
                .await,
        ),
    };
    for role in &node.scopes {
        let (status_str, detail) = match &held {
            None => needs_consumer(),
            Some(Ok((status, body))) if status.is_success() => {
                let has = body["list"].as_array().map_or(false, |list| {
                    list.iter().any(|s| {
                        s["role_name"].as_str() == Some(role.as_str())
                            && s["bank_id"].as_str() == Some(b)
                    })
                });
                if has { ("ok", String::new()) } else { ("missing", String::new()) }
            }
            Some(Ok((status, body))) => {
                let message = body["message"].as_str().unwrap_or("").to_string();
                if message.contains("OBP-20006") {
                    ("unverified", format!("cannot read the Consumer's Scopes; Apply is idempotent — {message}"))
                } else {
                    ("error", format!("{status}: {message}"))
                }
            }
            Some(Err(e)) => ("error", e.clone()),
        };
        items.push(item(
            format!("scope:{b}:{role}"),
            "node",
            format!("Scope {role} for {name} ({b})"),
            status_str,
            detail,
            (b, "CanCreateScopeAtOneBank"),
        ));
    }

    // Its access to the node's view on each corridor account. The list is
    // read through the admin's owner view, which they hold on accounts they
    // created.
    for a in &node.corridor_accounts {
        let view = &node.view_id;
        let (status_str, detail) = match &consumer_id {
            None => needs_consumer(),
            Some(id) => match state
                .obp(
                    Method::GET,
                    &format!("/obp/v7.0.0/banks/{b}/accounts/{a}/views/owner/consumer-account-access"),
                    Some(token),
                    None,
                )
                .await
            {
                Ok((status, body)) if status.is_success() => {
                    let granted = body["consumer_account_access"].as_array().map_or(false, |list| {
                        list.iter().any(|g| {
                            g["consumer_id"].as_str() == Some(id.as_str())
                                && g["view_id"].as_str() == Some(view.as_str())
                        })
                    });
                    if granted { ("ok", String::new()) } else { ("missing", String::new()) }
                }
                Ok((status, body)) => {
                    let message = body["message"].as_str().unwrap_or("").to_string();
                    if message.contains("OBP-30018") || message.contains("OBP-30001") {
                        ("missing", format!("account {b}/{a} not created yet"))
                    } else if message.contains("OBP-20017") || status == StatusCode::FORBIDDEN {
                        (
                            "unverified",
                            format!("cannot read the account's Consumer access (no owner view?); Apply is idempotent — {message}"),
                        )
                    } else {
                        ("error", format!("{status}: {message}"))
                    }
                }
                Err(e) => ("error", e),
            },
        };
        items.push(item(
            format!("nodeview:{b}/{a}"),
            "node",
            format!("View {view} on {b} / {a} for {name}"),
            status_str,
            detail,
            ("", "CanCreateCustomView"),
        ));
    }
    items
}

/// Give the node's Consumer access to its view on one corridor account, as
/// dev/setup_obp.sh does: the admin gives themself the ManageCustomViews
/// system view through owner (owner can't grant custom views), the custom
/// view is created with only can_add_transaction_request_to_any_account
/// (management endpoint, CanCreateCustomView), and the Consumer is given
/// access to it through ManageCustomViews. Each step is idempotent.
async fn grant_node_view(
    state: &SetupState,
    token: &str,
    me: &Me,
    bank_id: &str,
    account_id: &str,
    node: &SetupNode,
    consumer_id: &str,
) -> Result<(StatusCode, Value), String> {
    let base = format!("/obp/v5.1.0/banks/{bank_id}/accounts/{account_id}");
    let steps = [
        (
            format!("{base}/views/owner/account-access/grant"),
            json!({ "user_id": me.user_id, "view_id": "ManageCustomViews" }),
        ),
        (
            format!("/obp/v6.0.0/management/banks/{bank_id}/accounts/{account_id}/views"),
            json!({
                "name": node.view_id,
                "description": "The Bank Node creates OPEN_CORRIDOR_PROMISE Transaction Requests through this view",
                "metadata_view": node.view_id,
                "is_public": false,
                "which_alias_to_use": "",
                "hide_metadata_if_alias_used": false,
                "allowed_actions": ["can_add_transaction_request_to_any_account"],
            }),
        ),
        (
            format!("/obp/v7.0.0/banks/{bank_id}/accounts/{account_id}/views/ManageCustomViews/consumer-account-access"),
            json!({ "consumer_id": consumer_id, "view_id": node.view_id }),
        ),
    ];
    let mut last = (StatusCode::OK, json!({}));
    for (path, body) in steps {
        let (status, body) = state.obp(Method::POST, &path, Some(token), Some(&body)).await?;
        if !(status.is_success() || already_ok(&body)) {
            // The failing step's answer, verbatim.
            return Ok((status, body));
        }
        last = (status, body);
    }
    Ok(last)
}

async fn grant_role(
    state: &SetupState,
    token: &str,
    user_id: &str,
    bank_id: &str,
    role: &str,
) -> Result<(StatusCode, Value), String> {
    state
        .obp(
            Method::POST,
            &format!("/obp/v5.1.0/users/{user_id}/entitlements"),
            Some(token),
            Some(&json!({ "bank_id": bank_id, "role_name": role })),
        )
        .await
}

/// "Already exists" style refusals that make an apply a successful no-op.
fn already_ok(body: &Value) -> bool {
    let message = body["message"].as_str().unwrap_or("");
    [
        "OBP-30515",
        "OBP-30216",
        "OBP-30208",
        // A custom view, a Consumer's access to a view, a Platform App mark.
        "OBP-30266",
        "OBP-30627",
        "OBP-35045",
        "already exists",
        "EntitlementRequestAlreadyExists",
        "Entitlement Request already exists",
    ]
    .iter()
    .any(|code| message.contains(code))
}

#[derive(Deserialize)]
struct RequestEntitlementRequest {
    #[serde(default)]
    bank_id: String,
    role: String,
}

/// File an OBP entitlement request for the logged-in admin — the path for an
/// admin who lacks a role and cannot self-grant. Someone with granting
/// rights approves it in OBP (e.g. via the API Manager). A duplicate pending
/// request counts as success.
async fn request_entitlement(
    State(state): State<SetupState>,
    headers: HeaderMap,
    Json(req): Json<RequestEntitlementRequest>,
) -> Response {
    let token = match require_token(&state, &headers).await {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    match state
        .obp(
            Method::POST,
            "/obp/v5.1.0/entitlement-requests",
            Some(&token),
            Some(&json!({ "bank_id": req.bank_id, "role_name": req.role })),
        )
        .await
    {
        // OBP-API's status and body are relayed verbatim — no envelope. The UI
        // decides how to present refusals (a duplicate pending request is a
        // successful no-op there).
        Ok((status, body)) => (status, Json(body)).into_response(),
        Err(e) => error(
            StatusCode::BAD_GATEWAY,
            "OBP-BANK-NODE-UI-SETUP-APPLY-001",
            e,
        ),
    }
}

async fn apply(
    State(state): State<SetupState>,
    headers: HeaderMap,
    Json(req): Json<ApplyRequest>,
) -> Response {
    let token = match require_token(&state, &headers).await {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let me = match fetch_me(&state, &token).await {
        Ok(me) => me,
        Err(e) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "OBP-BANK-NODE-UI-SETUP-OBP-001",
                e,
            )
        }
    };
    let setup = &state.0.setup;

    // The action is re-derived from config by item id — the browser only ever
    // names an item, it never supplies a body.
    let result: Result<(StatusCode, Value), String> = match req.id.split_once(':') {
        Some(("scheme", name)) => match setup
            .routing_schemes
            .iter()
            .find(|s| s["scheme"].as_str() == Some(name))
        {
            Some(scheme) => {
                state
                    .obp(
                        Method::POST,
                        "/obp/v7.0.0/routing-schemes",
                        Some(&token),
                        Some(scheme),
                    )
                    .await
            }
            None => Err(format!("no routing scheme {name} in the setup config")),
        },
        Some(("bank", bank_id)) => match setup.bank.as_ref().filter(|b| b.id == bank_id) {
            Some(bank) => {
                state
                    .obp(
                        Method::POST,
                        "/obp/v5.1.0/banks",
                        Some(&token),
                        Some(&json!({
                            "id": bank.id,
                            "bank_code": bank.id,
                            "full_name": bank.full_name.clone().unwrap_or_else(|| bank.id.clone()),
                            "logo": "",
                            "website": "",
                            "bank_routings": [],
                        })),
                    )
                    .await
            }
            None => Err(format!("{bank_id} is not this app's bank")),
        },
        // Mark the own bank as an Open Corridor participant.
        Some(("participant", bank_id)) => match setup.bank.as_ref().filter(|b| b.id == bank_id) {
            // Only the bank this app sets up.
            Some(bank) => {
                state
                    .obp(
                        // Create Bank Attribute (defined in v4.0.0, called at v5.1.0).
                        Method::POST,
                        &format!("/obp/v5.1.0/banks/{}/attribute", bank.id),
                        Some(&token),
                        // An active BOOLEAN attribute set to true.
                        Some(&json!({
                            "name": PARTICIPANT_ATTRIBUTE,
                            "type": "BOOLEAN",
                            "value": "true",
                            "is_active": true,
                        })),
                    )
                    .await
            }
            // Any other bank is refused.
            None => Err(format!("{bank_id} is not this app's bank")),
        },
        Some(("account", rest)) => match rest.split_once('/') {
            Some((bank_id, account_id)) => {
                match setup
                    .bank
                    .as_ref()
                    .filter(|b| b.id == bank_id)
                    .and_then(|b| b.accounts.iter().find(|a| a.id == account_id))
                {
                    Some(account) => {
                        create_account(
                            &state,
                            &token,
                            &me,
                            bank_id,
                            Some(account_id),
                            &account.label,
                            &account.currency,
                            account.owner_username.as_deref(),
                            &account.routings,
                        )
                        .await
                    }
                    None => Err(format!("no account {rest} in the setup config")),
                }
            }
            None => Err(format!("malformed account id {rest}")),
        },
        Some(("fx", rest)) => {
            let parts: Vec<&str> = rest.split(':').collect();
            match parts.as_slice() {
                [bank_id, from, to] => {
                    match setup
                        .bank
                        .as_ref()
                        .filter(|b| b.id == *bank_id)
                        .and_then(|b| {
                            b.fx.iter()
                                .find(|f| f.from_currency == *from && f.to_currency == *to)
                        }) {
                        Some(fx) => {
                            state
                                .obp(
                                    Method::PUT,
                                    &format!("/obp/v5.1.0/banks/{bank_id}/fx"),
                                    Some(&token),
                                    Some(&json!({
                                        "bank_id": bank_id,
                                        "from_currency_code": fx.from_currency,
                                        "to_currency_code": fx.to_currency,
                                        "conversion_value": fx.rate,
                                        "inverse_conversion_value": fx.inverse_rate,
                                        "effective_date": format!(
                                            "{}",
                                            chrono::Utc::now().format("%Y-%m-%dT00:00:00Z")
                                        ),
                                    })),
                                )
                                .await
                        }
                        None => Err(format!("no FX rate {rest} in the setup config")),
                    }
                }
                _ => Err(format!("malformed fx id {rest}")),
            }
        }
        Some(("broker", bank_id)) => match setup
            .bank
            .as_ref()
            .filter(|b| b.id == bank_id)
            .and_then(|b| b.broker.as_ref())
        {
            Some(broker) => {
                state
                    .obp(
                        Method::PUT,
                        &format!("/obp/v7.0.0/banks/{bank_id}/amqp-broker"),
                        Some(&token),
                        Some(broker),
                    )
                    .await
            }
            None => Err(format!("no broker for bank {bank_id} in the setup config")),
        },
        Some(("grant", rest)) => {
            match rest
                .split_once('@')
                .and_then(|(user, rest)| rest.split_once(':').map(|(b, r)| (user, b, r)))
            {
                Some((username, bank_id, role)) => {
                    match setup.bank.as_ref().filter(|b| b.id == bank_id).and_then(|b| {
                        b.role_grants
                            .iter()
                            .find(|g| g.username == username && g.role == role)
                    }) {
                        Some(grant) => match resolve_user_id(&state, &token, &grant.username).await
                        {
                            Ok(user_id) => {
                                grant_role(&state, &token, &user_id, bank_id, &grant.role).await
                            }
                            Err(e) => Err(e),
                        },
                        None => Err(format!("no role grant {rest} in the setup config")),
                    }
                }
                None => Err(format!("malformed grant id {rest}")),
            }
        }
        Some(("consumer", _)) => Err(
            "this page does not create Consumers: the Consumer's secret belongs in the node's config. \
             Create it with dev/create_consumers.sh (or in the API Manager) and give the node its key and secret."
                .into(),
        ),
        Some(("platformapp", bank_id)) => match node_of(setup, bank_id) {
            Some(node) => match find_consumer(&state, &token, &node.consumer_name).await {
                Ok(Some(consumer_id)) => {
                    state
                        .obp(
                            Method::POST,
                            "/obp/v7.0.0/management/platform-apps",
                            Some(&token),
                            Some(&json!({ "consumer_id": consumer_id, "label": node.label })),
                        )
                        .await
                }
                Ok(None) => Err(consumer_missing(node)),
                Err(e) => Err(e),
            },
            None => Err(format!("no node for bank {bank_id} in the setup config")),
        },
        Some(("scope", rest)) => match rest.split_once(':') {
            Some((bank_id, role)) => match node_of(setup, bank_id)
                .filter(|n| n.scopes.iter().any(|r| r == role))
            {
                Some(node) => match find_consumer(&state, &token, &node.consumer_name).await {
                    Ok(Some(consumer_id)) => {
                        state
                            .obp(
                                Method::POST,
                                &format!("/obp/v7.0.0/consumers/{consumer_id}/scopes"),
                                Some(&token),
                                Some(&json!({ "bank_id": bank_id, "role_name": role })),
                            )
                            .await
                    }
                    Ok(None) => Err(consumer_missing(node)),
                    Err(e) => Err(e),
                },
                None => Err(format!("no Scope {rest} for the node in the setup config")),
            },
            None => Err(format!("malformed scope id {rest}")),
        },
        Some(("nodeview", rest)) => match rest.split_once('/') {
            Some((bank_id, account_id)) => match node_of(setup, bank_id)
                .filter(|n| n.corridor_accounts.iter().any(|a| a == account_id))
            {
                Some(node) => match find_consumer(&state, &token, &node.consumer_name).await {
                    Ok(Some(consumer_id)) => {
                        grant_node_view(&state, &token, &me, bank_id, account_id, node, &consumer_id).await
                    }
                    Ok(None) => Err(consumer_missing(node)),
                    Err(e) => Err(e),
                },
                None => Err(format!("no node view on {rest} in the setup config")),
            },
            None => Err(format!("malformed node view id {rest}")),
        },
        Some(("myrole", rest)) => match rest.split_once(':') {
            Some((bank_id, role))
                if required_admin_roles(setup)
                    .iter()
                    .any(|(b, r)| b == bank_id && r == role) =>
            {
                grant_role(&state, &token, &me.user_id, bank_id, role).await
            }
            _ => Err(format!("{rest} is not a role this setup config needs")),
        },
        _ => Err(format!("unknown item id {}", req.id)),
    };

    match result {
        // OBP-API's status and body are relayed verbatim — no envelope.
        Ok((status, body)) => {
            if !(status.is_success() || already_ok(&body)) {
                warn!(id = %req.id, %status, "setup apply refused by OBP-API");
            }
            (status, Json(body)).into_response()
        }
        Err(e) => error(
            StatusCode::BAD_GATEWAY,
            "OBP-BANK-NODE-UI-SETUP-APPLY-001",
            e,
        ),
    }
}

// ---------------------------------------------------------------------------
// Test accounts

#[derive(Deserialize)]
struct TestAccountRequest {
    bank_id: String,
    #[serde(default)]
    label: String,
    currency: String,
    #[serde(default)]
    owner_username: Option<String>,
    /// Optional single routing pair (e.g. IBAN + address); OBP-family schemes
    /// are implicit and refused by OBP-API.
    #[serde(default)]
    routing_scheme: Option<String>,
    #[serde(default)]
    routing_address: Option<String>,
}

/// Free-form test-account creation — for seeding demo customer accounts
/// beyond the declared corridor accounts. OBP-API generates the account_id;
/// the response carries it.
async fn test_account(
    State(state): State<SetupState>,
    headers: HeaderMap,
    Json(req): Json<TestAccountRequest>,
) -> Response {
    let token = match require_token(&state, &headers).await {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let me = match fetch_me(&state, &token).await {
        Ok(me) => me,
        Err(e) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "OBP-BANK-NODE-UI-SETUP-OBP-001",
                e,
            )
        }
    };
    let routings: Vec<SetupRouting> = match (&req.routing_scheme, &req.routing_address) {
        (Some(scheme), Some(address)) if !scheme.trim().is_empty() && !address.trim().is_empty() => {
            vec![SetupRouting {
                scheme: scheme.trim().to_string(),
                address: address.trim().to_string(),
            }]
        }
        _ => Vec::new(),
    };
    match create_account(
        &state,
        &token,
        &me,
        &req.bank_id,
        None,
        &req.label,
        &req.currency,
        req.owner_username.as_deref(),
        &routings,
    )
    .await
    {
        // OBP-API's status and body are relayed verbatim — no envelope.
        Ok((status, body)) => (status, Json(body)).into_response(),
        Err(e) => error(
            StatusCode::BAD_GATEWAY,
            "OBP-BANK-NODE-UI-SETUP-APPLY-001",
            e,
        ),
    }
}

fn error(status: StatusCode, code: &str, message: String) -> Response {
    (
        status,
        Json(json!({ "error_code": code, "message": message })),
    )
        .into_response()
}
