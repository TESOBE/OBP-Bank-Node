// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! The observer's own SQLite file: the records it has read from the chain and where it got to. It holds only what is on the public chain, so it can be deleted at any time and rebuilt by reading the chain again.

// Wallet summaries are gathered in a map, kept in address order.
use std::collections::BTreeMap;
// Opening a file or an in-memory database.
use std::str::FromStr;

// Answers are served as JSON.
use serde::{Deserialize, Serialize};
// SQLite through sqlx.
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
// Reading columns, and the pool type.
use sqlx::{Row, SqlitePool};

// The records this file keeps.
use crate::record::{Block, ChainRecord};

// A block the reader has processed, kept to carry on from after a restart.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Point {
    // The block's slot.
    pub slot: u64,
    // The block's id.
    pub id: String,
}

// Which records to list.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RecordFilter {
    // Only this kind.
    pub kind: Option<String>,
    // Only records this wallet sent or received.
    pub wallet: Option<String>,
    // Only records in blocks before this slot, for paging back.
    pub before_slot: Option<u64>,
    // How many, at most.
    pub limit: Option<u32>,
}

// What the chain shows about one wallet.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct WalletSummary {
    // The wallet's address.
    pub address: String,
    // The first and last slot it signed a record in.
    pub first_slot: Option<u64>,
    // See first_slot.
    pub last_slot: Option<u64>,
    // How many records it signed, by kind.
    pub signed: BTreeMap<String, u64>,
    // How many ADA settlements it received.
    pub settlements_received: u64,
    // The ADA they paid it, in lovelace.
    pub lovelace_received: u64,
    // The ADA it paid in ADA settlements, in lovelace.
    pub lovelace_sent: u64,
    // What its latest record left in its wallet, in lovelace.
    pub latest_left_lovelace: Option<u64>,
}

// ADA settlements from one wallet to another.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Flow {
    // The paying wallet.
    pub from: String,
    // The wallet paid.
    pub to: String,
    // How many settlements.
    pub count: u64,
    // Their total, in lovelace.
    pub lovelace: u64,
}

// One introduction: a wallet paying another the minimum, with only a fingerprint of the details.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Introduction {
    // Its transaction.
    pub tx_id: String,
    // The slot of its block.
    pub slot: u64,
    // The introducing wallet.
    pub from: String,
    // The wallet introduced to.
    pub to: String,
}

// Records of one kind that one wallet signed in one block-time day.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WalletDayCount {
    // The day, YYYY-MM-DD in UTC.
    pub day: String,
    // The wallet that signed them.
    pub wallet: String,
    // How many.
    pub count: u64,
}

// The observer's SQLite file.
#[derive(Clone)]
pub struct Store {
    // A small pool of connections.
    pool: SqlitePool,
}

// The most records one request may list.
const MAX_LIMIT: u32 = 500;

impl Store {
    // Open (or create) the file at this path; "sqlite::memory:" gives a database that lives only as long as the process.
    pub async fn open(path: &str) -> anyhow::Result<Self> {
        // An in-memory database is one connection's own, so the pool must keep exactly one.
        let in_memory = path.contains(":memory:");
        // A file path becomes a sqlite URL.
        let url = if path.starts_with("sqlite:") { path.to_string() } else { format!("sqlite://{path}") };
        // Create the file if needed; WAL and NORMAL keep writes quick while the chain is read.
        let options = SqliteConnectOptions::from_str(&url)?.create_if_missing(true).journal_mode(SqliteJournalMode::Wal).synchronous(SqliteSynchronous::Normal);
        // One connection in memory, a few on disk.
        let pool = SqlitePoolOptions::new().max_connections(if in_memory { 1 } else { 4 }).connect_with(options).await?;
        // Wrap the pool.
        let store = Self { pool };
        // Make the tables.
        store.create_tables().await?;
        // Ready.
        Ok(store)
    }

