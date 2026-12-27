// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Durable transactional outbox (SQLite via `sqlx`).
//!
//! Every payment is written here — committed to disk — *before* the Bank Node
//! makes any external call. That is what makes the synchronous `202` durable:
//! if the process dies the instant after responding, the request survives and
//! the dispatcher (`crate::dispatcher`) replays it on the next boot.
//!
//! Lifecycle of a row (the `status` column):
//!
//! ```text
//!   INITIATED ─submit OBP TR─▶ SUBMITTED ─write Promise─▶ PROMISE_WRITTEN ─report evidence─▶ REPORTED
//!       │                          │                            │
//!       └───────── OBP hard-reject ┴────────────────────────────┴─────────▶ EXCEPTION
//! ```
//!
//! Transport failures (OBP / chain unreachable) leave the row at its current
//! status; the dispatcher retries it after a backoff window. Hard rejects move
//! it to `EXCEPTION`, a terminal state. `REPORTED` — the Promise evidence
//! (tx hash + commit–reveal triplet) delivered to OBP-API's report-back
//! endpoint — is the terminal success state.
//!
//! Timestamps are stored as RFC3339 UTC strings. In UTC the lexical ordering of
//! RFC3339 matches chronological ordering, so the backoff cutoff in
//! [`OutboxStore::claim_due`] is a plain string comparison in SQL — no date
//! functions or type-mapping required.

use std::path::Path;

