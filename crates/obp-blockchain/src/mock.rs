// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! In-memory backend for tests and offline development.
//!
//! Writes deterministic SHA-256-derived tx IDs and records every call.

// Records put in by tests, by transaction id.
use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use sha2::{Digest, Sha256};

use crate::{
    BlockchainBackend, ConfirmationStatus, ExceptionRecord, OnChainRecord, PromiseRecord, Result,
    SettlementRecord, TxReference,
};

#[derive(Debug, Default)]
pub struct MockBackend {
    writes: Mutex<Vec<TxReference>>,
    kinds: Mutex<Vec<&'static str>>,
    // Records find_record answers with, keyed by lowercase transaction id.
    records: Mutex<HashMap<String, OnChainRecord>>,
    // Introductions written, as (paid to, commitment).
    introductions: Mutex<Vec<(String, String)>>,
}

// The mock node's own wallet address.
pub const MOCK_WALLET: &str = "addr_test1mock_wallet";

impl MockBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot every TxReference returned so far. Test-only helper.
    pub fn writes(&self) -> Vec<TxReference> {
        self.writes.lock().expect("mock backend mutex poisoned").clone()
    }

    /// The kind of every write so far, in order: `promise`, `settlement` or
    /// `exception`.
    pub fn written_kinds(&self) -> Vec<&'static str> {
        self.kinds.lock().expect("mock backend mutex poisoned").clone()
    }

    // Make find_record answer with this record for this transaction. Test-only helper: a real chain is read, not filled in.
    pub fn put_record(&self, tx_id: &str, record: OnChainRecord) {
        // Keyed by lowercase id, as chain ids compare.
        self.records.lock().expect("mutex poisoned").insert(tx_id.to_lowercase(), record);
    }

    // Every introduction written so far, as (paid to, commitment). Test-only helper.
    pub fn written_introductions(&self) -> Vec<(String, String)> {
        // A copy.
        self.introductions.lock().expect("mutex poisoned").clone()
    }

    fn record(&self, kind: &'static str, r: &TxReference) {
        self.writes.lock().expect("mutex poisoned").push(r.clone());
        self.kinds.lock().expect("mutex poisoned").push(kind);
    }
}

fn make_ref(kind: &str, id: &str) -> TxReference {
    let mut h = Sha256::new();
    h.update(kind.as_bytes());
    h.update(b":");
    h.update(id.as_bytes());
    TxReference {
        chain: "mock".into(),
        tx_id: format!("{:x}", h.finalize()),
        submitted_at: chrono::Utc::now(),
    }
}

#[async_trait]
impl BlockchainBackend for MockBackend {
    async fn write_promise(&self, p: &PromiseRecord) -> Result<TxReference> {
        let r = make_ref("promise", &p.commitment);
        self.record("promise", &r);
        Ok(r)
    }

    async fn write_settlement(&self, s: &SettlementRecord, salt: &[u8]) -> Result<TxReference> {
        let r = make_ref("settlement", &s.commit_v1(salt));
        self.record("settlement", &r);
        Ok(r)
    }

    async fn write_exception(&self, e: &ExceptionRecord, salt: &[u8]) -> Result<TxReference> {
        let r = make_ref("exception", &e.commit_v1(salt));
        self.record("exception", &r);
        Ok(r)
    }

    async fn confirm(&self, _r: &TxReference) -> Result<ConfirmationStatus> {
        Ok(ConfirmationStatus::Confirmed { depth: 1 })
    }

    // Records the introduction and returns a deterministic transaction id.
    async fn write_introduction(&self, to_address: &str, commitment: &str) -> Result<TxReference> {
        // An id from the commitment.
        let r = make_ref("introduction", commitment);
        // Kept like any write.
        self.record("introduction", &r);
        // And as an introduction.
        self.introductions.lock().expect("mutex poisoned").push((to_address.to_string(), commitment.to_string()));
        // The reference.
        Ok(r)
    }

    // The mock wallet.
    fn wallet_address(&self) -> Option<String> {
        // Always the same.
        Some(MOCK_WALLET.to_string())
    }

    // The put-in records of this schema paid to the mock wallet.
    async fn records_paid_to_me(&self, schema: &str) -> Result<Vec<(String, OnChainRecord)>> {
        // Filter the put-in records.
        let mut found: Vec<(String, OnChainRecord)> = self.records.lock().expect("mutex poisoned").iter().filter(|(_, record)| record.schema == schema && record.paid_to == MOCK_WALLET).map(|(tx_id, record)| (tx_id.clone(), record.clone())).collect();
        // In a stable order.
        found.sort_by(|a, b| a.0.cmp(&b.0));
        // The list.
        Ok(found)
    }

    // Only records a test put in: a mock chain has nobody else's records.
    async fn find_record(&self, tx_id: &str) -> Result<Option<OnChainRecord>> {
        // Look it up by lowercase id.
        Ok(self.records.lock().expect("mutex poisoned").get(&tx_id.to_lowercase()).cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn sample_promise(id: &str) -> PromiseRecord {
        // The id stands in for the cleartext instruction; same id ⇒ same
        // commitment ⇒ same deterministic mock tx id.
        PromiseRecord::commit_v1(id.as_bytes(), b"test-salt", Utc::now())
    }

    #[tokio::test]
    async fn promise_writes_are_content_deterministic() {
        let c = MockBackend::new();
        let r1 = c.write_promise(&sample_promise("tr-1")).await.unwrap();
        let r2 = c.write_promise(&sample_promise("tr-1")).await.unwrap();
        let r3 = c.write_promise(&sample_promise("tr-2")).await.unwrap();
        assert_eq!(r1.tx_id, r2.tx_id, "same input must produce same tx_id");
        assert_ne!(r1.tx_id, r3.tx_id, "different input must produce different tx_id");
    }

    #[tokio::test]
    async fn writes_are_recorded() {
        let c = MockBackend::new();
        c.write_promise(&sample_promise("a")).await.unwrap();
        c.write_promise(&sample_promise("b")).await.unwrap();
        assert_eq!(c.writes().len(), 2);
    }

    #[tokio::test]
    async fn confirm_returns_confirmed() {
        let c = MockBackend::new();
        let r = c.write_promise(&sample_promise("a")).await.unwrap();
        let status = c.confirm(&r).await.unwrap();
        assert_eq!(status, ConfirmationStatus::Confirmed { depth: 1 });
    }
}
