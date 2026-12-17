// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Settlement capacity: can this bank pay what it owes, with what its settlement rail holds?
//!
//! A node pays every settlement from one account on its settlement rail (for Cardano, its wallet), whichever OBP host instructs it, so capacity is worked out for the whole node.
//!
//! What it owes is listed in two kinds:
//!
//! * `instructed`: settlements OBP-API has instructed this node to pay and it has not paid yet (still SETTLING, or in ERROR). These are certain.
//! * `unsettled`: this node's outgoing payments that no settlement has covered yet, added up per OBP host, bank, other bank and currency. This is an upper bound: OBP-API settles the net of both directions, and the node does not know what the other bank has sent it.
//!
//! The balance is read in the background, because reading it can take a minute or more (a Cardano wallet lookup scans the whole UTxO set). It is read again after the refresh interval, and as soon as the node has broadcast a settlement payment. Rates are cached for the same interval. The report is an estimate: each amount needed carries a buffer for the rate moving before settlement locks it. It only informs; nothing here stops a settlement.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use obp_blockchain::settlement::{FxQuote, RailAmount, SettlementBackend};
use serde::Serialize;
use tokio::sync::{Mutex, RwLock};
use tracing::{info, warn};

use crate::interface_c::router::parse_minor_units;
use crate::outbox::{OutboxError, OutboxStore};
use crate::rest::types::InitiateRequest;
use crate::settlement_store::SettlementStore;

// How often the background job checks whether the balance needs reading again.
const CHECK_EVERY: Duration = Duration::from_secs(30);

// The last reading of the settlement account's balance.
#[derive(Debug, Clone, Default)]
struct BalanceReading {
    // What the account held, when a reading has succeeded.
    amount: Option<RailAmount>,
    // When that reading was taken.
    as_of: Option<DateTime<Utc>>,
    // Why the latest attempt failed, cleared by the next success.
    error: Option<String>,
}

// Keeps the settlement account's balance and the rates up to date, and builds the capacity report.
pub struct SettlementCapacity {
    // The settlement rail, when the node has one.
    backend: Option<Arc<dyn SettlementBackend>>,
    // The settlements this node has been instructed to pay.
    settlements: SettlementStore,
    // The node's outgoing payments.
    outbox: OutboxStore,
    // The last balance reading.
    balance: RwLock<BalanceReading>,
    // The latest rate per currency, and when it was fetched.
    rates: Mutex<HashMap<String, (FxQuote, Instant)>>,
    // The buffer added to each amount needed, in percent, for the rate moving before settlement.
    buffer_percent: u32,
    // How old a balance reading or a rate may get before it is fetched again.
    refresh_every: Duration,
}

impl SettlementCapacity {
    // Capacity for a node with this settlement rail (None for a node with none), these stores, this buffer and this refresh interval.
    pub fn new(
        backend: Option<Arc<dyn SettlementBackend>>,
        settlements: SettlementStore,
        outbox: OutboxStore,
        buffer_percent: u32,
        refresh_every: Duration,
    ) -> Self {
        // Nothing read yet.
        Self {
            // The rail.
            backend,
            // The settlement store.
            settlements,
            // The outbox.
            outbox,
            // No reading yet.
            balance: RwLock::new(BalanceReading::default()),
            // No rates yet.
            rates: Mutex::new(HashMap::new()),
            // The buffer.
            buffer_percent,
            // The interval.
            refresh_every,
        }
    }

    // Start the background job that keeps the balance up to date. Does nothing for a node with no settlement rail.
    pub fn spawn_refresher(self: &Arc<Self>) {
        // No rail, no balance to read.
        if self.backend.is_none() {
            // Nothing to start.
            return;
        }
        // The job holds its own reference.
        let capacity = Arc::clone(self);
        // Run in the background for as long as the node runs.
        tokio::spawn(async move {
            // Check, read if needed, wait, and again.
            loop {
                // Read the balance when the last reading is missing or out of date.
                if capacity.balance_is_due().await {
                    // Read it now.
                    capacity.read_balance().await;
                }
                // Wait before checking again.
                tokio::time::sleep(CHECK_EVERY).await;
            }
        });
    }