    // Make the tables if they are not there yet.
    async fn create_tables(&self) -> anyhow::Result<()> {
        // Each record, with the columns we search on, and the whole record as JSON.
        sqlx::query("CREATE TABLE IF NOT EXISTS records (tx_id TEXT PRIMARY KEY, slot INTEGER NOT NULL, kind TEXT NOT NULL, sender TEXT, recipient TEXT, lovelace_sent INTEGER, record TEXT NOT NULL)").execute(&self.pool).await?;
        // Listing goes newest first.
        sqlx::query("CREATE INDEX IF NOT EXISTS records_slot ON records (slot)").execute(&self.pool).await?;
        // Wallet pages look records up by sender.
        sqlx::query("CREATE INDEX IF NOT EXISTS records_sender ON records (sender)").execute(&self.pool).await?;
        // And by recipient.
        sqlx::query("CREATE INDEX IF NOT EXISTS records_recipient ON records (recipient)").execute(&self.pool).await?;
        // Where the reader got to: one row.
        sqlx::query("CREATE TABLE IF NOT EXISTS cursor (id INTEGER PRIMARY KEY CHECK (id = 1), points TEXT NOT NULL, height INTEGER)").execute(&self.pool).await?;
        // Done.
        Ok(())
    }

    // Keep a block's records and the reader's latest points, together.
    pub async fn save_block(&self, block: &Block, points: &[Point]) -> anyhow::Result<()> {
        // One transaction, so records and points never disagree.
        let mut transaction = self.pool.begin().await?;
        // Each record in the block.
        for record in &block.records {
            // Insert it, or replace it when a block is read again after a restart.
            sqlx::query("INSERT OR REPLACE INTO records (tx_id, slot, kind, sender, recipient, lovelace_sent, record) VALUES (?, ?, ?, ?, ?, ?, ?)")
                // The columns we search on.
                .bind(&record.tx_id).bind(record.slot as i64).bind(&record.kind).bind(&record.sender).bind(&record.recipient).bind(record.lovelace_sent.map(|lovelace| lovelace as i64))
                // The whole record.
                .bind(serde_json::to_string(record)?)
                // Run it in the transaction.
                .execute(&mut *transaction).await?;
        }
        // The points to carry on from, and the height reached.
        sqlx::query("INSERT OR REPLACE INTO cursor (id, points, height) VALUES (1, ?, ?)").bind(serde_json::to_string(points)?).bind(block.height as i64).execute(&mut *transaction).await?;
        // Make both stick.
        transaction.commit().await?;
        // Done.
        Ok(())
    }

    // The chain rolled back: forget records after this slot (all of them for None), and keep these points.
    pub async fn roll_back(&self, slot: Option<u64>, points: &[Point]) -> anyhow::Result<()> {
        // One transaction again.
        let mut transaction = self.pool.begin().await?;
        // Records in blocks that are no longer on the chain.
        sqlx::query("DELETE FROM records WHERE slot > ?").bind(slot.map(|slot| slot as i64).unwrap_or(-1)).execute(&mut *transaction).await?;
        // The points still on the chain; the height is unknown until the next block.
        sqlx::query("INSERT OR REPLACE INTO cursor (id, points, height) VALUES (1, ?, NULL)").bind(serde_json::to_string(points)?).execute(&mut *transaction).await?;
        // Make both stick.
        transaction.commit().await?;
        // Done.
        Ok(())
    }

    // Keep these points without touching the records.
    pub async fn save_points(&self, points: &[Point]) -> anyhow::Result<()> {
        // Replace the one row.
        sqlx::query("INSERT OR REPLACE INTO cursor (id, points, height) VALUES (1, ?, NULL)").bind(serde_json::to_string(points)?).execute(&self.pool).await?;
        // Done.
        Ok(())
    }

    // The points to carry on from, oldest first, and the height reached.
    pub async fn cursor(&self) -> anyhow::Result<(Vec<Point>, Option<u64>)> {
        // The one row, if there is one.
        let row = sqlx::query("SELECT points, height FROM cursor WHERE id = 1").fetch_optional(&self.pool).await?;
        // No row: nothing read yet.
        let Some(row) = row else { return Ok((Vec::new(), None)) };
        // The points.
        let points: Vec<Point> = serde_json::from_str(&row.get::<String, _>("points"))?;
        // The height.
        let height = row.get::<Option<i64>, _>("height").map(|height| height as u64);
        // Both.
        Ok((points, height))
    }

