// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! The `lapin` transport shell for Interface C.
//!
//! Connects to the bank's RabbitMQ vhost, consumes `obp_bank_node_queue`, hands each
//! delivery to the [`Router`], and publishes the reply envelope to the AMQP
//! `replyTo` queue (correlated by `correlationId`). All message *logic* lives in
//! the router; this file is just connect → consume → reply → ack, plus the
//! supervisor that reconnects with backoff — a node whose consumer stays dead
//! is deaf to settlement instructions and credit notifications while its HTTP
//! side looks healthy (observed 2026-08-10).
//!
//! The consume path runs against a real broker only, so it has no unit tests —
//! the router it drives is exhaustively tested instead.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use futures_util::StreamExt;
use lapin::options::{
    BasicAckOptions, BasicConsumeOptions, BasicPublishOptions, QueueDeclareOptions,
};
use lapin::types::FieldTable;
use lapin::{BasicProperties, Connection, ConnectionProperties};
use tracing::{error, info, warn};

use super::Router;

pub struct ConsumerConfig {
    /// Full AMQP URI including the per-bank vhost, e.g.
    /// `amqp://user:pass@host:5672/%2fbank.ke.01.kcs`.
    pub uri: String,
    pub queue: String,
    pub consumer_tag: String,
}

/// The consumer's connection state, shared with `/health` so a deaf node is
/// visible instead of silently green.
#[derive(Clone)]
pub struct ConsumerStatus(Arc<Mutex<StatusInner>>);

struct StatusInner {
    state: &'static str,
    detail: Option<String>,
}

impl ConsumerStatus {
    /// Initial state before the first connect attempt.
    pub fn new() -> Self {
        ConsumerStatus(Arc::new(Mutex::new(StatusInner {
            state: "connecting",
            detail: None,
        })))
    }

    /// `rabbitmq.enabled=false` — no consumer will ever run.
    pub fn set_disabled(&self) {
        self.set("disabled", None);
    }

    fn set(&self, state: &'static str, detail: Option<String>) {
        let mut inner = self.0.lock().unwrap();
        inner.state = state;
        inner.detail = detail;
    }

    fn is_connected(&self) -> bool {
        self.0.lock().unwrap().state == "connected"
    }

    /// `(state, detail)` for the health body: `connected` / `connecting` /
    /// `reconnecting` (detail = last error) / `disabled`.
    pub fn snapshot(&self) -> (&'static str, Option<String>) {
        let inner = self.0.lock().unwrap();
        (inner.state, inner.detail.clone())
    }
}

/// Reconnect backoff: 1s doubling to a 30s cap.
const BACKOFF_BASE: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

fn next_backoff(current: Duration) -> Duration {
    (current * 2).min(BACKOFF_MAX)
}

/// Run the consumer forever, reconnecting with backoff whenever the connection
/// fails or the broker ends the stream. The backoff resets after any session
/// that actually reached the consuming state, so a stable broker that bounces
/// once is retried quickly while a dead one is not hammered.
pub async fn run_supervised(config: ConsumerConfig, router: Arc<Router>, status: ConsumerStatus) {
    let mut backoff = BACKOFF_BASE;
    loop {
        let outcome = run(&config, Arc::clone(&router), &status).await;
        let had_connected = status.is_connected();
        let detail = match outcome {
            Ok(()) => "consumer stream ended".to_string(),
            Err(e) => format!("{e:#}"),
        };
        if had_connected {
            backoff = BACKOFF_BASE;
        }
        error!(error = %detail, retry_in = ?backoff, "Interface C consumer down; reconnecting");
        status.set("reconnecting", Some(detail));
        tokio::time::sleep(backoff).await;
        backoff = next_backoff(backoff);
    }
}

