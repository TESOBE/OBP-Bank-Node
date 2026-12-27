// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Durable settlement state — idempotency and finality tracking.
//!
//! Interface C settlement instructions are redelivered by design (OBP-API
//! publishes them from a transactional outbox), so the node must never treat
//! delivery as "settle exactly once". This store makes the settle path
//! idempotent and gives finality a durable home:
//!
//! - **Claim before pay.** The handler inserts a row keyed by
//!   `idempotency_key` *before* calling the settlement backend. A redelivered
//!   or concurrent instruction finds the row and gets the recorded state back
//!   instead of a second payment. A row stuck in `SETTLING` (crash mid-settle)
//!   is ambiguous — it is surfaced, never automatically retried, because the
//!   transfer may already be on chain.
//! - **Submitted is not final.** A settlement is `SUBMITTED` at broadcast and
//!   only becomes `FINAL` once the chain-sync follower has reported the
//!   configured confirmation depth (see `finality.rs`). OBP-API polls by
//!   redelivering the instruction; the reply carries the current status.
//! - **Errors record retryability.** A rejection that provably never reached
//!   the chain (`BlockchainError::Rejected`) is retryable on redelivery;
//!   transport/internal errors are ambiguous and stick until reconciled.

use std::path::Path;

use chrono::Utc;

use obp_blockchain::cardano::follower::{FollowerSnapshot, StoredPayment, StoredPoint, StoredRecord};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;

use crate::outbox::OutboxError;

/// Row lifecycle values. Plain strings in SQLite; constants here so handler,
/// watcher, and tests cannot drift.
pub mod status {
    /// Claimed; the settlement backend call is (or was) in flight. A row that
    /// stays here across a restart is ambiguous — reconcile before retrying.
    pub const SETTLING: &str = "SETTLING";
    /// Broadcast to the chain; awaiting confirmation depth.
    pub const SUBMITTED: &str = "SUBMITTED";
    /// Confirmation depth reached the configured finality threshold.
    pub const FINAL: &str = "FINAL";
    /// The attempt failed; `retryable` says whether redelivery may try again.
    pub const ERROR: &str = "ERROR";
}

// Some columns (`snapshot_id`, `currency`, `creditor_address`, `updated_at`)
// are persisted for audit/reconciliation and not yet read by code.
#[allow(dead_code)]
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SettlementRow {
    pub idempotency_key: String,
    /// The OBP host the settlement is on. Empty on rows written before the node could be on several OBP hosts.
    pub obp_host: String,
    /// This node's bank on that OBP host: the debtor, which pays. Empty on rows written before.
    pub bank_id: String,
    pub settlement_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub currency: String,
    /// u128 minor units as text (SQLite has no u128).
    pub net_amount_minor: String,
    pub creditor_address: String,
    pub status: String,
    pub tx_id: Option<String>,
    pub blockchain: Option<String>,
    pub asset: Option<String>,
    pub asset_amount: Option<String>,
    /// The settle-time FX quote the transfer was sized with: minor units of
    /// `currency` per whole `asset` (u128 as text), the source label, and the
    /// quote timestamp. NULL on rows predating the columns or when the rail
    /// needed no conversion.
    pub fx_minor_per_whole_asset: Option<String>,
    pub fx_source: Option<String>,
    pub fx_as_of: Option<String>,
    /// Last confirmation depth observed by the finality watcher.
    pub last_depth: i64,
    pub error_reason: Option<String>,
    pub retryable: bool,
    pub created_at: String,
    pub updated_at: String,
    pub finalized_at: Option<String>,
    /// The on-chain Settlement Reference record (obp_blockchain::SettlementRecord),
    /// written once the settlement is FINAL: its salt and `settled_at` are kept
    /// so the commitment can be rebuilt from this row and the outbox; the tx id
    /// arrives when the write succeeds, which may be later.
    pub record_salt: Option<String>,
    pub record_settled_at: Option<String>,
    pub record_tx_id: Option<String>,
    pub record_blockchain: Option<String>,
    /// `PLATFORM_FEE` for fee-sweep settlements; NULL = corridor settlement.
    pub purpose: Option<String>,
}

/// Fields captured at claim time (from the inbound instruction).
pub struct NewClaim<'a> {
    pub idempotency_key: &'a str,
    /// The OBP host the settlement is on.
    pub obp_host: &'a str,
    /// This node's bank on that OBP host.
    pub bank_id: &'a str,
    pub settlement_id: Option<&'a str>,
    pub snapshot_id: Option<&'a str>,
    pub currency: &'a str,
    pub net_amount_minor: u128,
    pub creditor_address: &'a str,
    pub purpose: Option<&'a str>,
}

/// Result of a claim attempt.
pub enum Claim {
    /// We inserted the row — this delivery owns the settlement attempt.
    Claimed,
    /// A row already exists — return its state instead of paying again.
    /// (Boxed: the row dwarfs the empty variant, per clippy.)
    Existing(Box<SettlementRow>),
}

#[derive(Clone)]
pub struct SettlementStore {
    pool: SqlitePool,
}