    // True when there is no reading yet, the last one is older than the refresh interval, or the node has broadcast a settlement payment since it was taken.
    async fn balance_is_due(&self) -> bool {
        // When the last good reading was taken.
        let as_of = self.balance.read().await.as_of;
        // Never read: due.
        let Some(as_of) = as_of else {
            // Read it.
            return true;
        };
        // How old the reading is.
        let age = Utc::now().signed_duration_since(as_of).to_std().unwrap_or_default();
        // Older than the interval: due.
        if age >= self.refresh_every {
            // Read it.
            return true;
        }
        // When the node last broadcast a settlement payment.
        match self.settlements.last_paid_at().await {
            // A payment after the reading makes it out of date.
            Ok(Some(paid_at)) => DateTime::parse_from_rfc3339(&paid_at)
                // As UTC.
                .map(|paid_at| paid_at.with_timezone(&Utc) > as_of)
                // An unreadable time does not force a reading.
                .unwrap_or(false),
            // No payment, or the store could not say: not due.
            _ => false,
        }
    }

    // Read the balance from the rail and keep it. A failure keeps the previous reading and records why.
    async fn read_balance(&self) {
        // The rail; the refresher only runs when there is one.
        let Some(backend) = &self.backend else {
            // Nothing to read.
            return;
        };
        // When the reading started, so the time stays honest however long it takes.
        let started = Utc::now();
        // Ask the rail.
        match backend.balance().await {
            // A reading.
            Ok(Some(amount)) => {
                // Say what was read.
                info!(asset = %amount.asset, balance = %amount.to_decimal_string(), "settlement account balance read");
                // Keep it.
                *self.balance.write().await = BalanceReading { amount: Some(amount), as_of: Some(started), error: None };
            }
            // The rail cannot tell: nothing to keep.
            Ok(None) => {}
            // A failure: keep the old reading, note why.
            Err(e) => {
                // Say so in the log.
                warn!(error = %e, "could not read the settlement account balance");
                // Keep the old reading with the reason.
                self.balance.write().await.error = Some(e.to_string());
            }
        }
    }

    // The rate for `currency`, from the cache while it is fresh. On a failed fetch the last rate is used if there is one, with the reason.
    async fn rate(&self, currency: &str) -> (Option<FxQuote>, Option<String>) {
        // The rail; without one there is no rate.
        let Some(backend) = &self.backend else {
            // No rate, no reason to give.
            return (None, None);
        };
        // One fetch at a time, so a page polling every few seconds cannot start many.
        let mut rates = self.rates.lock().await;
        // A cached rate young enough is used as it is.
        if let Some((quote, fetched)) = rates.get(currency) {
            // Still fresh.
            if fetched.elapsed() < self.refresh_every {
                // Use it.
                return (Some(quote.clone()), None);
            }
        }
        // Fetch a new one.
        match backend.rate(currency).await {
            // A new rate: keep it.
            Ok(Some(quote)) => {
                // Cache it.
                rates.insert(currency.to_string(), (quote.clone(), Instant::now()));
                // Use it.
                (Some(quote), None)
            }
            // The rail has no rate for this currency.
            Ok(None) => (None, None),
            // A failure: the last rate, if any, and why.
            Err(e) => (rates.get(currency).map(|(quote, _)| quote.clone()), Some(e.to_string())),
        }
    }