    // Records, newest first.
    pub async fn records(&self, filter: &RecordFilter) -> anyhow::Result<Vec<ChainRecord>> {
        // At most MAX_LIMIT, 100 by default.
        let limit = filter.limit.unwrap_or(100).min(MAX_LIMIT) as i64;
        // Each filter is skipped when it is NULL.
        let rows = sqlx::query("SELECT record FROM records WHERE (?1 IS NULL OR kind = ?1) AND (?2 IS NULL OR sender = ?2 OR recipient = ?2) AND (?3 IS NULL OR slot < ?3) ORDER BY slot DESC, tx_id LIMIT ?4")
            // The filters, in order.
            .bind(&filter.kind).bind(&filter.wallet).bind(filter.before_slot.map(|slot| slot as i64)).bind(limit)
            // All matching rows.
            .fetch_all(&self.pool).await?;
        // Each row's JSON back into a record.
        rows.iter().map(|row| Ok(serde_json::from_str(&row.get::<String, _>("record"))?)).collect()
    }

    // One record by transaction id.
    pub async fn record(&self, tx_id: &str) -> anyhow::Result<Option<ChainRecord>> {
        // Ids are stored as Ogmios gives them: lower case.
        let row = sqlx::query("SELECT record FROM records WHERE tx_id = ?").bind(tx_id.to_lowercase()).fetch_optional(&self.pool).await?;
        // Decode it if it is there.
        row.map(|row| Ok(serde_json::from_str(&row.get::<String, _>("record"))?)).transpose()
    }

    // How many records there are of each kind.
    pub async fn counts(&self) -> anyhow::Result<BTreeMap<String, u64>> {
        // Count by kind.
        let rows = sqlx::query("SELECT kind, COUNT(*) AS count FROM records GROUP BY kind").fetch_all(&self.pool).await?;
        // Into a map.
        Ok(rows.iter().map(|row| (row.get::<String, _>("kind"), row.get::<i64, _>("count") as u64)).collect())
    }

    // Every wallet that signed or received a record.
    pub async fn wallets(&self) -> anyhow::Result<Vec<WalletSummary>> {
        // Gather by address.
        let mut wallets: BTreeMap<String, WalletSummary> = BTreeMap::new();
        // What each wallet signed, by kind.
        let signed = sqlx::query("SELECT sender, kind, COUNT(*) AS count, MIN(slot) AS first, MAX(slot) AS last, SUM(COALESCE(lovelace_sent, 0)) AS sent FROM records WHERE sender IS NOT NULL GROUP BY sender, kind").fetch_all(&self.pool).await?;
        // Each row adds to its wallet.
        for row in &signed {
            // The wallet.
            let address: String = row.get("sender");
            // Its summary so far.
            let wallet = wallets.entry(address.clone()).or_insert_with(|| WalletSummary { address, ..Default::default() });
            // The count of this kind.
            wallet.signed.insert(row.get("kind"), row.get::<i64, _>("count") as u64);
            // The earliest slot of any kind.
            let first = row.get::<i64, _>("first") as u64;
            // Keep the smaller.
            wallet.first_slot = Some(wallet.first_slot.map_or(first, |known| known.min(first)));
            // The latest slot of any kind.
            let last = row.get::<i64, _>("last") as u64;
            // Keep the larger.
            wallet.last_slot = Some(wallet.last_slot.map_or(last, |known| known.max(last)));
            // ADA it paid other wallets.
            wallet.lovelace_sent += row.get::<i64, _>("sent") as u64;
        }
        // What each wallet received in ADA settlements.
        let received = sqlx::query("SELECT recipient, COUNT(*) AS count, SUM(COALESCE(lovelace_sent, 0)) AS lovelace FROM records WHERE kind = 'ada_settlement' AND recipient IS NOT NULL GROUP BY recipient").fetch_all(&self.pool).await?;
        // Each row adds to its wallet.
        for row in &received {
            // The wallet.
            let address: String = row.get("recipient");
            // Its summary so far.
            let wallet = wallets.entry(address.clone()).or_insert_with(|| WalletSummary { address, ..Default::default() });
            // How many settlements it received.
            wallet.settlements_received = row.get::<i64, _>("count") as u64;
            // For how much.
            wallet.lovelace_received = row.get::<i64, _>("lovelace") as u64;
        }
        // A wallet that has only ever been introduced to is still a wallet the public can see.
        let introduced: Vec<String> = sqlx::query_scalar("SELECT DISTINCT recipient FROM records WHERE kind = 'introduction' AND recipient IS NOT NULL").fetch_all(&self.pool).await?;
        // Each gets an entry if it has none.
        for address in introduced {
            // With nothing signed or received.
            wallets.entry(address.clone()).or_insert_with(|| WalletSummary { address, ..Default::default() });
        }
        // Each wallet's latest record shows what it had left.
        for wallet in wallets.values_mut() {
            // The latest record the wallet signed.
            let latest = self.records(&RecordFilter { wallet: Some(wallet.address.clone()), limit: Some(20), ..Default::default() }).await?;
            // The newest one it sent, rather than received.
            wallet.latest_left_lovelace = latest.iter().find(|record| record.sender.as_deref() == Some(wallet.address.as_str())).and_then(|record| record.sender_left_lovelace);
        }
        // In address order.
        Ok(wallets.into_values().collect())
    }

