// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Minimal Ogmios JSON-RPC client over WebSocket.
//!
//! Two connection styles:
//!
//! - [`OgmiosClient`] opens a fresh WebSocket per call. Fine for read-only
//!   queries and infrequent submissions, and self-healing by construction.
//! - [`OgmiosSession`] holds one WebSocket open for *stateful* protocols —
//!   chain-sync (`findIntersection` / `nextBlock`) keeps its cursor per
//!   connection, so those calls must share a session. Used by the
//!   [`ChainFollower`](super::follower::ChainFollower); requests are
//!   sequential (one in flight), which is all chain-sync needs.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tracing::{debug, warn};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Error)]
pub enum OgmiosError {
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("transport: {0}")]
    Transport(String),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("timeout after {0:?}")]
    Timeout(Duration),
    /// A JSON-RPC error from Ogmios. `data` is the server's `error.data`
    /// as compact JSON, cut to [`RPC_DATA_MAX_BYTES`]: for a refused
    /// transaction submission that is where the ledger's reason lives
    /// (e.g. "All inputs are spent", or the under-funded outputs).
    #[error("rpc error {code}: {message}{}", rpc_data_suffix(data))]
    Rpc {
        code: i64,
        message: String,
        data: Option<String>,
    },
}

/// Most of an Ogmios `error.data` is kept; a long one (a UTxO listing) is cut
/// so an error message stays readable in logs and status rows.
pub const RPC_DATA_MAX_BYTES: usize = 600;

fn rpc_data_suffix(data: &Option<String>) -> String {
    match data {
        Some(d) => format!(" | data: {d}"),
        None => String::new(),
    }
}

/// Map an Ogmios failure onto the backend error classes: a JSON-RPC error is
/// the node's verdict on the request (rejected); everything else is the
/// connection (transport).
pub(crate) fn map_ogmios(e: OgmiosError) -> crate::BlockchainError {
    match e {
        OgmiosError::Rpc { .. } => crate::BlockchainError::Rejected(e.to_string()),
        other => crate::BlockchainError::Transport(other.to_string()),
    }
}

pub type Result<T> = std::result::Result<T, OgmiosError>;

#[derive(Debug, Clone)]
pub struct OgmiosClient {
    url: String,
    /// Per-call deadline. UTxO-by-address queries scan cardano-node's entire
    /// UTxO set and routinely take ~30-60s on public testnets, so callers that
    /// build transactions should raise this well above the 15s default.
    call_timeout: Duration,
}

impl OgmiosClient {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            call_timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_timeout(url: impl Into<String>, call_timeout: Duration) -> Self {
        Self {
            url: url.into(),
            call_timeout,
        }
    }

    /// Fire a single JSON-RPC call and return the `result` value.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let req = JsonRpcRequest {
            jsonrpc: "2.0",
            method,
            params,
            id: "1",
        };
        let payload = serde_json::to_string(&req)
            .map_err(|e| OgmiosError::Protocol(format!("request encode: {e}")))?;
        debug!(url = %self.url, method, "ogmios call");

        let fut = async {
            let (mut ws, _) = tokio_tungstenite::connect_async(&self.url)
                .await
                .map_err(|e| OgmiosError::Connect(e.to_string()))?;
            ws.send(Message::Text(payload))
                .await
                .map_err(|e| OgmiosError::Transport(e.to_string()))?;
            while let Some(msg) = ws.next().await {
                let msg = msg.map_err(|e| OgmiosError::Transport(e.to_string()))?;
                match msg {
                    Message::Text(text) => {
                        let _ = ws.send(Message::Close(None)).await;
                        return parse_response(&text);
                    }
                    Message::Binary(_) | Message::Ping(_) | Message::Pong(_) => continue,
                    Message::Close(_) => {
                        return Err(OgmiosError::Protocol(
                            "server closed before response".into(),
                        ));
                    }
                    Message::Frame(_) => continue,
                }
            }
            Err(OgmiosError::Protocol("stream ended without response".into()))
        };

        timeout(self.call_timeout, fut)
            .await
            .map_err(|_| OgmiosError::Timeout(self.call_timeout))?
    }

    /// `queryNetwork/tip` — current chain tip.
    pub async fn tip(&self) -> Result<ChainPoint> {
        let v = self.call("queryNetwork/tip", Value::Object(Default::default())).await?;
        serde_json::from_value(v).map_err(|e| OgmiosError::Protocol(format!("tip decode: {e}")))
    }

    /// `queryLedgerState/utxo` filtered by a single address. Returns the raw
    /// UTxO array; downstream code interprets entries.
    pub async fn utxos_at(&self, address: &str) -> Result<Vec<Value>> {
        let params = serde_json::json!({ "addresses": [address] });
        let v = self.call("queryLedgerState/utxo", params).await?;
        match v {
            Value::Array(arr) => Ok(arr),
            other => Err(OgmiosError::Protocol(format!(
                "utxo: expected array, got {}",
                short_kind(&other)
            ))),
        }
    }

    /// `queryLedgerState/protocolParameters` — raw JSON, decoded by callers.
    pub async fn protocol_parameters(&self) -> Result<Value> {
        self.call(
            "queryLedgerState/protocolParameters",
            Value::Object(Default::default()),
        )
        .await
    }

    /// `submitTransaction` — submit a CBOR-encoded signed tx. Returns the
    /// transaction id reported by the node.
    pub async fn submit_transaction(&self, cbor_hex: &str) -> Result<String> {
        let params = serde_json::json!({ "transaction": { "cbor": cbor_hex } });
        let v = self.call("submitTransaction", params).await?;
        v.get("transaction")
            .and_then(|t| t.get("id"))
            .and_then(|id| id.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| {
                warn!(?v, "unexpected submitTransaction response shape");
                OgmiosError::Protocol("submitTransaction: missing transaction.id".into())
            })
    }
}