/// Connect and consume until a fatal connection error or the broker closes the
/// stream; `run_supervised` restarts it.
async fn run(
    config: &ConsumerConfig,
    router: Arc<Router>,
    status: &ConsumerStatus,
) -> anyhow::Result<()> {
    // Drive lapin on the existing tokio runtime rather than its default executor.
    let props = ConnectionProperties::default()
        .with_executor(tokio_executor_trait::Tokio::current())
        .with_reactor(tokio_reactor_trait::Tokio);

    // An amqps:// URI connects over TLS, which must use aws-lc-rs with its post-quantum key exchange.
    crate::tls::install_crypto_provider();
    let conn = Connection::connect(&config.uri, props)
        .await
        .with_context(|| format!("connecting to RabbitMQ ({})", redact(&config.uri)))?;
    let channel = conn
        .create_channel()
        .await
        .context("creating AMQP channel")?;

    // Queue args MUST match OBP-API's publisher declare exactly (durable +
    // x-message-ttl 60000): AMQP treats inequivalent args as PRECONDITION_FAILED,
    // and whichever side reaches a fresh vhost first wins the declare. The TTL
    // is the RPC-expiry convention — an undelivered instruction goes stale in
    // 60s and OBP-API's outbox relay redelivers it anyway.
    let mut queue_args = FieldTable::default();
    queue_args.insert("x-message-ttl".into(), lapin::types::AMQPValue::LongInt(60_000));
    channel
        .queue_declare(
            &config.queue,
            QueueDeclareOptions {
                durable: true,
                ..Default::default()
            },
            queue_args,
        )
        .await
        .with_context(|| format!("declaring queue {}", config.queue))?;

    let mut consumer = channel
        .basic_consume(
            &config.queue,
            &config.consumer_tag,
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await
        .with_context(|| format!("consuming from {}", config.queue))?;

    info!(queue = %config.queue, "Interface C consumer started");
    status.set("connected", None);

    while let Some(delivery) = consumer.next().await {
        let delivery = match delivery {
            Ok(d) => d,
            Err(e) => {
                error!(error = %e, "Interface C: delivery error");
                continue;
            }
        };

        let message_id = str_prop(delivery.properties.message_id());
        let correlation_id = str_prop(delivery.properties.correlation_id());
        let reply_to = delivery
            .properties
            .reply_to()
            .as_ref()
            .map(|s| s.as_str().to_string());

        let reply = router
            .handle(&message_id, &correlation_id, &delivery.data)
            .await;

        match &reply_to {
            Some(reply_to) => match serde_json::to_vec(&reply) {
                Ok(bytes) => {
                    let rprops = BasicProperties::default()
                        .with_correlation_id(correlation_id.clone().into());
                    if let Err(e) = channel
                        .basic_publish("", reply_to, BasicPublishOptions::default(), &bytes, rprops)
                        .await
                    {
                        error!(error = %e, %reply_to, "Interface C: failed to publish reply");
                    }
                }
                Err(e) => error!(error = %e, "Interface C: failed to serialize reply"),
            },
            None => warn!(%message_id, "Interface C: message had no replyTo; not replying"),
        }

        if let Err(e) = delivery.ack(BasicAckOptions::default()).await {
            error!(error = %e, "Interface C: failed to ack delivery");
        }
    }

    warn!("Interface C consumer stream ended");
    Ok(())
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn backoff_doubles_to_the_cap() {
        let mut b = BACKOFF_BASE;
        let mut seen = Vec::new();
        for _ in 0..7 {
            seen.push(b.as_secs());
            b = next_backoff(b);
        }
        assert_eq!(seen, vec![1, 2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn status_transitions_and_snapshots() {
        let s = ConsumerStatus::new();
        assert_eq!(s.snapshot(), ("connecting", None));
        s.set("connected", None);
        assert!(s.is_connected());
        s.set("reconnecting", Some("boom".into()));
        assert_eq!(s.snapshot(), ("reconnecting", Some("boom".into())));
        let d = ConsumerStatus::new();
        d.set_disabled();
        assert_eq!(d.snapshot().0, "disabled");
    }
}

fn str_prop(prop: &Option<lapin::types::ShortString>) -> String {
    prop.as_ref()
        .map(|s| s.as_str().to_string())
        .unwrap_or_default()
}

/// Hide credentials in a logged AMQP URI: `amqp://user:pass@host` → `amqp://***@host`.
fn redact(uri: &str) -> String {
    match (uri.find("://"), uri.rfind('@')) {
        (Some(scheme_end), Some(at)) if at > scheme_end + 3 => {
            format!("{}://***@{}", &uri[..scheme_end], &uri[at + 1..])
        }
        _ => uri.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn redact_hides_credentials() {
        assert_eq!(
            redact("amqp://guest:secret@localhost:5672/%2fbank.x"),
            "amqp://***@localhost:5672/%2fbank.x"
        );
        // No credentials → unchanged.
        assert_eq!(
            redact("amqp://localhost:5672/%2f"),
            "amqp://localhost:5672/%2f"
        );
    }
}