    // ADA settlements grouped by payer and payee.
    pub async fn flows(&self) -> anyhow::Result<Vec<Flow>> {
        // Group the settlements.
        let rows = sqlx::query("SELECT sender, recipient, COUNT(*) AS count, SUM(COALESCE(lovelace_sent, 0)) AS lovelace FROM records WHERE kind = 'ada_settlement' AND sender IS NOT NULL AND recipient IS NOT NULL GROUP BY sender, recipient ORDER BY count DESC").fetch_all(&self.pool).await?;
        // Into flows.
        Ok(rows.iter().map(|row| Flow { from: row.get("sender"), to: row.get("recipient"), count: row.get::<i64, _>("count") as u64, lovelace: row.get::<i64, _>("lovelace") as u64 }).collect())
    }

    // Every introduction, oldest first: which wallet introduced itself to which, and when.
    pub async fn introductions(&self) -> anyhow::Result<Vec<Introduction>> {
        // Introductions with both wallets known.
        let rows = sqlx::query("SELECT tx_id, slot, sender, recipient FROM records WHERE kind = 'introduction' AND sender IS NOT NULL AND recipient IS NOT NULL ORDER BY slot, tx_id").fetch_all(&self.pool).await?;
        // Into introductions.
        Ok(rows.iter().map(|row| Introduction { tx_id: row.get("tx_id"), slot: row.get::<i64, _>("slot") as u64, from: row.get("sender"), to: row.get("recipient") }).collect())
    }

    // Records of one kind per day and signing wallet, by block time, for a network whose slot 0 was at this Unix time.
    pub async fn days_by_wallet(&self, kind: &str, slot_zero_unix: i64) -> anyhow::Result<Vec<WalletDayCount>> {
        // Group by day and sender.
        let rows = sqlx::query("SELECT date(slot + ?, 'unixepoch') AS day, sender, COUNT(*) AS count FROM records WHERE kind = ? AND sender IS NOT NULL GROUP BY day, sender ORDER BY day, sender").bind(slot_zero_unix).bind(kind).fetch_all(&self.pool).await?;
        // Into counts.
        Ok(rows.iter().map(|row| WalletDayCount { day: row.get("day"), wallet: row.get("sender"), count: row.get::<i64, _>("count") as u64 }).collect())
    }
}

#[cfg(test)]
mod tests {
    // The store under test.
    use super::*;
    // Records to store.
    use crate::record::Output;

    // A record of this kind, from one wallet, in a block at this slot.
    pub(crate) fn record(tx_id: &str, slot: u64, kind: &str, sender: &str, recipient: Option<&str>, lovelace_sent: Option<u64>) -> ChainRecord {
        // Only the fields the store searches on matter here.
        ChainRecord {
            // The id.
            tx_id: tx_id.into(),
            // The slot.
            slot,
            // A height to go with it.
            height: slot,
            // A block id to go with it.
            block_id: format!("block-{slot}"),
            // No time needed.
            block_time: None,
            // The kind.
            kind: kind.into(),
            // A schema tag.
            schema: format!("test.{kind}"),
            // No commitment needed.
            commitment: None,
            // No timestamp needed.
            node_timestamp: None,
            // No key needed.
            idempotency_key: None,
            // The signer.
            sender: Some(sender.into()),
            // No key needed.
            signer_key: None,
            // Who was paid.
            recipient: recipient.map(str::to_string),
            // How much.
            lovelace_sent,
            // What was left: the slot, so the test can tell records apart.
            sender_left_lovelace: Some(slot * 1000),
            // No fee needed.
            fee_lovelace: None,
            // One output back to the sender.
            outputs: vec![Output { address: sender.into(), lovelace: 1 }],
            // No metadata needed.
            metadata: serde_json::Value::Null,
        }
    }