/// A held WebSocket session. Required for chain-sync, whose cursor is
/// per-connection; a dropped session loses the cursor and must re-intersect.
pub struct OgmiosSession {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    url: String,
}

impl OgmiosSession {
    pub async fn connect(url: &str) -> Result<Self> {
        let (ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|e| OgmiosError::Connect(e.to_string()))?;
        Ok(Self { ws, url: url.to_string() })
    }

    /// Send one JSON-RPC request on the held connection and await its
    /// response. `wait` bounds the response wait — chain-sync's `nextBlock`
    /// blocks server-side until a block arrives, so callers pass a timeout
    /// matched to expected block cadence, not the query default.
    pub async fn request(&mut self, method: &str, params: Value, wait: Duration) -> Result<Value> {
        let req = JsonRpcRequest {
            jsonrpc: "2.0",
            method,
            params,
            id: "1",
        };
        let payload = serde_json::to_string(&req)
            .map_err(|e| OgmiosError::Protocol(format!("request encode: {e}")))?;
        debug!(url = %self.url, method, "ogmios session request");

        let fut = async {
            self.ws
                .send(Message::Text(payload))
                .await
                .map_err(|e| OgmiosError::Transport(e.to_string()))?;
            while let Some(msg) = self.ws.next().await {
                let msg = msg.map_err(|e| OgmiosError::Transport(e.to_string()))?;
                match msg {
                    Message::Text(text) => return parse_response(&text),
                    Message::Binary(_) | Message::Ping(_) | Message::Pong(_) => continue,
                    Message::Close(_) => {
                        return Err(OgmiosError::Protocol(
                            "server closed before response".into(),
                        ));
                    }
                    Message::Frame(_) => continue,
                }
            }
            Err(OgmiosError::Protocol("stream ended without response".into()))
        };

        timeout(wait, fut).await.map_err(|_| OgmiosError::Timeout(wait))?
    }
}

#[derive(Serialize)]
struct JsonRpcRequest<'a> {
    jsonrpc: &'static str,
    method: &'a str,
    params: Value,
    id: &'static str,
}

#[derive(Deserialize)]
struct JsonRpcEnvelope {
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<JsonRpcErrorBody>,
}

#[derive(Deserialize)]
struct JsonRpcErrorBody {
    code: i64,
    message: String,
    #[serde(default)]
    data: Option<Value>,
}