    // The capacity report: what the node owes, what paying it would take, and whether the settlement account holds enough.
    pub async fn report(&self) -> Result<CapacityReport, OutboxError> {
        // What the node owes, certain first, then unsettled, each oldest first.
        let mut owed = self.instructed().await?;
        // Then the unsettled payments.
        owed.extend(self.unsettled().await?);
        // The last balance reading.
        let reading = self.balance.read().await.clone();
        // What the account holds, in smallest units, when known.
        let available = reading.amount.as_ref().map(|amount| amount.smallest_units);
        // The asset the rail pays in, from the reading or from a cost.
        let mut asset = reading.amount.as_ref().map(|amount| (amount.asset.clone(), amount.decimals));
        // The amount needed so far, in smallest units, while every line has one.
        let mut needed_so_far: Option<u128> = Some(0);
        // Size each line and say whether the account covers it, counting in order.
        for line in owed.iter_mut() {
            // The rate for the line's currency.
            let (quote, rate_error) = self.rate(&line.currency).await;
            // Why the rate could not be fetched, if it could not.
            line.rate_error = rate_error;
            // What the line would take, with the buffer, when the rate and the rail allow it.
            let cost = match (&self.backend, &quote) {
                // A rail and a rate: ask the rail.
                (Some(backend), Some(quote)) => backend.cost(line.amount_minor, quote),
                // Otherwise unknown.
                _ => None,
            };
            // When the rate was fetched.
            line.rate_as_of = quote.as_ref().map(|quote| quote.as_of);
            // The line's need, with the buffer added.
            match cost {
                // Known.
                Some(cost) => {
                    // The buffer on top.
                    let with_buffer = cost.smallest_units * u128::from(100 + self.buffer_percent) / 100;
                    // Learn the asset from the cost when no reading named it.
                    asset.get_or_insert((cost.asset.clone(), cost.decimals));
                    // The amount needed, as a decimal.
                    line.asset_needed = Some(RailAmount { smallest_units: with_buffer, ..cost }.to_decimal_string());
                    // Add it to the running total.
                    needed_so_far = needed_so_far.map(|total| total + with_buffer);
                    // Covered when the account holds the total so far.
                    line.covered = match (available, needed_so_far) {
                        // Both known.
                        (Some(available), Some(total)) => Some(total <= available),
                        // Otherwise unknown.
                        _ => None,
                    };
                }
                // Unknown: so is the total from here on.
                None => needed_so_far = None,
            }
        }
        // The rail's summary, when the node has a rail.
        let rails = match &self.backend {
            // One rail.
            Some(backend) => {
                // The asset's name and decimal places, when known.
                let (asset_name, decimals) = asset.clone().unwrap_or_else(|| (String::new(), 0));
                // An amount in this asset as a decimal.
                let decimal = |smallest_units: u128| RailAmount { asset: asset_name.clone(), smallest_units, decimals }.to_decimal_string();
                // Enough when both sides are known.
                let can_settle = match (available, needed_so_far) {
                    // Both known.
                    (Some(available), Some(needed)) => Some(needed <= available),
                    // Otherwise unknown.
                    _ => None,
                };
                // How much is missing, when it is short.
                let shortfall = match (available, needed_so_far) {
                    // Short.
                    (Some(available), Some(needed)) if needed > available => Some(decimal(needed - available)),
                    // Not short, or unknown.
                    _ => None,
                };
                // The summary.
                vec![RailCapacity {
                    // The rail's name.
                    rail: backend.system().to_string(),
                    // The asset, when known.
                    asset: asset.as_ref().map(|(name, _)| name.clone()),
                    // What the account holds.
                    available: available.map(decimal),
                    // When it was read.
                    available_as_of: reading.as_of,
                    // Why the latest reading failed, if it did.
                    balance_error: reading.error.clone(),
                    // What everything owed would take.
                    needed: needed_so_far.map(decimal),
                    // Whether the account holds that.
                    can_settle,
                    // How much is missing.
                    shortfall,
                }]
            }
            // No rail.
            None => Vec::new(),
        };
        // The report.
        Ok(CapacityReport { buffer_percent: self.buffer_percent, rails, owed })
    }