    // A block at this slot holding these records.
    fn block(slot: u64, records: Vec<ChainRecord>) -> Block {
        // Ids and heights follow the slot.
        Block { id: format!("block-{slot}"), slot, height: slot, records }
    }

    // Records are kept, summed per wallet and per flow, and rolled back.
    #[tokio::test]
    async fn records_are_summed_and_rolled_back() {
        // A fresh database.
        let store = Store::open("sqlite::memory:").await.unwrap();
        // Bank A promises twice and settles with bank B once.
        store.save_block(&block(10, vec![record("p1", 10, "promise", "addr_a", None, None)]), &[Point { slot: 10, id: "block-10".into() }]).await.unwrap();
        // The second promise and the settlement.
        store.save_block(&block(20, vec![record("p2", 20, "promise", "addr_a", None, None), record("s1", 20, "ada_settlement", "addr_a", Some("addr_b"), Some(5_000_000))]), &[Point { slot: 20, id: "block-20".into() }]).await.unwrap();
        // Three records.
        assert_eq!(store.records(&RecordFilter::default()).await.unwrap().len(), 3);
        // Bank B's wallet sees the one it received.
        assert_eq!(store.records(&RecordFilter { wallet: Some("addr_b".into()), ..Default::default() }).await.unwrap().len(), 1);
        // The wallets.
        let wallets = store.wallets().await.unwrap();
        // Bank A comes first.
        assert_eq!(wallets[0].address, "addr_a");
        // It signed two promises.
        assert_eq!(wallets[0].signed.get("promise"), Some(&2));
        // It paid 5 ADA.
        assert_eq!(wallets[0].lovelace_sent, 5_000_000);
        // Its latest record left what the test record says.
        assert_eq!(wallets[0].latest_left_lovelace, Some(20_000));
        // Bank B received 5 ADA.
        assert_eq!((wallets[1].settlements_received, wallets[1].lovelace_received), (1, 5_000_000));
        // Both promises were in the first day after slot 0, by bank A.
        assert_eq!(store.days_by_wallet("promise", 0).await.unwrap(), vec![WalletDayCount { day: "1970-01-01".into(), wallet: "addr_a".into(), count: 2 }]);
        // No introductions yet.
        assert!(store.introductions().await.unwrap().is_empty());
        // Bank C introduces itself to bank A.
        store.save_block(&block(30, vec![record("i1", 30, "introduction", "addr_c", Some("addr_a"), None)]), &[Point { slot: 30, id: "block-30".into() }]).await.unwrap();
        // It is listed, from C to A.
        assert_eq!(store.introductions().await.unwrap(), vec![Introduction { tx_id: "i1".into(), slot: 30, from: "addr_c".into(), to: "addr_a".into() }]);
        // Wallets A, B and C: B has signed nothing, but received a settlement.
        assert_eq!(store.wallets().await.unwrap().len(), 3);
        // Take the introduction away again for the checks below.
        store.roll_back(Some(20), &[Point { slot: 20, id: "block-20".into() }]).await.unwrap();
        // One flow from A to B.
        assert_eq!(store.flows().await.unwrap(), vec![Flow { from: "addr_a".into(), to: "addr_b".into(), count: 1, lovelace: 5_000_000 }]);
        // The chain rolls back past slot 20.
        store.roll_back(Some(15), &[Point { slot: 10, id: "block-10".into() }]).await.unwrap();
        // Only the first promise is left.
        assert_eq!(store.records(&RecordFilter::default()).await.unwrap().iter().map(|record| record.tx_id.as_str()).collect::<Vec<_>>(), vec!["p1"]);
        // The cursor is back at slot 10.
        assert_eq!(store.cursor().await.unwrap().0, vec![Point { slot: 10, id: "block-10".into() }]);
    }
}