fn parse_response(text: &str) -> Result<Value> {
    // Decode the JSON-RPC envelope.
    let env: JsonRpcEnvelope = match serde_json::from_str(text) {
        // The usual case.
        Ok(env) => env,
        // Any transaction's metadata can nest deeper than serde_json's limit of 128 levels (some preprod ones do), and the whole block would be refused, again on every reconnect. Read it again with the too-deep values left out.
        Err(e) if e.to_string().contains("recursion limit") => serde_json::from_str(&cap_depth(text, MAX_JSON_DEPTH))
            // Say what went wrong if even that fails.
            .map_err(|e| OgmiosError::Protocol(format!("response decode: {e}")))?,
        // Anything else is a real decoding problem.
        Err(e) => return Err(OgmiosError::Protocol(format!("response decode: {e}"))),
    };
    if let Some(err) = env.error {
        let data = err.data.as_ref().map(|d| {
            let compact = d.to_string();
            if compact.len() <= RPC_DATA_MAX_BYTES {
                compact
            } else {
                let end = compact
                    .char_indices()
                    .map(|(i, _)| i)
                    .take_while(|&i| i <= RPC_DATA_MAX_BYTES)
                    .last()
                    .unwrap_or(0);
                format!("{}…", &compact[..end])
            }
        });
        return Err(OgmiosError::Rpc {
            code: err.code,
            message: err.message,
            data,
        });
    }
    env.result
        .ok_or_else(|| OgmiosError::Protocol("response had neither result nor error".into()))
}

/// How deep a value in an Ogmios response may nest before [`cap_depth`] replaces it with null. Open Corridor records are a few levels deep inside the envelope; this leaves room for any metadata a reader could want, below serde_json's own limit of 128.
const MAX_JSON_DEPTH: usize = 100;

// Replace every array or object nested deeper than `max_depth` with null, in one pass over the text and without recursion, so no depth of nesting can overflow the stack.
fn cap_depth(text: &str, max_depth: usize) -> String {
    // The text with the deep values left out.
    let mut capped = String::with_capacity(text.len());
    // How deep the scan is now.
    let mut depth = 0usize;
    // Whether the scan is inside a string, where brackets are only text.
    let mut in_string = false;
    // Whether the last character in a string was a backslash.
    let mut escaped = false;
    // The depth of the too-deep value being left out, if any.
    let mut skipping_from: Option<usize> = None;
    // Each character once.
    for character in text.chars() {
        // Inside a string: copy it unless it is being left out, and watch for its end.
        if in_string {
            // Copy it if this part is kept.
            if skipping_from.is_none() {
                // Kept.
                capped.push(character);
            }
            // A backslash escapes the next character; an unescaped quote ends the string.
            if escaped { escaped = false } else if character == '\\' { escaped = true } else if character == '"' { in_string = false }
            // Next character.
            continue;
        }
        // Outside strings, brackets change the depth.
        match character {
            // A string starts.
            '"' => {
                // Brackets inside it do not count.
                in_string = true;
                // Copy the quote if this part is kept.
                if skipping_from.is_none() {
                    // Kept.
                    capped.push(character);
                }
            }
            // An array or object opens.
            '[' | '{' => {
                // One level deeper.
                depth += 1;
                // Already leaving out a deeper value: carry on leaving out.
                if skipping_from.is_some() {
                    // Nothing to copy.
                } else if depth > max_depth {
                    // Too deep: leave this value out, and put null in its place.
                    skipping_from = Some(depth);
                    // The placeholder.
                    capped.push_str("null");
                } else {
                    // Kept.
                    capped.push(character);
                }
            }
            // An array or object closes.
            ']' | '}' => {
                // The value being left out ends here.
                if skipping_from == Some(depth) {
                    // Copy again from the next character.
                    skipping_from = None;
                } else if skipping_from.is_none() {
                    // Kept.
                    capped.push(character);
                }
                // One level up.
                depth = depth.saturating_sub(1);
            }
            // Anything else is copied if this part is kept.
            _ => {
                // Copy it if kept.
                if skipping_from.is_none() {
                    // Kept.
                    capped.push(character);
                }
            }
        }
    }
    // The capped text.
    capped
}