    // Settlements this node has been instructed to pay and has not paid yet.
    async fn instructed(&self) -> Result<Vec<OwedLine>, OutboxError> {
        // Each unpaid settlement is one line.
        Ok(self
            .settlements
            // SETTLING or ERROR.
            .list_unpaid()
            // Wait for the database.
            .await?
            // One by one.
            .into_iter()
            // As a line.
            .map(|row| OwedLine {
                // Certain.
                kind: "instructed".into(),
                // Where it was instructed.
                obp_host: row.obp_host,
                // The bank that pays.
                bank_id: row.bank_id,
                // Who is paid: the creditor's settlement address, as the instruction gives it.
                counterparty: row.creditor_address,
                // The currency.
                currency: row.currency,
                // The amount as a decimal; the store keeps minor units.
                amount: fmt_minor(row.net_amount_minor.parse().unwrap_or(0)),
                // In minor units.
                amount_minor: row.net_amount_minor.parse().unwrap_or(0),
                // The settlement.
                settlement_id: row.settlement_id.or(Some(row.idempotency_key)),
                // Where it stands.
                status: Some(row.status),
                // Why it failed, if it did.
                error: row.error_reason,
                // Not a payment count.
                payments: None,
                // Filled in by the report.
                asset_needed: None,
                rate_as_of: None,
                rate_error: None,
                covered: None,
            })
            // All of them.
            .collect())
    }

    // This node's outgoing payments that no settlement has covered yet, added up per OBP host, bank, other bank and currency, in the order of each group's oldest payment.
    async fn unsettled(&self) -> Result<Vec<OwedLine>, OutboxError> {
        // The groups, keyed in order of their oldest payment.
        let mut groups: BTreeMap<(String, String, String, String), (String, u128, u32)> = BTreeMap::new();
        // Oldest first.
        for record in self.outbox.list_unsettled().await? {
            // The payment as it was sent.
            let Ok(request) = serde_json::from_str::<InitiateRequest>(&record.request_payload) else {
                // A row that cannot be read is left out.
                continue;
            };
            // Its amount in minor units.
            let Ok(minor) = parse_minor_units(&request.value.amount, 2) else {
                // An amount that cannot be read is left out.
                continue;
            };
            // The group it belongs to.
            let key = (record.obp_host.clone(), record.bank_id.clone(), request.to.other_bank_routing_address.clone(), request.value.currency.to_uppercase());
            // Add it, remembering the oldest payment's time.
            let entry = groups.entry(key).or_insert_with(|| (record.created_at.clone(), 0, 0));
            // The total.
            entry.1 += minor;
            // The count.
            entry.2 += 1;
        }
        // Groups in the order of their oldest payment.
        let mut ordered: Vec<_> = groups.into_iter().collect();
        // By that time.
        ordered.sort_by(|a, b| a.1 .0.cmp(&b.1 .0));
        // As lines.
        Ok(ordered
            // One by one.
            .into_iter()
            // As a line.
            .map(|((obp_host, bank_id, counterparty, currency), (_, minor, count))| OwedLine {
                // An upper bound.
                kind: "unsettled".into(),
                // The OBP host.
                obp_host,
                // The bank that sent them.
                bank_id,
                // The other bank, as the payments named it.
                counterparty,
                // The currency.
                currency,
                // The total as a decimal.
                amount: fmt_minor(minor),
                // In minor units.
                amount_minor: minor,
                // No settlement yet.
                settlement_id: None,
                status: None,
                error: None,
                // How many payments.
                payments: Some(count),
                // Filled in by the report.
                asset_needed: None,
                rate_as_of: None,
                rate_error: None,
                covered: None,
            })
            // All of them.
            .collect())
    }
}

// Minor units (two decimal places) as a decimal string, for example 81200000 → "812000.00".
fn fmt_minor(minor: u128) -> String {
    // Whole units, a point, two places.
    format!("{}.{:02}", minor / 100, minor % 100)
}

// The capacity report the endpoint returns.
#[derive(Debug, Serialize)]
pub struct CapacityReport {
    // The buffer added to each amount needed, in percent.
    pub buffer_percent: u32,
    // One entry per settlement rail the node pays on; empty when it has none.
    pub rails: Vec<RailCapacity>,
    // What the node owes, instructed settlements first, then unsettled payments, each oldest first.
    pub owed: Vec<OwedLine>,
}