impl SettlementStore {
    /// Whether the database answers, for the root `/status` page.
    pub async fn ping(&self) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT 1").execute(&self.pool).await.map(|_| ())
    }

    pub async fn connect(path: &Path) -> Result<Self, OutboxError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                // Make the folder without blocking the async runtime
                tokio::fs::create_dir_all(parent).await.map_err(|source| OutboxError::Dir {
                    path: parent.display().to_string(),
                    source,
                })?;
            }
        }
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await?;
        Self::init_schema(&pool).await?;
        Ok(Self { pool })
    }

    #[cfg(test)]
    pub async fn connect_in_memory() -> Result<Self, OutboxError> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;
        Self::init_schema(&pool).await?;
        Ok(Self { pool })
    }

    async fn init_schema(pool: &SqlitePool) -> Result<(), OutboxError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS settlements (
                idempotency_key   TEXT PRIMARY KEY,
                obp_host          TEXT NOT NULL DEFAULT '',
                bank_id           TEXT NOT NULL DEFAULT '',
                settlement_id     TEXT,
                snapshot_id       TEXT,
                currency          TEXT NOT NULL,
                net_amount_minor  TEXT NOT NULL,
                creditor_address  TEXT NOT NULL,
                status            TEXT NOT NULL,
                tx_id             TEXT,
                blockchain        TEXT,
                asset             TEXT,
                asset_amount      TEXT,
                fx_minor_per_whole_asset TEXT,
                fx_source         TEXT,
                fx_as_of          TEXT,
                last_depth        INTEGER NOT NULL DEFAULT 0,
                error_reason      TEXT,
                retryable         INTEGER NOT NULL DEFAULT 0,
                created_at        TEXT NOT NULL,
                updated_at        TEXT NOT NULL,
                finalized_at      TEXT,
                purpose           TEXT
            )",
        )
        .execute(pool)
        .await?;

        // Migration for databases created before the FX columns. SQLite has no
        // `ADD COLUMN IF NOT EXISTS`; a duplicate-column error means the
        // column is already there, which is fine.
        for col in [
            "fx_minor_per_whole_asset TEXT",
            "fx_source TEXT",
            "fx_as_of TEXT",
            "purpose TEXT",
            "record_salt TEXT",
            "record_settled_at TEXT",
            "record_tx_id TEXT",
            "record_blockchain TEXT",
            "obp_host TEXT NOT NULL DEFAULT ''",
            "bank_id TEXT NOT NULL DEFAULT ''",
        ] {
            if let Err(e) = sqlx::query(&format!("ALTER TABLE settlements ADD COLUMN {col}"))
                .execute(pool)
                .await
            {
                if !e.to_string().contains("duplicate column name") {
                    return Err(e.into());
                }
            }
        }

        // Settlements this bank receives as creditor, from obp_settlement_advice,
        // and whether the payment has been seen arriving (see incoming.rs).
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS incoming_settlements (
                settlement_id     TEXT PRIMARY KEY,
                obp_host          TEXT NOT NULL DEFAULT '',
                bank_id           TEXT NOT NULL DEFAULT '',
                debtor_bank_id    TEXT,
                currency          TEXT,
                net_amount        TEXT,
                covered_ids       TEXT NOT NULL,
                status            TEXT NOT NULL,
                tx_id             TEXT,
                asset             TEXT,
                asset_amount      TEXT,
                received_amount   TEXT,
                depth             INTEGER NOT NULL DEFAULT 0,
                detail            TEXT,
                received_at       TEXT NOT NULL,
                updated_at        TEXT NOT NULL
            )",
        )
        .execute(pool)
        .await?;
        // Migrations for rows created before the paid_at column, and before the node could be on several OBP hosts (same guard as above).
        for col in [
            // When the debtor's node was first seen reporting a payment.
            "paid_at TEXT",
            // The OBP host the settlement is on.
            "obp_host TEXT NOT NULL DEFAULT ''",
            // This node's bank on that OBP host: the creditor.
            "bank_id TEXT NOT NULL DEFAULT ''",
        ] {
            // Add the column; it may already be there.
            if let Err(e) = sqlx::query(&format!("ALTER TABLE incoming_settlements ADD COLUMN {col}"))
                // Run it on the pool.
                .execute(pool)
                // Wait for the answer.
                .await
            {
                // A duplicate column means an earlier start already added it.
                if !e.to_string().contains("duplicate column name") {
                    // Anything else is a real error.
                    return Err(e.into());
                }
            }
        }

        // The chain follower's memory (obp_blockchain::cardano::follower::FollowerStore):
        // the points it last processed, and every payment to this node's wallet it
        // has seen, so a restart neither starts at the tip nor forgets a payment.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS chain_cursor (
                id          INTEGER PRIMARY KEY CHECK (id = 1),
                points_json TEXT NOT NULL,
                updated_at  TEXT NOT NULL
            )",
        )
        .execute(pool)
        .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS chain_payments (
                tx_id     TEXT PRIMARY KEY,
                address   TEXT NOT NULL,
                lovelace  TEXT NOT NULL,
                height    INTEGER NOT NULL,
                slot      INTEGER NOT NULL,
                seen_at   TEXT NOT NULL
            )",
        )
        .execute(pool)
        .await?;
        // Every Open Corridor record the chain follower has seen, any bank's, so a promise can be checked after a restart.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS chain_records (
                tx_id       TEXT PRIMARY KEY,
                schema      TEXT NOT NULL,
                commitment  TEXT NOT NULL,
                signer_key  TEXT NOT NULL,
                paid_to     TEXT NOT NULL DEFAULT '',
                height      INTEGER NOT NULL,
                slot        INTEGER NOT NULL,
                seen_at     TEXT NOT NULL
            )",
        )
        // On the same pool.
        .execute(pool)
        // Wait for it.
        .await?;
        Ok(())
    }

    /// Atomically claim the settlement for this delivery. `INSERT OR IGNORE`
    /// on the primary key is the mutual exclusion: exactly one concurrent
    /// delivery inserts; everyone else sees the existing row.
    pub async fn claim(&self, c: NewClaim<'_>) -> Result<Claim, OutboxError> {
        let now = now();
        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO settlements \
                (idempotency_key, obp_host, bank_id, settlement_id, snapshot_id, currency, net_amount_minor, \
                 creditor_address, purpose, status, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(c.idempotency_key)
        // The OBP host the settlement is on.
        .bind(c.obp_host)
        // This node's bank on it.
        .bind(c.bank_id)
        .bind(c.settlement_id)
        .bind(c.snapshot_id)
        .bind(c.currency)
        .bind(c.net_amount_minor.to_string())
        .bind(c.creditor_address)
        .bind(c.purpose)
        .bind(status::SETTLING)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?
        .rows_affected();

        if inserted == 1 {
            Ok(Claim::Claimed)
        } else {
            let row = self
                .get(c.idempotency_key)
                .await?
                .ok_or(OutboxError::Db(sqlx::Error::RowNotFound))?;
            Ok(Claim::Existing(Box::new(row)))
        }
    }

    /// An `ERROR` row whose failure was provably-not-on-chain may be retried:
    /// flip it back to `SETTLING` so this delivery owns a fresh attempt.
    pub async fn reclaim_for_retry(&self, idempotency_key: &str) -> Result<(), OutboxError> {
        sqlx::query(
            "UPDATE settlements SET status = ?, error_reason = NULL, retryable = 0, updated_at = ? \
             WHERE idempotency_key = ? AND status = ? AND retryable = 1",
        )
        .bind(status::SETTLING)
        .bind(now())
        .bind(idempotency_key)
        .bind(status::ERROR)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_submitted(
        &self,
        idempotency_key: &str,
        tx_id: &str,
        blockchain: &str,
        asset: &str,
        asset_amount: &str,
        fx: Option<&obp_blockchain::settlement::FxQuote>,
    ) -> Result<(), OutboxError> {
        sqlx::query(
            "UPDATE settlements SET status = ?, tx_id = ?, blockchain = ?, asset = ?, \
             asset_amount = ?, fx_minor_per_whole_asset = ?, fx_source = ?, fx_as_of = ?, \
             updated_at = ? WHERE idempotency_key = ?",
        )
        .bind(status::SUBMITTED)
        .bind(tx_id)
        .bind(blockchain)
        .bind(asset)
        .bind(asset_amount)
        .bind(fx.map(|q| q.minor_per_whole_asset.to_string()))
        .bind(fx.map(|q| q.source.as_str()))
        .bind(fx.map(|q| q.as_of.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)))
        .bind(now())
        .bind(idempotency_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_error(
        &self,
        idempotency_key: &str,
        reason: &str,
        retryable: bool,
    ) -> Result<(), OutboxError> {
        sqlx::query(
            "UPDATE settlements SET status = ?, error_reason = ?, retryable = ?, updated_at = ? \
             WHERE idempotency_key = ?",
        )
        .bind(status::ERROR)
        .bind(reason)
        .bind(retryable)
        .bind(now())
        .bind(idempotency_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record the latest observed confirmation depth (watcher heartbeat). A
    /// rollback that reverts the tx to pending records depth 0.
    pub async fn record_depth(&self, idempotency_key: &str, depth: u32) -> Result<(), OutboxError> {
        sqlx::query(
            "UPDATE settlements SET last_depth = ?, updated_at = ? WHERE idempotency_key = ?",
        )
        .bind(depth as i64)
        .bind(now())
        .bind(idempotency_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_final(&self, idempotency_key: &str, depth: u32) -> Result<(), OutboxError> {
        let now = now();
        sqlx::query(
            "UPDATE settlements SET status = ?, last_depth = ?, finalized_at = ?, updated_at = ? \
             WHERE idempotency_key = ? AND status = ?",
        )
        .bind(status::FINAL)
        .bind(depth as i64)
        .bind(&now)
        .bind(&now)
        .bind(idempotency_key)
        .bind(status::SUBMITTED)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get(&self, idempotency_key: &str) -> Result<Option<SettlementRow>, OutboxError> {
        Ok(sqlx::query_as::<_, SettlementRow>(
            "SELECT * FROM settlements WHERE idempotency_key = ?",
        )
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Look a settlement up by `idempotency_key` **or** `settlement_id` —
    /// the south-side read API accepts either (they are often the same value;
    /// when they differ, the key wins on a collision because it is the PK).
    /// Only settlements of `bank_id` on `obp_host` are found.
    pub async fn find(&self, obp_host: &str, bank_id: &str, key: &str) -> Result<Option<SettlementRow>, OutboxError> {
        Ok(sqlx::query_as::<_, SettlementRow>(
            "SELECT * FROM settlements WHERE obp_host = ? AND bank_id = ? \
             AND (idempotency_key = ? OR settlement_id = ?) \
             ORDER BY (idempotency_key = ?) DESC LIMIT 1",
        )
        // The OBP host to look on.
        .bind(obp_host)
        // The bank to look for.
        .bind(bank_id)
        .bind(key)
        .bind(key)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?)
    }

    // Settlements this node has been instructed to pay and has not paid yet, on every OBP host, oldest first: still SETTLING, or in ERROR. An ERROR that is not retryable may in fact have reached the chain, which an operator has to check.
    pub async fn list_unpaid(&self) -> Result<Vec<SettlementRow>, OutboxError> {
        // Claimed but not broadcast, or failed.
        Ok(sqlx::query_as::<_, SettlementRow>(
            "SELECT * FROM settlements WHERE status IN (?, ?) ORDER BY created_at ASC",
        )
        // In flight.
        .bind(status::SETTLING)
        // Failed.
        .bind(status::ERROR)
        // Every matching row.
        .fetch_all(&self.pool)
        // Wait for the database.
        .await?)
    }

    // When this node last broadcast a settlement payment, so a balance read before then is out of date. None when it never has.
    pub async fn last_paid_at(&self) -> Result<Option<String>, OutboxError> {
        // The latest update of a row that was broadcast.
        let latest: Option<(Option<String>,)> = sqlx::query_as("SELECT MAX(updated_at) FROM settlements WHERE status IN (?, ?)")
            // Broadcast.
            .bind(status::SUBMITTED)
            // Final.
            .bind(status::FINAL)
            // One row at most.
            .fetch_optional(&self.pool)
            // Wait for the database.
            .await?;
        // The time, if there is one.
        Ok(latest.and_then(|(at,)| at))
    }

    /// The settlements of one bank on one OBP host, most recent first, for the south-side read API.
    pub async fn list(&self, obp_host: &str, bank_id: &str, limit: i64) -> Result<Vec<SettlementRow>, OutboxError> {
        Ok(sqlx::query_as::<_, SettlementRow>(
            "SELECT * FROM settlements WHERE obp_host = ? AND bank_id = ? ORDER BY created_at DESC LIMIT ?",
        )
        // The OBP host to list.
        .bind(obp_host)
        // The bank to list.
        .bind(bank_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The finality watcher's worklist: submitted, not yet final.
    pub async fn list_submitted(&self, limit: i64) -> Result<Vec<SettlementRow>, OutboxError> {
        Ok(sqlx::query_as::<_, SettlementRow>(
            "SELECT * FROM settlements WHERE status = ? ORDER BY updated_at ASC LIMIT ?",
        )
        .bind(status::SUBMITTED)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }
}

/// Statuses of a settlement this bank receives.
pub mod incoming_status {
    /// The advice arrived: OBP-API has netted the promises on its ledger.
    pub const NETTED: &str = "NETTED";
    /// The debtor's node reports paying; not yet seen here at finality depth.
    pub const PAID: &str = "PAID";
    /// Seen paying this node's own address at least the reported amount, at
    /// this node's finality depth.
    pub const RECEIVED: &str = "RECEIVED";
    /// Seen paying this node's address less than the debtor reported.
    pub const MISMATCH: &str = "MISMATCH";
}

/// One settlement this bank receives as creditor.
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct IncomingSettlement {
    pub settlement_id: String,
    /// The OBP host the settlement is on. Empty on rows written before the node could be on several OBP hosts.
    pub obp_host: String,
    /// This node's bank on that OBP host: the creditor. Empty on rows written before.
    pub bank_id: String,
    pub debtor_bank_id: Option<String>,
    pub currency: Option<String>,
    pub net_amount: Option<String>,
    /// JSON array of the covered OBP transaction request ids.
    pub covered_ids: String,
    pub status: String,
    pub tx_id: Option<String>,
    pub asset: Option<String>,
    /// What the debtor reports paying, in the asset's smallest unit.
    pub asset_amount: Option<String>,
    /// What was seen arriving at this node's address, same unit.
    pub received_amount: Option<String>,
    pub depth: i64,
    pub detail: Option<String>,
    pub received_at: String,
    pub updated_at: String,
    /// When the debtor's node was first seen reporting a payment (tx id known).
    pub paid_at: Option<String>,
}

/// What the incoming watcher learnt about one settlement this tick.
#[derive(Clone, Copy)]
pub struct IncomingUpdate<'a> {
    pub status: &'a str,
    pub tx_id: Option<&'a str>,
    pub asset: Option<&'a str>,
    pub asset_amount: Option<&'a str>,
    pub received_amount: Option<u64>,
    pub depth: u32,
    pub detail: &'a str,
}

impl SettlementStore {
    /// Record a settlement advice naming this bank as creditor. Idempotent:
    /// advices are redelivered, and a known settlement keeps its progress.
    // One argument per column of the advice; a struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_incoming(
        &self,
        obp_host: &str,
        bank_id: &str,
        settlement_id: &str,
        debtor_bank_id: Option<&str>,
        currency: Option<&str>,
        net_amount: Option<&str>,
        covered_ids: &[String],
    ) -> Result<(), OutboxError> {
        let now = now();
        sqlx::query(
            "INSERT OR IGNORE INTO incoming_settlements \
                (settlement_id, obp_host, bank_id, debtor_bank_id, currency, net_amount, covered_ids, status, \
                 received_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(settlement_id)
        // The OBP host the advice came from.
        .bind(obp_host)
        // This node's bank on it.
        .bind(bank_id)
        .bind(debtor_bank_id)
        .bind(currency)
        .bind(net_amount)
        .bind(serde_json::to_string(covered_ids).unwrap_or_else(|_| "[]".into()))
        .bind(incoming_status::NETTED)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The incoming settlements of one bank on one OBP host, most recent first, for the south-side read API.
    pub async fn list_incoming(&self, obp_host: &str, bank_id: &str, limit: i64) -> Result<Vec<IncomingSettlement>, OutboxError> {
        Ok(sqlx::query_as::<_, IncomingSettlement>(
            "SELECT * FROM incoming_settlements WHERE obp_host = ? AND bank_id = ? ORDER BY received_at DESC LIMIT ?",
        )
        // The OBP host to list.
        .bind(obp_host)
        // The bank to list.
        .bind(bank_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The incoming watcher's worklist: not yet RECEIVED (MISMATCH is
    /// re-checked too: a payment can still deepen or be followed by more).
    /// Only the settlements on `obp_host`: each OBP host has its own watcher.
    pub async fn list_open_incoming(&self, obp_host: &str) -> Result<Vec<IncomingSettlement>, OutboxError> {
        Ok(sqlx::query_as::<_, IncomingSettlement>(
            "SELECT * FROM incoming_settlements WHERE obp_host = ? AND status != ? ORDER BY received_at ASC LIMIT 100",
        )
        // The OBP host this watcher serves.
        .bind(obp_host)
        .bind(incoming_status::RECEIVED)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn update_incoming(&self, settlement_id: &str, u: IncomingUpdate<'_>) -> Result<(), OutboxError> {
        sqlx::query(
            "UPDATE incoming_settlements SET status = ?, tx_id = COALESCE(?, tx_id), \
                asset = COALESCE(?, asset), asset_amount = COALESCE(?, asset_amount), \
                received_amount = COALESCE(?, received_amount), depth = ?, detail = ?, updated_at = ?, \
                paid_at = COALESCE(paid_at, CASE WHEN ? IS NULL THEN NULL ELSE ? END) \
             WHERE settlement_id = ?",
        )
        .bind(u.status)
        .bind(u.tx_id)
        .bind(u.asset)
        .bind(u.asset_amount)
        .bind(u.received_amount.map(|n| n.to_string()))
        .bind(u.depth as i64)
        .bind(u.detail)
        .bind(now())
        .bind(u.tx_id)
        .bind(now())
        .bind(settlement_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

impl SettlementStore {
    /// Remember the salt and timestamp of the Settlement Reference record for a
    /// FINAL row, before the chain write is attempted.
    pub async fn record_settlement_salt(&self, idempotency_key: &str, salt: &str, settled_at: &str) -> Result<(), OutboxError> {
        sqlx::query("UPDATE settlements SET record_salt = ?, record_settled_at = ? WHERE idempotency_key = ?")
            .bind(salt)
            .bind(settled_at)
            .bind(idempotency_key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The Settlement Reference record is on chain.
    pub async fn record_settlement_tx(&self, idempotency_key: &str, tx_id: &str, blockchain: &str) -> Result<(), OutboxError> {
        sqlx::query(
            "UPDATE settlements SET record_tx_id = ?, record_blockchain = ?, updated_at = ? WHERE idempotency_key = ?",
        )
        .bind(tx_id)
        .bind(blockchain)
        .bind(now())
        .bind(idempotency_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// FINAL rows whose Settlement Reference record is not on chain yet, oldest first.
    pub async fn list_final_without_record(&self, limit: i64) -> Result<Vec<SettlementRow>, OutboxError> {
        Ok(sqlx::query_as::<_, SettlementRow>(
            "SELECT * FROM settlements WHERE status = ? AND record_tx_id IS NULL \
             ORDER BY finalized_at ASC LIMIT ?",
        )
        .bind(status::FINAL)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }
}

/// What an operator should look at among the incoming settlements, for the
/// root `/status` page.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct IncomingAttention {
    /// NETTED rows older than the caller's cutoff: the debtor has not reported
    /// paying for a long time.
    pub stale_netted: i64,
    pub mismatch: i64,
    /// Up to five ids of the rows counted above, oldest first.
    pub ids: Vec<String>,
}

impl SettlementStore {
    /// Rows needing attention: MISMATCH, and NETTED since before `netted_before`
    /// (RFC 3339).
    pub async fn incoming_attention(&self, netted_before: &str) -> Result<IncomingAttention, OutboxError> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT settlement_id, status FROM incoming_settlements \
             WHERE status = ? OR (status = ? AND received_at < ?) \
             ORDER BY received_at ASC",
        )
        .bind(incoming_status::MISMATCH)
        .bind(incoming_status::NETTED)
        .bind(netted_before)
        .fetch_all(&self.pool)
        .await?;
        let mut a = IncomingAttention::default();
        for (id, status) in rows {
            if status == incoming_status::MISMATCH {
                a.mismatch += 1;
            } else {
                a.stale_netted += 1;
            }
            if a.ids.len() < 5 {
                a.ids.push(id);
            }
        }
        Ok(a)
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

#[cfg(test)]
mod incoming_tests {
    use super::*;

    #[tokio::test]
    async fn incoming_settlement_moves_from_netted_to_received() {
        let s = SettlementStore::connect_in_memory().await.unwrap();
        // An advice on OBP host A naming bank rt.bank.b as creditor.
        s.record_incoming("test-host-a:8080", "rt.bank.b", "set-1", Some("rt.bank.a"), Some("KES"), Some("1530.00"), &["tr-1".into()])
            .await
            .unwrap();
        assert_eq!(s.list_open_incoming("test-host-a:8080").await.unwrap().len(), 1);

        let base = IncomingUpdate {
            status: incoming_status::PAID,
            tx_id: Some("tx-9"),
            asset: Some("ADA"),
            asset_amount: Some("61943319"),
            received_amount: None,
            depth: 0,
            detail: "reported",
        };
        s.update_incoming("set-1", base).await.unwrap();
        s.update_incoming("set-1", IncomingUpdate {
            status: incoming_status::RECEIVED,
            tx_id: None,
            received_amount: Some(61_943_319),
            depth: 15,
            detail: "received",
            ..base
        })
        .await
        .unwrap();

        let row = &s.list_incoming("test-host-a:8080", "rt.bank.b", 10).await.unwrap()[0];
        assert_eq!(row.status, incoming_status::RECEIVED);
        assert_eq!(row.tx_id.as_deref(), Some("tx-9"), "a later update without tx id keeps it");
        assert_eq!(row.received_amount.as_deref(), Some("61943319"));
        assert_eq!(row.depth, 15);
        assert!(s.list_open_incoming("test-host-a:8080").await.unwrap().is_empty());
    }
}

fn store_error(e: impl std::fmt::Display) -> obp_blockchain::BlockchainError {
    obp_blockchain::BlockchainError::Internal(format!("follower store: {e}"))
}

#[async_trait::async_trait]
impl obp_blockchain::cardano::follower::FollowerStore for SettlementStore {
    async fn load(&self) -> obp_blockchain::Result<FollowerSnapshot> {
        let points_json: Option<String> =
            sqlx::query_scalar("SELECT points_json FROM chain_cursor WHERE id = 1")
                .fetch_optional(&self.pool)
                .await
                .map_err(store_error)?;
        let points: Vec<StoredPoint> = match points_json {
            Some(json) => {
                let raw: Vec<(u64, String)> = serde_json::from_str(&json).map_err(store_error)?;
                raw.into_iter().map(|(slot, id)| StoredPoint { slot, id }).collect()
            }
            None => Vec::new(),
        };
        let rows: Vec<(String, String, String, i64, i64)> = sqlx::query_as(
            "SELECT tx_id, address, lovelace, height, slot FROM chain_payments ORDER BY slot",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(store_error)?;
        let payments = rows
            .into_iter()
            .map(|(tx_id, address, lovelace, height, slot)| StoredPayment {
                tx_id,
                address,
                lovelace: lovelace.parse().unwrap_or(0),
                height: height as u64,
                slot: slot as u64,
            })
            .collect();
        // The records seen before, oldest first.
        let record_rows: Vec<(String, String, String, String, String, i64, i64)> = sqlx::query_as("SELECT tx_id, schema, commitment, signer_key, paid_to, height, slot FROM chain_records ORDER BY slot")
            // From this store.
            .fetch_all(&self.pool)
            // Wait for them.
            .await
            // As a follower store error.
            .map_err(store_error)?;
        // Into records.
        let records = record_rows.into_iter().map(|(tx_id, schema, commitment, signer_key, paid_to, height, slot)| StoredRecord { tx_id, schema, commitment, signer_key, paid_to, height: height as u64, slot: slot as u64 }).collect();
        Ok(FollowerSnapshot { points, payments, records })
    }

    async fn save_points(&self, points: &[StoredPoint]) -> obp_blockchain::Result<()> {
        if points.is_empty() {
            sqlx::query("DELETE FROM chain_cursor")
                .execute(&self.pool)
                .await
                .map_err(store_error)?;
            return Ok(());
        }
        let raw: Vec<(u64, &str)> = points.iter().map(|p| (p.slot, p.id.as_str())).collect();
        let json = serde_json::to_string(&raw).map_err(store_error)?;
        sqlx::query(
            "INSERT INTO chain_cursor (id, points_json, updated_at) VALUES (1, ?, ?)
             ON CONFLICT(id) DO UPDATE SET points_json = excluded.points_json,
                                           updated_at = excluded.updated_at",
        )
        .bind(json)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn save_payment(&self, p: &StoredPayment) -> obp_blockchain::Result<()> {
        sqlx::query(
            "INSERT INTO chain_payments (tx_id, address, lovelace, height, slot, seen_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(tx_id) DO UPDATE SET address = excluded.address,
                                              lovelace = excluded.lovelace,
                                              height = excluded.height,
                                              slot = excluded.slot",
        )
        .bind(&p.tx_id)
        .bind(&p.address)
        .bind(p.lovelace.to_string())
        .bind(p.height as i64)
        .bind(p.slot as i64)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn drop_payments_after(&self, slot: Option<u64>) -> obp_blockchain::Result<()> {
        let q = match slot {
            Some(cut) => sqlx::query("DELETE FROM chain_payments WHERE slot > ?").bind(cut as i64),
            None => sqlx::query("DELETE FROM chain_payments"),
        };
        q.execute(&self.pool).await.map_err(store_error)?;
        Ok(())
    }

    // Insert or replace the record for its transaction.
    async fn save_record(&self, r: &StoredRecord) -> obp_blockchain::Result<()> {
        // A block read again replaces what it said before.
        sqlx::query("INSERT INTO chain_records (tx_id, schema, commitment, signer_key, paid_to, height, slot, seen_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(tx_id) DO UPDATE SET schema = excluded.schema, commitment = excluded.commitment, signer_key = excluded.signer_key, paid_to = excluded.paid_to, height = excluded.height, slot = excluded.slot")
            // The values, in order.
            .bind(&r.tx_id).bind(&r.schema).bind(&r.commitment).bind(&r.signer_key).bind(&r.paid_to).bind(r.height as i64).bind(r.slot as i64).bind(Utc::now().to_rfc3339())
            // Run it.
            .execute(&self.pool)
            // Wait for it.
            .await
            // As a follower store error.
            .map_err(store_error)?;
        // Done.
        Ok(())
    }

    // A rollback: forget records after the slot, or all of them for None.
    async fn drop_records_after(&self, slot: Option<u64>) -> obp_blockchain::Result<()> {
        // Which rows go.
        let q = match slot {
            // Those in later blocks.
            Some(cut) => sqlx::query("DELETE FROM chain_records WHERE slot > ?").bind(cut as i64),
            // All of them.
            None => sqlx::query("DELETE FROM chain_records"),
        };
        // Run it.
        q.execute(&self.pool).await.map_err(store_error)?;
        // Done.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim_fields(key: &str) -> NewClaim<'_> {
        NewClaim {
            idempotency_key: key,
            // The OBP host the settlement is on.
            obp_host: "test-host-a:8080",
            // The paying bank there.
            bank_id: "rt.bank.a",
            settlement_id: Some("settle-1"),
            snapshot_id: None,
            currency: "KES",
            net_amount_minor: 2_500_000,
            creditor_address: "addr_test1creditor",
            purpose: Some("PLATFORM_FEE"),
        }
    }

    #[tokio::test]
    async fn first_claim_wins_second_sees_existing() {
        let s = SettlementStore::connect_in_memory().await.unwrap();
        assert!(matches!(
            s.claim(claim_fields("k1")).await.unwrap(),
            Claim::Claimed
        ));
        match s.claim(claim_fields("k1")).await.unwrap() {
            Claim::Existing(row) => {
                assert_eq!(row.status, status::SETTLING);
                assert_eq!(row.net_amount_minor, "2500000");
            }
            Claim::Claimed => panic!("second claim must not win"),
        }
    }

    #[tokio::test]
    async fn full_lifecycle_settling_submitted_final() {
        let s = SettlementStore::connect_in_memory().await.unwrap();
        s.claim(claim_fields("k1")).await.unwrap();
        let quote = obp_blockchain::settlement::FxQuote {
            asset: "ADA".into(),
            currency: "KES".into(),
            minor_per_whole_asset: 7998,
            as_of: chrono::Utc::now(),
            source: "coingecko×er-api".into(),
        };
        s.mark_submitted("k1", "tx-1", "cardano", "ADA", "10000000", Some(&quote))
            .await
            .unwrap();
        let row = s.get("k1").await.unwrap().unwrap();
        assert_eq!(row.status, status::SUBMITTED);
        // The settle-time rate is part of the audit row.
        assert_eq!(row.fx_minor_per_whole_asset.as_deref(), Some("7998"));
        assert_eq!(row.fx_source.as_deref(), Some("coingecko×er-api"));
        assert!(row.fx_as_of.is_some());
        assert_eq!(row.tx_id.as_deref(), Some("tx-1"));

        s.record_depth("k1", 3).await.unwrap();
        assert_eq!(s.get("k1").await.unwrap().unwrap().last_depth, 3);

        s.mark_final("k1", 15).await.unwrap();
        let row = s.get("k1").await.unwrap().unwrap();
        assert_eq!(row.status, status::FINAL);
        assert_eq!(row.last_depth, 15);
        assert!(row.finalized_at.is_some());
    }

    #[tokio::test]
    async fn mark_final_only_applies_to_submitted_rows() {
        let s = SettlementStore::connect_in_memory().await.unwrap();
        s.claim(claim_fields("k1")).await.unwrap();
        // Still SETTLING — a stray finalize must not fire.
        s.mark_final("k1", 15).await.unwrap();
        assert_eq!(s.get("k1").await.unwrap().unwrap().status, status::SETTLING);
    }

    #[tokio::test]
    async fn retryable_error_can_be_reclaimed_sticky_error_cannot() {
        let s = SettlementStore::connect_in_memory().await.unwrap();
        s.claim(claim_fields("k1")).await.unwrap();
        s.mark_error("k1", "node rejected tx", true).await.unwrap();
        s.reclaim_for_retry("k1").await.unwrap();
        let row = s.get("k1").await.unwrap().unwrap();
        assert_eq!(row.status, status::SETTLING, "retryable error reopens");
        assert!(row.error_reason.is_none());

        s.mark_error("k1", "transport lost mid-submit", false)
            .await
            .unwrap();
        s.reclaim_for_retry("k1").await.unwrap();
        let row = s.get("k1").await.unwrap().unwrap();
        assert_eq!(row.status, status::ERROR, "ambiguous error must stick");
    }

    #[tokio::test]
    async fn find_matches_idempotency_key_or_settlement_id() {
        let s = SettlementStore::connect_in_memory().await.unwrap();
        s.claim(claim_fields("key-1")).await.unwrap(); // settlement_id = "settle-1"

        assert_eq!(
            s.find("test-host-a:8080", "rt.bank.a", "key-1").await.unwrap().unwrap().idempotency_key,
            "key-1"
        );
        assert_eq!(
            s.find("test-host-a:8080", "rt.bank.a", "settle-1").await.unwrap().unwrap().idempotency_key,
            "key-1"
        );
        assert!(s.find("test-host-a:8080", "rt.bank.a", "nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn list_is_most_recent_first_and_capped() {
        let s = SettlementStore::connect_in_memory().await.unwrap();
        for k in ["a", "b", "c"] {
            s.claim(claim_fields(k)).await.unwrap();
        }
        let all = s.list("test-host-a:8080", "rt.bank.a", 10).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(s.list("test-host-a:8080", "rt.bank.a", 2).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn watcher_worklist_is_submitted_only() {
        let s = SettlementStore::connect_in_memory().await.unwrap();
        for k in ["a", "b", "c"] {
            s.claim(claim_fields(k)).await.unwrap();
        }
        s.mark_submitted("a", "tx-a", "cardano", "ADA", "1", None)
            .await
            .unwrap();
        s.mark_submitted("b", "tx-b", "cardano", "ADA", "1", None)
            .await
            .unwrap();
        s.mark_final("b", 20).await.unwrap();
        let work = s.list_submitted(10).await.unwrap();
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].idempotency_key, "a");
    }

    #[tokio::test]
    async fn final_without_record_worklist() {
        let s = SettlementStore::connect_in_memory().await.unwrap();
        for key in ["f1", "f2", "sub"] {
            s.claim(NewClaim {
                idempotency_key: key,
                // The OBP host the settlement is on.
                obp_host: "test-host-a:8080",
                // The paying bank there.
                bank_id: "rt.bank.a",
                settlement_id: Some("set"),
                snapshot_id: None,
                currency: "KES",
                net_amount_minor: 1,
                creditor_address: "addr",
                purpose: None,
            })
            .await
            .unwrap();
            s.mark_submitted(key, "tx", "cardano", "ADA", "1", None).await.unwrap();
        }
        s.mark_final("f1", 20).await.unwrap();
        s.mark_final("f2", 20).await.unwrap();
        s.record_settlement_salt("f1", "salt", "2026-11-07T00:00:00Z").await.unwrap();
        s.record_settlement_tx("f1", "rec-tx", "mock").await.unwrap();
        let keys: Vec<String> = s.list_final_without_record(10).await.unwrap().into_iter().map(|r| r.idempotency_key).collect();
        assert_eq!(keys, vec!["f2"], "only FINAL rows without a record; SUBMITTED ones are not due yet");
        let f1 = s.get("f1").await.unwrap().unwrap();
        assert_eq!((f1.record_salt.as_deref(), f1.record_tx_id.as_deref()), (Some("salt"), Some("rec-tx")));
    }

    #[tokio::test]
    async fn follower_store_roundtrips_points_and_payments_and_drops_after_rollback() {
        use obp_blockchain::cardano::follower::{FollowerStore, StoredPayment, StoredPoint};
        let s = SettlementStore::connect_in_memory().await.unwrap();
        assert!(s.load().await.unwrap().points.is_empty(), "empty at first");

        let points: Vec<StoredPoint> = [10u64, 20, 30]
            .iter()
            .map(|&slot| StoredPoint { slot, id: format!("b{slot}") })
            .collect();
        s.save_points(&points).await.unwrap();
        let pay = |tx: &str, slot: u64| StoredPayment {
            tx_id: tx.into(),
            address: "addr_me".into(),
            lovelace: slot * 1000,
            height: slot / 10,
            slot,
        };
        s.save_payment(&pay("tx-1", 10)).await.unwrap();
        s.save_payment(&pay("tx-2", 30)).await.unwrap();
        // Saving the same tx again replaces it (its running total grew).
        s.save_payment(&StoredPayment { lovelace: 99, ..pay("tx-2", 30) }).await.unwrap();

        let snap = s.load().await.unwrap();
        assert_eq!(snap.points, points, "oldest first, as saved");
        let mut got = snap.payments.clone();
        got.sort_by(|a, b| a.tx_id.cmp(&b.tx_id));
        assert_eq!(got, vec![pay("tx-1", 10), StoredPayment { lovelace: 99, ..pay("tx-2", 30) }]);

        s.drop_payments_after(Some(20)).await.unwrap();
        assert_eq!(s.load().await.unwrap().payments, vec![pay("tx-1", 10)]);
        s.drop_payments_after(None).await.unwrap();
        assert!(s.load().await.unwrap().payments.is_empty(), "rollback to origin drops all");

        s.save_points(&[]).await.unwrap();
        assert!(s.load().await.unwrap().points.is_empty(), "an empty save forgets the cursor");
    }
}