fn short_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// A Cardano chain point: slot + block hash + block height.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ChainPoint {
    pub slot: u64,
    pub id: String,
    #[serde(default)]
    pub height: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // A block with a transaction nested far deeper than serde_json's limit is still read, with the deep part left out and the rest kept.
    #[test]
    fn parse_deeply_nested_response() {
        // 20,000 levels of nested arrays, deeper than any 16 KB transaction can carry, with brackets inside a string next to them.
        let deep = format!("{}{}", "[".repeat(20_000), "]".repeat(20_000));
        // A response holding the deep value and an ordinary one.
        let text = format!(r#"{{"jsonrpc":"2.0","result":{{"deep":{deep},"label":"a [ {{ string","kept":{{"schema":"obp.promise.v1"}}}}}}"#);
        // It decodes.
        let result = parse_response(&text).expect("a deep block is still read");
        // The ordinary value is kept, string and all.
        assert_eq!(result["kept"]["schema"], "obp.promise.v1");
        // The string with brackets in it is kept as it was.
        assert_eq!(result["label"], "a [ { string");
        // The deep value is cut off at the limit with null.
        let mut value = &result["deep"];
        // Walk down until the placeholder.
        let mut levels = 0;
        // Each level is a one-element array.
        while let Some(inner) = value.get(0) {
            // One level further down.
            value = inner;
            // Count it.
            levels += 1;
        }
        // The innermost kept array holds null, within the depth limit.
        assert!(value.is_null());
        // And the cut came before the limit.
        assert!(levels < MAX_JSON_DEPTH);
    }

    // Text with no deep values is left exactly as it was.
    #[test]
    fn cap_depth_leaves_shallow_text_alone() {
        // A response with escaped quotes and brackets in strings.
        let text = r#"{"a":[1,{"b":"x \" ] }"}],"c":null}"#;
        // Unchanged.
        assert_eq!(cap_depth(text, MAX_JSON_DEPTH), text);
    }

    #[test]
    fn parse_success_response() {
        let text = r#"{"jsonrpc":"2.0","method":"queryNetwork/tip","result":{"slot":12,"id":"abc","height":3},"id":"1"}"#;
        let v = parse_response(text).expect("ok");
        assert_eq!(v["slot"], 12);
        assert_eq!(v["id"], "abc");
    }

    #[test]
    fn parse_error_response() {
        let text = r#"{"jsonrpc":"2.0","error":{"code":-32602,"message":"bad params"},"id":"1"}"#;
        match parse_response(text) {
            Err(OgmiosError::Rpc { code, message, data }) => {
                assert_eq!(code, -32602);
                assert_eq!(message, "bad params");
                assert_eq!(data, None);
            }
            other => panic!("expected Rpc error, got {other:?}"),
        }
    }

    #[test]
    fn parse_error_response_keeps_data() {
        // The shape cardano-node gives for a resubmitted transaction: the
        // reason is only in `data`.
        let text = r#"{"jsonrpc":"2.0","method":"submitTransaction","error":{"code":3997,"message":"The transaction couldn't be added to the mempool. A justification is given as 'data.error'.","data":{"error":"All inputs are spent. Transaction has probably already been included"}},"id":"1"}"#;
        let err = parse_response(text).unwrap_err();
        match &err {
            OgmiosError::Rpc { code, data, .. } => {
                assert_eq!(*code, 3997);
                assert_eq!(
                    data.as_deref(),
                    Some(r#"{"error":"All inputs are spent. Transaction has probably already been included"}"#)
                );
            }
            other => panic!("expected Rpc error, got {other:?}"),
        }
        let shown = err.to_string();
        assert!(shown.contains("rpc error 3997"), "{shown}");
        assert!(shown.contains("All inputs are spent"), "{shown}");
    }

    #[test]
    fn parse_error_response_truncates_long_data() {
        let outputs: Vec<String> = (0..60)
            .map(|i| format!(r#"{{"output":{{"address":"addr_test1_{i:040}","value":{{"ada":{{"lovelace":1}}}}}},"minimumRequiredValue":{{"ada":{{"lovelace":969750}}}}}}"#))
            .collect();
        let text = format!(
            r#"{{"jsonrpc":"2.0","error":{{"code":3125,"message":"Some outputs have an insufficient amount of Ada attached to them.","data":{{"insufficientlyFundedOutputs":[{}]}}}},"id":"1"}}"#,
            outputs.join(",")
        );
        match parse_response(&text) {
            Err(OgmiosError::Rpc { data: Some(data), .. }) => {
                assert!(data.ends_with('…'), "long data is cut: {data}");
                assert!(data.len() <= RPC_DATA_MAX_BYTES + '…'.len_utf8());
                assert!(data.starts_with(r#"{"insufficientlyFundedOutputs""#));
            }
            other => panic!("expected Rpc error with data, got {other:?}"),
        }
    }

    #[test]
    fn parse_neither_result_nor_error() {
        let text = r#"{"jsonrpc":"2.0","id":"1"}"#;
        match parse_response(text) {
            Err(OgmiosError::Protocol(_)) => (),
            other => panic!("expected Protocol error, got {other:?}"),
        }
    }
}
