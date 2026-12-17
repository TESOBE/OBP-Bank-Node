// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Interface C — inbound message channel from OBP-API over RabbitMQ (AMQP).
//!
//! OBP-API is the initiator here: it publishes `obp_credit_notification`,
//! `obp_settlement_instruction`, `obp_netting_snapshot`, and `obp_status_update`
//! to the bank's `obp_bank_node_queue` (on the bank's own vhost), and the Bank Node
//! consumes them, acts, and replies with an OBP inbound-envelope on `replyTo`.
//!
//! - [`types`] — the envelope + message bodies (and the salt-carrying fields on
//!   the credit notification).
//! - [`router`] — transport-free dispatch + handlers (unit-testable).
//! - [`consumer`] — the `lapin` shell that connects, consumes, and replies.

pub mod consumer;
pub mod router;
#[cfg(test)]
mod transport_tests;
pub mod types;

pub use router::Router;