use chrono::{DateTime, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;

/// Outbox row states. Stored as the uppercase string in the `status` column.
pub mod status {
    pub const INITIATED: &str = "INITIATED";
    pub const SUBMITTED: &str = "SUBMITTED";
    pub const PROMISE_WRITTEN: &str = "PROMISE_WRITTEN";
    pub const REPORTED: &str = "REPORTED";
    pub const EXCEPTION: &str = "EXCEPTION";
}

#[derive(Debug, thiserror::Error)]
pub enum OutboxError {
    #[error("outbox database error: {0}")]
    Db(#[from] sqlx::Error),
    /// Another row already carries this caller-supplied `Idempotency-Key`.
    #[error("a transaction request with this idempotency key already exists")]
    DuplicateIdempotencyKey,
    #[error("failed to prepare outbox directory {path}: {source}")]
    Dir {
        path: String,
        source: std::io::Error,
    },
}

/// One persisted payment request and its lifecycle bookkeeping. Mirrors the
/// `outbox` table one-to-one. Some columns (`last_attempted_at`,
/// `exception_reason`, `updated_at`) are surfaced for the status/Interface-C
/// flows that will read them; allow them to be unread for now.
#[allow(dead_code)]
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OutboxRecord {
    pub transaction_request_id: String,
    pub status: String,
    /// The OBP host the request is made on: the host (and port) of that OBP-API's base URL. Empty on rows written before the node could be on several OBP hosts; those rows belong to no host.
    pub obp_host: String,
    pub bank_id: String,
    pub account_id: String,
    /// The original A1.1 request body, serialized as JSON. Replayed verbatim
    /// to OBP-API by the dispatcher.
    pub request_payload: String,
    /// Per-request salt for the Cardano Promise commitment. Stored so the
    /// commitment is recoverable; must also be shared with the counterparty
    /// for the commit–reveal dispute scheme (see Interface C work).
    pub commitment_salt: String,
    pub attempt_count: i64,
    /// RFC3339 UTC; `None` until the dispatcher first touches the row.
    pub last_attempted_at: Option<String>,
    /// The Transaction Request id OBP-API assigned at submit time. Addresses
    /// the promise report-back endpoint; `None` until `SUBMITTED` (or forever,
    /// if OBP-API's create response carried no id — such a row cannot report).
    pub obp_transaction_request_id: Option<String>,
    pub promise_tx_id: Option<String>,
    pub promise_blockchain: Option<String>,
    pub exception_reason: Option<String>,
    /// The on-chain Exception record (see obp_blockchain::ExceptionRecord):
    /// its salt and `raised_at` are kept so the commitment can be rebuilt from
    /// this row; the tx id arrives when the write succeeds, which may be later.
    pub exception_salt: Option<String>,
    pub exception_raised_at: Option<String>,
    pub exception_tx_id: Option<String>,
    pub exception_blockchain: Option<String>,
    /// The caller's `Idempotency-Key`, when the request carried one: a repeat
    /// with the same key and body is answered with this row instead of a new one.
    pub idempotency_key: Option<String>,
    /// The latest status OBP-API pushed over Interface C (`obp_status_update`)
    /// for this request, and when it arrived. Informational: the node's own
    /// lifecycle stays in `status`.
    pub obp_status: Option<String>,
    pub obp_status_at: Option<String>,
    /// Why the latest attempt failed, while the row is still being retried.
    /// Cleared when the dispatcher picks the row up again.
    pub last_error: Option<String>,
    /// The Open Corridor settlement that covered (netted) this promise, stamped
    /// when the settle result / corridor status names this row's OBP TR id in
    /// `covered_transaction_request_ids`. `None` while unsettled.
    pub settlement_id: Option<String>,
    /// RFC3339 UTC; set together with `settlement_id`.
    pub settled_at: Option<String>,
    /// RFC3339 UTC.
    pub created_at: String,
    /// RFC3339 UTC.
    pub updated_at: String,
}

/// The fields needed to enqueue a new payment. Everything else
/// (`status = INITIATED`, `attempt_count = 0`, timestamps) is set by the store.
pub struct NewEntry<'a> {
    pub transaction_request_id: &'a str,
    /// The OBP host the request is made on.
    pub obp_host: &'a str,
    pub bank_id: &'a str,
    pub account_id: &'a str,
    pub request_payload: &'a str,
    /// Hex-encoded random salt minted for this request. See
    /// [`OutboxRecord::commitment_salt`].
    pub commitment_salt: &'a str,
}

#[derive(Clone)]
pub struct OutboxStore {
    pool: SqlitePool,
}

impl OutboxStore {
    /// Whether the database answers, for the root `/status` page.
    pub async fn ping(&self) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT 1").execute(&self.pool).await.map(|_| ())
    }

    /// Record a status OBP-API pushed for a request. `obp_tr_id` is matched
    /// against the OBP-side id first, then against the node's own id (OBP-API
    /// echoes whichever it was given). Returns whether a row matched.
    pub async fn record_obp_status(&self, obp_tr_id: &str, status: &str) -> Result<bool, OutboxError> {
        let now = rfc3339(Utc::now());
        let result = sqlx::query(
            "UPDATE outbox SET obp_status = ?, obp_status_at = ? \
             WHERE transaction_request_id = ( \
                SELECT transaction_request_id FROM outbox \
                WHERE obp_transaction_request_id = ? OR transaction_request_id = ? \
                ORDER BY CASE WHEN obp_transaction_request_id = ? THEN 0 ELSE 1 END \
                LIMIT 1)",
        )
        .bind(status)
        .bind(&now)
        .bind(obp_tr_id)
        .bind(obp_tr_id)
        .bind(obp_tr_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Retention: delete rows that are finished and older than `cutoff`
    /// (RFC3339 UTC). Finished means EXCEPTION (last touched before the
    /// cutoff) or REPORTED and settled (settled before the cutoff). A
    /// REPORTED row that is not settled yet is kept however old: the
    /// settlement that covers it still needs its promise tx id. Returns how
    /// many rows went.
    pub async fn purge_finished_before(&self, cutoff: &str) -> Result<u64, OutboxError> {
        let result = sqlx::query(
            "DELETE FROM outbox WHERE \
                (status = ? AND updated_at < ?) \
             OR (status = ? AND settled_at IS NOT NULL AND settled_at < ?)",
        )
        .bind(status::EXCEPTION)
        .bind(cutoff)
        .bind(status::REPORTED)
        .bind(cutoff)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Test only: move a row's timestamps into the past.
    #[cfg(test)]
    pub async fn backdate(&self, id: &str, ts: &str) -> Result<(), OutboxError> {
        sqlx::query(
            "UPDATE outbox SET updated_at = ?, settled_at = CASE WHEN settled_at IS NULL THEN NULL ELSE ? END \
             WHERE transaction_request_id = ?",
        )
        .bind(ts)
        .bind(ts)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// How many rows are in each status, for the root `/status` page.
    pub async fn count_by_status(&self) -> Result<Vec<(String, i64)>, OutboxError> {
        let rows: Vec<(String, i64)> =
            sqlx::query_as("SELECT status, COUNT(*) FROM outbox GROUP BY status ORDER BY status")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows)
    }

    /// Open (creating if absent) the SQLite database at `path` and ensure the
    /// schema exists. The parent directory is created if missing.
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

    /// Open an in-memory database — used by tests.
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
            r#"
            CREATE TABLE IF NOT EXISTS outbox (
                transaction_request_id TEXT PRIMARY KEY,
                status                 TEXT NOT NULL,
                obp_host               TEXT NOT NULL DEFAULT '',
                bank_id                TEXT NOT NULL,
                account_id             TEXT NOT NULL,
                request_payload        TEXT NOT NULL,
                commitment_salt        TEXT NOT NULL,
                attempt_count          INTEGER NOT NULL DEFAULT 0,
                last_attempted_at      TEXT,
                obp_transaction_request_id TEXT,
                promise_tx_id          TEXT,
                promise_blockchain     TEXT,
                exception_reason       TEXT,
                last_error             TEXT,
                settlement_id          TEXT,
                settled_at             TEXT,
                created_at             TEXT NOT NULL,
                updated_at             TEXT NOT NULL
            )
            "#,
        )
        .execute(pool)
        .await?;

        // Migrations for databases created before later columns existed
        // (report-back step; settlement linkage; last error). SQLite has no
        // `ADD COLUMN IF NOT EXISTS`; a duplicate-column error means the
        // column is already there, which is fine.
        for col in [
            "obp_transaction_request_id TEXT",
            "settlement_id TEXT",
            "settled_at TEXT",
            "last_error TEXT",
            "exception_salt TEXT",
            "exception_raised_at TEXT",
            "exception_tx_id TEXT",
            "exception_blockchain TEXT",
            "idempotency_key TEXT",
            "obp_status TEXT",
            "obp_status_at TEXT",
            "obp_host TEXT NOT NULL DEFAULT ''",
        ] {
            if let Err(e) = sqlx::query(&format!("ALTER TABLE outbox ADD COLUMN {col}"))
                .execute(pool)
                .await
            {
                if !e.to_string().contains("duplicate column name") {
                    return Err(e.into());
                }
            }
        }
        // NULLs are distinct to SQLite, so rows without a key are unaffected.
        sqlx::query(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_outbox_idempotency_key ON outbox(idempotency_key)",
        )
        .execute(pool)
        .await?;

        // Backoff scans filter by status then by last_attempted_at.
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_outbox_status_attempted \
             ON outbox (status, last_attempted_at)",
        )
        .execute(pool)
        .await?;

        Ok(())
    }

    /// Insert a new request at `INITIATED`. Must be committed before the caller
    /// returns its `202`. Fails if the `transaction_request_id` already exists.
    pub async fn insert(&self, entry: NewEntry<'_>) -> Result<(), OutboxError> {
        let now = rfc3339(Utc::now());
        sqlx::query(
            "INSERT INTO outbox \
                (transaction_request_id, status, obp_host, bank_id, account_id, request_payload, \
                 commitment_salt, attempt_count, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
        )
        .bind(entry.transaction_request_id)
        .bind(status::INITIATED)
        // The OBP host the row belongs to.
        .bind(entry.obp_host)
        .bind(entry.bank_id)
        .bind(entry.account_id)
        .bind(entry.request_payload)
        .bind(entry.commitment_salt)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Like [`Self::insert`], recording the caller's `Idempotency-Key`. A
    /// second row with the same key is refused with
    /// [`OutboxError::DuplicateIdempotencyKey`].
    pub async fn insert_with_idempotency_key(
        &self,
        entry: NewEntry<'_>,
        idempotency_key: &str,
    ) -> Result<(), OutboxError> {
        let now = rfc3339(Utc::now());
        let result = sqlx::query(
            "INSERT INTO outbox \
                (transaction_request_id, status, obp_host, bank_id, account_id, request_payload, \
                 commitment_salt, attempt_count, created_at, updated_at, idempotency_key) \
             VALUES (?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?)",
        )
        .bind(entry.transaction_request_id)
        .bind(status::INITIATED)
        // The OBP host the row belongs to.
        .bind(entry.obp_host)
        .bind(entry.bank_id)
        .bind(entry.account_id)
        .bind(entry.request_payload)
        .bind(entry.commitment_salt)
        .bind(&now)
        .bind(&now)
        .bind(idempotency_key)
        .execute(&self.pool)
        .await;
        match result {
            Ok(_) => Ok(()),
            Err(sqlx::Error::Database(e))
                if e.is_unique_violation() && e.message().contains("idempotency_key") =>
            {
                Err(OutboxError::DuplicateIdempotencyKey)
            }
            Err(e) => Err(e.into()),
        }
    }

    pub async fn get_by_idempotency_key(&self, key: &str) -> Result<Option<OutboxRecord>, OutboxError> {
        Ok(sqlx::query_as::<_, OutboxRecord>("SELECT * FROM outbox WHERE idempotency_key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn get(&self, id: &str) -> Result<Option<OutboxRecord>, OutboxError> {
        let rec = sqlx::query_as::<_, OutboxRecord>(
            "SELECT * FROM outbox WHERE transaction_request_id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(rec)
    }

    /// The rows of one bank on one OBP host, most recent first, capped at `limit`.
    pub async fn list(&self, obp_host: &str, bank_id: &str, limit: i64) -> Result<Vec<OutboxRecord>, OutboxError> {
        // Only this bank's rows on this OBP host.
        let recs = sqlx::query_as::<_, OutboxRecord>(
            "SELECT * FROM outbox WHERE obp_host = ? AND bank_id = ? ORDER BY created_at DESC LIMIT ?",
        )
        // The OBP host to list.
        .bind(obp_host)
        // The bank to list.
        .bind(bank_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(recs)
    }

    // This node's outgoing payments that no settlement has covered yet, on every OBP host, oldest first: those already in the corridor (SUBMITTED, PROMISE_WRITTEN or REPORTED) with no settlement stamped on them.
    pub async fn list_unsettled(&self) -> Result<Vec<OutboxRecord>, OutboxError> {
        // In the corridor and not yet covered by a settlement.
        let recs = sqlx::query_as::<_, OutboxRecord>(
            "SELECT * FROM outbox WHERE status IN (?, ?, ?) AND settlement_id IS NULL ORDER BY created_at ASC",
        )
        // Sent to OBP-API.
        .bind(status::SUBMITTED)
        // Promised on the chain.
        .bind(status::PROMISE_WRITTEN)
        // Reported back to OBP-API.
        .bind(status::REPORTED)
        // Every matching row.
        .fetch_all(&self.pool)
        // Wait for the database.
        .await?;
        // The rows.
        Ok(recs)
    }

    /// Rows that still need work: status `INITIATED`, `SUBMITTED`, or
    /// `PROMISE_WRITTEN`, and either never attempted or last attempted before
    /// `cutoff` (RFC3339 UTC). Oldest first, capped at `limit`. The dispatcher
    /// branches on each row's status.
    pub async fn claim_due(
        &self,
        cutoff: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<OutboxRecord>, OutboxError> {
        let cutoff = rfc3339(cutoff);
        let recs = sqlx::query_as::<_, OutboxRecord>(
            "SELECT * FROM outbox \
             WHERE status IN (?, ?, ?) \
               AND (last_attempted_at IS NULL OR last_attempted_at < ?) \
             ORDER BY created_at ASC LIMIT ?",
        )
        .bind(status::INITIATED)
        .bind(status::SUBMITTED)
        .bind(status::PROMISE_WRITTEN)
        .bind(&cutoff)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(recs)
    }

    /// Bump `attempt_count`, stamp `last_attempted_at = now` and clear
    /// `last_error`. Called by the dispatcher each time it picks a row up, so a
    /// failing row backs off instead of spinning.
    pub async fn record_attempt(&self, id: &str) -> Result<(), OutboxError> {
        let now = rfc3339(Utc::now());
        sqlx::query(
            "UPDATE outbox SET attempt_count = attempt_count + 1, last_error = NULL, \
                last_attempted_at = ?, updated_at = ? WHERE transaction_request_id = ?",
        )
        .bind(&now)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record why this attempt failed, for a row that stays in its status to be
    /// retried. Shown with the row, so an operator sees why it is not moving.
    pub async fn record_error(&self, id: &str, error: &str) -> Result<(), OutboxError> {
        sqlx::query("UPDATE outbox SET last_error = ? WHERE transaction_request_id = ?")
            .bind(error)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Move a row to `SUBMITTED`, recording the Transaction Request id OBP-API
    /// assigned — the report-back endpoint is addressed by that id.
    pub async fn mark_submitted(
        &self,
        id: &str,
        obp_transaction_request_id: Option<&str>,
    ) -> Result<(), OutboxError> {
        let now = rfc3339(Utc::now());
        sqlx::query(
            "UPDATE outbox SET status = ?, obp_transaction_request_id = ?, updated_at = ? \
             WHERE transaction_request_id = ?",
        )
        .bind(status::SUBMITTED)
        .bind(obp_transaction_request_id)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Terminal success: the Promise evidence has been reported to OBP-API.
    pub async fn mark_reported(&self, id: &str) -> Result<(), OutboxError> {
        self.set_status(id, status::REPORTED).await
    }

    pub async fn mark_promise_written(
        &self,
        id: &str,
        promise_tx_id: &str,
        promise_blockchain: &str,
    ) -> Result<(), OutboxError> {
        let now = rfc3339(Utc::now());
        sqlx::query(
            "UPDATE outbox SET status = ?, promise_tx_id = ?, promise_blockchain = ?, \
                updated_at = ? WHERE transaction_request_id = ?",
        )
        .bind(status::PROMISE_WRITTEN)
        .bind(promise_tx_id)
        .bind(promise_blockchain)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Stamp the settlement linkage onto every row whose **OBP** Transaction
    /// Request id appears in `covered_obp_tr_ids` (the settle result's
    /// `covered_transaction_request_ids`). Rows already stamped keep their
    /// original `settled_at` — re-stamping from a redelivered/polled result is
    /// idempotent. Returns how many rows were newly stamped. Ids belonging to
    /// the other bank's promises simply match nothing here.
    pub async fn mark_settled(
        &self,
        obp_host: &str,
        covered_obp_tr_ids: &[String],
        settlement_id: &str,
    ) -> Result<u64, OutboxError> {
        if covered_obp_tr_ids.is_empty() {
            return Ok(0);
        }
        let now = rfc3339(Utc::now());
        let placeholders = vec!["?"; covered_obp_tr_ids.len()].join(", ");
        // A settlement on one OBP host only covers rows made on that OBP host.
        let sql = format!(
            "UPDATE outbox SET settlement_id = ?, settled_at = ?, updated_at = ? \
             WHERE settlement_id IS NULL AND obp_host = ? AND obp_transaction_request_id IN ({placeholders})"
        );
        // Bind the settlement, the times, and the OBP host the settlement is on.
        let mut query = sqlx::query(&sql).bind(settlement_id).bind(&now).bind(&now).bind(obp_host);
        for id in covered_obp_tr_ids {
            query = query.bind(id);
        }
        Ok(query.execute(&self.pool).await?.rows_affected())
    }

    pub async fn mark_exception(&self, id: &str, reason: &str) -> Result<(), OutboxError> {
        let now = rfc3339(Utc::now());
        sqlx::query(
            "UPDATE outbox SET status = ?, exception_reason = ?, updated_at = ? \
             WHERE transaction_request_id = ?",
        )
        .bind(status::EXCEPTION)
        .bind(reason)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Remember the salt and timestamp of the Exception record raised for an
    /// EXCEPTION row, before the chain write is attempted.
    pub async fn record_exception_salt(&self, id: &str, salt: &str, raised_at: &str) -> Result<(), OutboxError> {
        sqlx::query(
            "UPDATE outbox SET exception_salt = ?, exception_raised_at = ? WHERE transaction_request_id = ?",
        )
        .bind(salt)
        .bind(raised_at)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The Exception record is on chain.
    pub async fn record_exception_tx(&self, id: &str, tx_id: &str, blockchain: &str) -> Result<(), OutboxError> {
        sqlx::query(
            "UPDATE outbox SET exception_tx_id = ?, exception_blockchain = ?, updated_at = ? \
             WHERE transaction_request_id = ?",
        )
        .bind(tx_id)
        .bind(blockchain)
        .bind(rfc3339(Utc::now()))
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// EXCEPTION rows whose Exception record has not reached the chain yet,
    /// oldest first.
    pub async fn list_exceptions_without_record(&self, limit: i64) -> Result<Vec<OutboxRecord>, OutboxError> {
        Ok(sqlx::query_as::<_, OutboxRecord>(
            "SELECT * FROM outbox WHERE status = ? AND exception_salt IS NOT NULL \
             AND exception_tx_id IS NULL ORDER BY updated_at ASC LIMIT ?",
        )
        .bind(status::EXCEPTION)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The promise tx ids of this node's rows that a settlement covered, in a
    /// stable order (the Settlement Reference record lists them).
    pub async fn promise_tx_ids_for_settlement(&self, settlement_id: &str) -> Result<Vec<String>, OutboxError> {
        Ok(sqlx::query_scalar(
            "SELECT promise_tx_id FROM outbox WHERE settlement_id = ? AND promise_tx_id IS NOT NULL \
             ORDER BY promise_tx_id",
        )
        .bind(settlement_id)
        .fetch_all(&self.pool)
        .await?)
    }

    async fn set_status(&self, id: &str, new_status: &str) -> Result<(), OutboxError> {
        let now = rfc3339(Utc::now());
        sqlx::query(
            "UPDATE outbox SET status = ?, updated_at = ? WHERE transaction_request_id = ?",
        )
        .bind(new_status)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

/// RFC3339 with second precision and a `Z` offset — stable and lexically
/// sortable in UTC.
fn rfc3339(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry<'a>(id: &'a str, payload: &'a str) -> NewEntry<'a> {
        NewEntry {
            transaction_request_id: id,
            // The OBP host the row belongs to.
            obp_host: "test-host-a:8080",
            bank_id: "ke.01.kcs",
            account_id: "acct-1",
            request_payload: payload,
            commitment_salt: "00112233445566778899aabbccddeeff",
        }
    }

    // A list shows only the rows of one bank on one OBP host.
    #[tokio::test]
    async fn list_is_scoped_to_one_bank_on_one_obp_host() {
        // An empty outbox.
        let store = OutboxStore::connect_in_memory().await.unwrap();
        // A row for bank ke.01.kcs on OBP host A.
        store.insert(entry("tr-on-a", "{}")).await.unwrap();
        // A row for the same node's bank on OBP host B, where it has another bank_id.
        store
            .insert(NewEntry {
                // Its own id.
                transaction_request_id: "tr-on-b",
                // OBP host B.
                obp_host: "test-host-b:8081",
                // The bank's id on OBP host B.
                bank_id: "hub.b",
                // Its corridor account there.
                account_id: "acct-b",
                // Any payload.
                request_payload: "{}",
                // Any salt.
                commitment_salt: "00112233445566778899aabbccddeeff",
            })
            .await
            .unwrap();
        // OBP host A's list.
        let on_a = store.list("test-host-a:8080", "ke.01.kcs", 10).await.unwrap();
        // Only the row made there.
        assert_eq!(on_a.iter().map(|rec| rec.transaction_request_id.as_str()).collect::<Vec<_>>(), vec!["tr-on-a"]);
        // OBP host B's list.
        let on_b = store.list("test-host-b:8081", "hub.b", 10).await.unwrap();
        // Only the row made there.
        assert_eq!(on_b.iter().map(|rec| rec.transaction_request_id.as_str()).collect::<Vec<_>>(), vec!["tr-on-b"]);
        // The right OBP host with another bank's id lists nothing.
        assert!(store.list("test-host-a:8080", "hub.b", 10).await.unwrap().is_empty());
    }

    // A settlement on one OBP host stamps only that OBP host's rows.
    #[tokio::test]
    async fn mark_settled_only_stamps_rows_on_its_own_obp_host() {
        // An empty outbox.
        let store = OutboxStore::connect_in_memory().await.unwrap();
        // A row on OBP host A.
        store.insert(entry("tr-on-a", "{}")).await.unwrap();
        // OBP-API A gave it this id.
        store.mark_submitted("tr-on-a", Some("obp-shared")).await.unwrap();
        // A settlement on OBP host B that happens to name the same OBP id.
        let stamped = store.mark_settled("test-host-b:8081", &["obp-shared".to_string()], "settle-b").await.unwrap();
        // Nothing on OBP host A is touched.
        assert_eq!(stamped, 0);
    }

    #[tokio::test]
    async fn insert_then_get_roundtrips_at_initiated() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        store
            .insert(entry("tr-1", r#"{"amount":"10"}"#))
            .await
            .unwrap();

        let rec = store.get("tr-1").await.unwrap().expect("row present");
        assert_eq!(rec.status, status::INITIATED);
        assert_eq!(rec.bank_id, "ke.01.kcs");
        assert_eq!(rec.request_payload, r#"{"amount":"10"}"#);
        assert_eq!(rec.commitment_salt, "00112233445566778899aabbccddeeff");
        assert_eq!(rec.attempt_count, 0);
        assert!(rec.last_attempted_at.is_none());
        assert!(rec.promise_tx_id.is_none());
    }

    #[tokio::test]
    async fn get_missing_returns_none() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        assert!(store.get("nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn duplicate_id_is_rejected() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        store.insert(entry("tr-dup", "{}")).await.unwrap();
        let err = store.insert(entry("tr-dup", "{}")).await;
        assert!(err.is_err(), "second insert of same id must fail");
    }

    #[tokio::test]
    async fn lifecycle_initiated_submitted_promise_written_reported() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        store.insert(entry("tr-2", "{}")).await.unwrap();

        store
            .mark_submitted("tr-2", Some("obp-tr-42"))
            .await
            .unwrap();
        let rec = store.get("tr-2").await.unwrap().unwrap();
        assert_eq!(rec.status, status::SUBMITTED);
        assert_eq!(rec.obp_transaction_request_id.as_deref(), Some("obp-tr-42"));

        store
            .mark_promise_written("tr-2", "txhash-abc", "cardano")
            .await
            .unwrap();
        let rec = store.get("tr-2").await.unwrap().unwrap();
        assert_eq!(rec.status, status::PROMISE_WRITTEN);
        assert_eq!(rec.promise_tx_id.as_deref(), Some("txhash-abc"));
        assert_eq!(rec.promise_blockchain.as_deref(), Some("cardano"));

        store.mark_reported("tr-2").await.unwrap();
        let rec = store.get("tr-2").await.unwrap().unwrap();
        assert_eq!(rec.status, status::REPORTED);
        assert_eq!(rec.obp_transaction_request_id.as_deref(), Some("obp-tr-42"));
    }

    #[tokio::test]
    async fn mark_submitted_without_obp_id_leaves_column_null() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        store.insert(entry("tr-noid", "{}")).await.unwrap();
        store.mark_submitted("tr-noid", None).await.unwrap();
        let rec = store.get("tr-noid").await.unwrap().unwrap();
        assert_eq!(rec.status, status::SUBMITTED);
        assert!(rec.obp_transaction_request_id.is_none());
    }

    #[tokio::test]
    async fn mark_exception_records_reason() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        store.insert(entry("tr-3", "{}")).await.unwrap();
        store
            .mark_exception("tr-3", "unroutable destination")
            .await
            .unwrap();

        let rec = store.get("tr-3").await.unwrap().unwrap();
        assert_eq!(rec.status, status::EXCEPTION);
        assert_eq!(
            rec.exception_reason.as_deref(),
            Some("unroutable destination")
        );
    }

    #[tokio::test]
    async fn record_attempt_bumps_count_and_stamps_time() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        store.insert(entry("tr-4", "{}")).await.unwrap();

        store.record_attempt("tr-4").await.unwrap();
        let rec = store.get("tr-4").await.unwrap().unwrap();
        assert_eq!(rec.attempt_count, 1);
        assert!(rec.last_attempted_at.is_some());

        store.record_attempt("tr-4").await.unwrap();
        assert_eq!(store.get("tr-4").await.unwrap().unwrap().attempt_count, 2);
    }

    #[tokio::test]
    async fn record_error_is_kept_until_the_next_attempt() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        store.insert(entry("tr-5", "{}")).await.unwrap();

        store.record_attempt("tr-5").await.unwrap();
        store.record_error("tr-5", "insufficient funds").await.unwrap();
        let rec = store.get("tr-5").await.unwrap().unwrap();
        assert_eq!(rec.last_error.as_deref(), Some("insufficient funds"));

        store.record_attempt("tr-5").await.unwrap();
        assert!(store.get("tr-5").await.unwrap().unwrap().last_error.is_none());
    }

    #[tokio::test]
    async fn claim_due_returns_unattempted_and_skips_terminal() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        store.insert(entry("due-1", "{}")).await.unwrap();
        store.insert(entry("unreported-1", "{}")).await.unwrap();
        store
            .mark_promise_written("unreported-1", "tx", "cardano")
            .await
            .unwrap();
        store.insert(entry("done-1", "{}")).await.unwrap();
        store
            .mark_promise_written("done-1", "tx", "cardano")
            .await
            .unwrap();
        store.mark_reported("done-1").await.unwrap();
        store.insert(entry("failed-1", "{}")).await.unwrap();
        store.mark_exception("failed-1", "nope").await.unwrap();

        // A far-future cutoff makes every non-terminal row "due". A
        // PROMISE_WRITTEN row still owes the report-back, so it is due;
        // REPORTED and EXCEPTION are terminal.
        let cutoff = Utc::now() + chrono::Duration::hours(1);
        let due = store.claim_due(cutoff, 10).await.unwrap();
        let ids: Vec<_> = due
            .iter()
            .map(|r| r.transaction_request_id.as_str())
            .collect();
        assert_eq!(ids, vec!["due-1", "unreported-1"], "non-terminal rows only");
    }

    #[tokio::test]
    async fn mark_settled_stamps_only_covered_unstamped_rows() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        for (id, obp_id) in [("tr-a", "obp-1"), ("tr-b", "obp-2"), ("tr-c", "obp-3")] {
            store.insert(entry(id, "{}")).await.unwrap();
            store.mark_submitted(id, Some(obp_id)).await.unwrap();
        }

        // The covered list carries OBP TR ids — including the other bank's,
        // which match no local row and are silently skipped.
        let covered = vec![
            "obp-1".to_string(),
            "obp-3".to_string(),
            "obp-theirs".to_string(),
        ];
        let stamped = store.mark_settled("test-host-a:8080", &covered, "settle-1").await.unwrap();
        assert_eq!(stamped, 2);

        let a = store.get("tr-a").await.unwrap().unwrap();
        assert_eq!(a.settlement_id.as_deref(), Some("settle-1"));
        let settled_at_first = a.settled_at.clone().expect("settled_at set");
        assert!(store
            .get("tr-b")
            .await
            .unwrap()
            .unwrap()
            .settlement_id
            .is_none());

        // Re-stamping (redelivered result / poll) is idempotent: no new rows,
        // original settled_at preserved.
        let again = store.mark_settled("test-host-a:8080", &covered, "settle-1").await.unwrap();
        assert_eq!(again, 0);
        assert_eq!(
            store.get("tr-a").await.unwrap().unwrap().settled_at,
            Some(settled_at_first)
        );

        // Empty list is a no-op (and must not produce `IN ()` SQL).
        assert_eq!(store.mark_settled("test-host-a:8080", &[], "settle-2").await.unwrap(), 0);
    }

    #[tokio::test]
    async fn schema_migration_adds_obp_tr_id_to_old_databases() {
        // A database created before the report-back step lacks the
        // obp_transaction_request_id column; init_schema must add it.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            r#"
            CREATE TABLE outbox (
                transaction_request_id TEXT PRIMARY KEY,
                status                 TEXT NOT NULL,
                bank_id                TEXT NOT NULL,
                account_id             TEXT NOT NULL,
                request_payload        TEXT NOT NULL,
                commitment_salt        TEXT NOT NULL,
                attempt_count          INTEGER NOT NULL DEFAULT 0,
                last_attempted_at      TEXT,
                promise_tx_id          TEXT,
                promise_blockchain     TEXT,
                exception_reason       TEXT,
                created_at             TEXT NOT NULL,
                updated_at             TEXT NOT NULL
            )
            "#,
        )
        .execute(&pool)
        .await
        .unwrap();

        OutboxStore::init_schema(&pool).await.unwrap();
        let store = OutboxStore { pool };
        store.insert(entry("tr-old", "{}")).await.unwrap();
        let rec = store.get("tr-old").await.unwrap().unwrap();
        assert!(rec.obp_transaction_request_id.is_none());
        // The settlement-linkage columns were added by the same migration.
        assert!(rec.settlement_id.is_none());
        assert!(rec.settled_at.is_none());
        store
            .mark_submitted("tr-old", Some("obp-old"))
            .await
            .unwrap();
        assert_eq!(
            store
                .mark_settled("test-host-a:8080", &["obp-old".into()], "s-1")
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn claim_due_respects_backoff_cutoff() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        store.insert(entry("recent", "{}")).await.unwrap();
        store.record_attempt("recent").await.unwrap();

        // Cutoff in the past: the just-attempted row is still backing off.
        let cutoff = Utc::now() - chrono::Duration::hours(1);
        let due = store.claim_due(cutoff, 10).await.unwrap();
        assert!(
            due.is_empty(),
            "row attempted after the cutoff must not be due"
        );
    }

    #[tokio::test]
    async fn duplicate_idempotency_key_is_rejected_as_such() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        let entry = |id: &'static str| NewEntry {
            transaction_request_id: id,
            // The OBP host the row belongs to.
            obp_host: "test-host-a:8080",
            bank_id: "b",
            account_id: "a",
            request_payload: "{}",
            commitment_salt: "s",
        };
        store.insert_with_idempotency_key(entry("tr-1"), "key-1").await.unwrap();
        let err = store.insert_with_idempotency_key(entry("tr-2"), "key-1").await.unwrap_err();
        assert!(matches!(err, OutboxError::DuplicateIdempotencyKey), "{err:?}");
        assert_eq!(
            store.get_by_idempotency_key("key-1").await.unwrap().unwrap().transaction_request_id,
            "tr-1"
        );
        // Rows without a key never collide with each other.
        store.insert(entry("tr-3")).await.unwrap();
        store.insert(entry("tr-4")).await.unwrap();
        assert!(store.get_by_idempotency_key("other").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn retention_purges_only_finished_rows_older_than_the_cutoff() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        for id in ["old-exc", "new-exc", "old-settled", "old-unsettled", "old-initiated"] {
            store
                .insert(NewEntry {
                    transaction_request_id: id,
                    // The OBP host the row belongs to.
                    obp_host: "test-host-a:8080",
                    bank_id: "b",
                    account_id: "a",
                    request_payload: "{}",
                    commitment_salt: "s",
                })
                .await
                .unwrap();
        }
        for id in ["old-exc", "new-exc"] {
            store.mark_exception(id, "gave up").await.unwrap();
        }
        for id in ["old-settled", "old-unsettled"] {
            store.mark_submitted(id, Some(&format!("obp-{id}"))).await.unwrap();
            store.mark_promise_written(id, "tx", "mock").await.unwrap();
            store.mark_reported(id).await.unwrap();
        }
        store.mark_settled("test-host-a:8080", &["obp-old-settled".into()], "settle-1").await.unwrap();
        for id in ["old-exc", "old-settled", "old-unsettled", "old-initiated"] {
            store.backdate(id, "2020-01-01T00:00:00Z").await.unwrap();
        }

        let gone = store.purge_finished_before("2025-01-01T00:00:00Z").await.unwrap();
        assert_eq!(gone, 2);
        assert!(store.get("old-exc").await.unwrap().is_none());
        assert!(store.get("old-settled").await.unwrap().is_none());
        assert!(store.get("new-exc").await.unwrap().is_some(), "recent exception kept");
        assert!(store.get("old-unsettled").await.unwrap().is_some(), "unsettled REPORTED kept");
        assert!(store.get("old-initiated").await.unwrap().is_some(), "in-flight row kept");
    }

    #[tokio::test]
    async fn obp_status_is_recorded_by_obp_id_then_by_local_id() {
        let store = OutboxStore::connect_in_memory().await.unwrap();
        for id in ["tr-a", "tr-b"] {
            store
                .insert(NewEntry {
                    transaction_request_id: id,
                    // The OBP host the row belongs to.
                    obp_host: "test-host-a:8080",
                    bank_id: "b",
                    account_id: "a",
                    request_payload: "{}",
                    commitment_salt: "s",
                })
                .await
                .unwrap();
        }
        store.mark_submitted("tr-a", Some("obp-a")).await.unwrap();

        assert!(store.record_obp_status("obp-a", "COMPLETED").await.unwrap());
        let a = store.get("tr-a").await.unwrap().unwrap();
        assert_eq!(a.obp_status.as_deref(), Some("COMPLETED"));
        assert!(a.obp_status_at.is_some());
        assert_eq!(a.status, status::SUBMITTED, "the node's own lifecycle is untouched");

        assert!(store.record_obp_status("tr-b", "REJECTED").await.unwrap(), "falls back to the local id");
        assert_eq!(store.get("tr-b").await.unwrap().unwrap().obp_status.as_deref(), Some("REJECTED"));

        assert!(!store.record_obp_status("nope", "X").await.unwrap());
    }
}