// One settlement rail: what its account holds and whether that covers everything owed. A null means unknown.
#[derive(Debug, Serialize)]
pub struct RailCapacity {
    // The rail, for example "cardano-ada".
    pub rail: String,
    // The asset it pays in, for example "ADA".
    pub asset: Option<String>,
    // What the account holds, in whole units.
    pub available: Option<String>,
    // When that was read.
    pub available_as_of: Option<DateTime<Utc>>,
    // Why the latest balance reading failed, if it did. `available` is then the previous reading.
    pub balance_error: Option<String>,
    // What paying everything owed would take, with the buffer, in whole units.
    pub needed: Option<String>,
    // Whether the account holds what is needed.
    pub can_settle: Option<bool>,
    // How much is missing, when it is short.
    pub shortfall: Option<String>,
}

// One thing the node owes.
#[derive(Debug, Serialize)]
pub struct OwedLine {
    // "instructed" (a settlement to pay, certain) or "unsettled" (payments not yet in a settlement, an upper bound).
    pub kind: String,
    // The OBP host.
    pub obp_host: String,
    // The node's bank there.
    pub bank_id: String,
    // Who is owed: the other bank's routing address for unsettled payments, the creditor's settlement address for an instructed settlement.
    pub counterparty: String,
    // The currency.
    pub currency: String,
    // The amount, in whole units of the currency.
    pub amount: String,
    // The amount in minor units, for the sums; not returned.
    #[serde(skip)]
    pub amount_minor: u128,
    // The settlement, for an instructed one.
    pub settlement_id: Option<String>,
    // The settlement's status, for an instructed one.
    pub status: Option<String>,
    // Why the settlement failed, for one in ERROR.
    pub error: Option<String>,
    // How many payments, for unsettled ones.
    pub payments: Option<u32>,
    // What paying it would take from the settlement account, with the buffer, in whole units of the rail's asset.
    pub asset_needed: Option<String>,
    // When the rate used was fetched.
    pub rate_as_of: Option<DateTime<Utc>>,
    // Why a new rate could not be fetched, if it could not.
    pub rate_error: Option<String>,
    // Whether the account covers this line, counting every line before it first.
    pub covered: Option<bool>,
}

#[cfg(test)]
mod tests {
    // The module under test.
    use super::*;
    // A fixed-rate source for the tests.
    use obp_blockchain::settlement::{SettlementInstruction, SettlementOutcome};
    // The chain's result type.
    use obp_blockchain::{ConfirmationStatus, Result as ChainResult, TxReference};

    // A rail with a fixed balance and a rate of 20.00 of any currency per whole unit, which costs exactly the amount (no fees).
    struct FixedRail {
        // What it holds, in smallest units (6 decimals).
        balance: u128,
    }

    #[async_trait::async_trait]
    impl SettlementBackend for FixedRail {
        // Its name.
        fn system(&self) -> &str {
            // A test rail.
            "test-rail"
        }
        // Its account.
        fn settles_from(&self) -> &str {
            // Any.
            "test-account"
        }
        // Never called here.
        async fn settle(&self, _instruction: &SettlementInstruction) -> ChainResult<SettlementOutcome> {
            // Not used.
            unreachable!()
        }
        // Never called here.
        async fn confirm(&self, _tx: &TxReference) -> ChainResult<ConfirmationStatus> {
            // Not used.
            unreachable!()
        }
        // The fixed balance.
        async fn balance(&self) -> ChainResult<Option<RailAmount>> {
            // In TOK with 6 decimals.
            Ok(Some(RailAmount { asset: "TOK".into(), smallest_units: self.balance, decimals: 6 }))
        }
        // 20.00 per whole TOK.
        async fn rate(&self, currency: &str) -> ChainResult<Option<FxQuote>> {
            // The fixed rate.
            Ok(Some(FxQuote { asset: "TOK".into(), currency: currency.into(), minor_per_whole_asset: 2000, as_of: Utc::now(), source: "test".into() }))
        }
        // Minor units ÷ 2000 whole TOK, in smallest units.
        fn cost(&self, net_amount_minor: u128, rate: &FxQuote) -> Option<RailAmount> {
            // Exact conversion.
            Some(RailAmount { asset: "TOK".into(), smallest_units: net_amount_minor * 1_000_000 / rate.minor_per_whole_asset, decimals: 6 })
        }
    }

    // A payment row as the outbox stores it, already reported and not settled.
    async fn add_payment(outbox: &OutboxStore, id: &str, amount: &str) {
        // The request as a node would have received it.
        let payload = serde_json::json!({
            "value": {"currency": "KES", "amount": amount},
            "description": "test",
            "to": {"other_bank_routing_scheme": "BIC", "other_bank_routing_address": "SAVKZZ22", "other_account_routing_scheme": "KE.BANK_ACCOUNT", "other_account_routing_address": "1100234567"},
            "originator": {"name": "A", "address": "B", "account_routing": {"scheme": "NG.NUBAN", "address": "0123456789"}}
        });
        // Stored as a new row.
        outbox
            .insert(crate::outbox::NewEntry {
                transaction_request_id: id,
                obp_host: "host-a:8080",
                bank_id: "bank.a",
                account_id: "acc",
                request_payload: &payload.to_string(),
                commitment_salt: "salt",
            })
            .await
            .unwrap();
        // Moved into the corridor.
        outbox.mark_submitted(id, Some(&format!("obp-{id}"))).await.unwrap();
    }

    // The account covers the first payment and not the second, and the totals say by how much it is short.
    #[tokio::test]
    async fn covers_payments_in_order_and_reports_the_shortfall() {
        // Empty stores.
        let outbox = OutboxStore::connect_in_memory().await.unwrap();
        // No settlements.
        let settlements = SettlementStore::connect_in_memory().await.unwrap();
        // KES 1,000.00 is 50 TOK; KES 2,000.00 is 100 TOK.
        add_payment(&outbox, "tr-1", "1000.00").await;
        // A second, later payment.
        add_payment(&outbox, "tr-2", "2000.00").await;
        // A rail holding 120 TOK, no buffer.
        let capacity = SettlementCapacity::new(Some(Arc::new(FixedRail { balance: 120_000_000 })), settlements, outbox, 0, Duration::from_secs(300));
        // Read the balance as the background job would.
        capacity.read_balance().await;
        // The report.
        let report = capacity.report().await.unwrap();
        // Both payments go to the same bank in the same currency, so they are one line.
        assert_eq!(report.owed.len(), 1);
        // KES 3,000.00 in two payments.
        assert_eq!(report.owed[0].amount, "3000.00");
        // Counted.
        assert_eq!(report.owed[0].payments, Some(2));
        // 150 TOK needed.
        assert_eq!(report.owed[0].asset_needed.as_deref(), Some("150.000000"));
        // More than the 120 held.
        assert_eq!(report.owed[0].covered, Some(false));
        // The rail summary agrees.
        assert_eq!(report.rails[0].can_settle, Some(false));
        // Short by 30 TOK.
        assert_eq!(report.rails[0].shortfall.as_deref(), Some("30.000000"));
        // What it holds.
        assert_eq!(report.rails[0].available.as_deref(), Some("120.000000"));
    }

    // Before the first balance reading, whether it can settle is unknown rather than false.
    #[tokio::test]
    async fn unknown_until_the_balance_is_read() {
        // Empty stores.
        let outbox = OutboxStore::connect_in_memory().await.unwrap();
        // No settlements.
        let settlements = SettlementStore::connect_in_memory().await.unwrap();
        // One payment.
        add_payment(&outbox, "tr-1", "1000.00").await;
        // A rail, with a 5% buffer, not read yet.
        let capacity = SettlementCapacity::new(Some(Arc::new(FixedRail { balance: 1 })), settlements, outbox, 5, Duration::from_secs(300));
        // The report.
        let report = capacity.report().await.unwrap();
        // 50 TOK plus 5%.
        assert_eq!(report.owed[0].asset_needed.as_deref(), Some("52.500000"));
        // Unknown.
        assert_eq!(report.rails[0].can_settle, None);
        // Unknown.
        assert_eq!(report.owed[0].covered, None);
    }
}
