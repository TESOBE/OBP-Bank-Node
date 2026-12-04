// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Turns Ogmios chain-sync blocks into the Open Corridor records anyone can read from the chain. Everything here comes from the block as Ogmios sends it to any client: no key, salt or node data is used.

// Records are stored and served as JSON.
use serde::{Deserialize, Serialize};
// JSON values as Ogmios sends them.
use serde_json::Value;

// The nodes' own schema tags, so the observer names records exactly as the nodes write them.
use obp_blockchain::cardano::settlement::SCHEMA_ADA_SETTLEMENT;
// The nodes' own metadata label and address derivation.
use obp_blockchain::cardano::{tx::OBP_METADATA_LABEL, wallet::enterprise_address};
// The schema tags of the three notary records.
use obp_blockchain::{ExceptionRecord, IntroductionRecord, PromiseRecord, SettlementRecord};

// One output of a transaction: the wallet it pays and how much.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Output {
    // The bech32 address paid.
    pub address: String,
    // The ADA paid, in lovelace (1 ADA is 1,000,000 lovelace).
    pub lovelace: u64,
}

// One Open Corridor record as anyone can read it from the chain.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChainRecord {
    // The Cardano transaction id.
    pub tx_id: String,
    // The slot of the block the transaction is in.
    pub slot: u64,
    // The height of that block.
    pub height: u64,
    // The id of that block.
    pub block_id: String,
    // When the block was made, worked out from its slot (RFC 3339, UTC).
    pub block_time: Option<String>,
    // promise, settlement_record, exception, ada_settlement or other.
    pub kind: String,
    // The schema tag the node wrote.
    pub schema: String,
    // The salted commitment, for the notary records.
    pub commitment: Option<String>,
    // The time the sending node wrote into the record, exactly as written.
    pub node_timestamp: Option<String>,
    // The key an ADA settlement names, exactly as written.
    pub idempotency_key: Option<String>,
    // The wallet that signed the transaction, worked out from its public key.
    pub sender: Option<String>,
    // The public key that signed it (hex).
    pub signer_key: Option<String>,
    // For an ADA settlement: the wallet paid.
    pub recipient: Option<String>,
    // For an ADA settlement: the ADA paid to other wallets, in lovelace.
    pub lovelace_sent: Option<u64>,
    // The ADA the transaction left in the sender's own wallet, in lovelace.
    pub sender_left_lovelace: Option<u64>,
    // The fee the sender paid, in lovelace.
    pub fee_lovelace: Option<u64>,
    // Every output of the transaction.
    pub outputs: Vec<Output>,
    // The record's metadata exactly as it is on the chain.
    pub metadata: Value,
}

// A block of the chain, with the Open Corridor records in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    // The block id.
    pub id: String,
    // Its slot.
    pub slot: u64,
    // Its height.
    pub height: u64,
    // The Open Corridor records it holds, in transaction order.
    pub records: Vec<ChainRecord>,
}

// One step of chain-sync.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    // A new block on the chain.
    Forward(Block),
    // The chain rolled back to this slot; None means back to the start of the chain.
    Backward(Option<u64>),
}

// The name the pages use for a schema tag.
pub fn kind_of(schema: &str) -> &'static str {
    // Compare with the nodes' own tags.
    match schema {
        // A bank committed to a payment.
        s if s == PromiseRecord::SCHEMA_V1 => "promise",
        // A bank recorded a settlement.
        s if s == SettlementRecord::SCHEMA_V1 => "settlement_record",
        // A bank recorded a payment that could not be settled.
        s if s == ExceptionRecord::SCHEMA_V1 => "exception",
        // A bank paid another bank's wallet in ADA.
        s if s == SCHEMA_ADA_SETTLEMENT => "ada_settlement",
        // A bank introduced its wallet to another bank's.
        s if s == IntroductionRecord::SCHEMA_V1 => "introduction",
        // Anything else under the Open Corridor label.
        _ => "other",
    }
}

// The Unix time of slot 0, as if every slot were one second, for each network. True from the Shelley era on, which is all an Open Corridor record can be in.
pub fn slot_zero_unix(network: &str) -> Option<i64> {
    // Each network started at a different time.
    match network {
        // Cardano mainnet.
        "mainnet" => Some(1_591_566_291),
        // The pre-production testnet.
        "preprod" => Some(1_655_683_200),
        // The preview testnet.
        "preview" => Some(1_666_656_000),
        // An unknown network: no time is shown.
        _ => None,
    }
}

// The time of a slot, as RFC 3339 in UTC.
pub fn slot_time(slot: u64, network: &str) -> Option<String> {
    // Seconds since the Unix epoch.
    let unix = slot_zero_unix(network)? + slot as i64;
    // Format it, if it is a valid time.
    chrono::DateTime::from_timestamp(unix, 0).map(|time| time.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

// The tip Ogmios reports with every chain-sync step: (slot, height).
pub fn parse_tip(response: &Value) -> Option<(u64, u64)> {
    // The tip is an object, or the text "origin" on an empty chain.
    let tip = response.get("tip")?;
    // Both numbers must be there.
    Some((tip.get("slot")?.as_u64()?, tip.get("height")?.as_u64()?))
}

// Decode one nextBlock answer.
pub fn parse_step(response: &Value, network: &str) -> Result<Step, String> {
    // Ogmios says which way the chain moved.
    match response.get("direction").and_then(Value::as_str) {
        // A new block.
        Some("forward") => {
            // The block itself.
            let block = response.get("block").ok_or("forward without a block")?;
            // Its id.
            let id = block.get("id").and_then(Value::as_str).ok_or("block without an id")?.to_string();
            // Its slot.
            let slot = block.get("slot").and_then(Value::as_u64).ok_or("block without a slot")?;
            // Its height.
            let height = block.get("height").and_then(Value::as_u64).ok_or("block without a height")?;
            // Its transactions; a block may have none.
            let transactions = block.get("transactions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            // Keep the ones that carry an Open Corridor record.
            let records = transactions.iter().filter_map(|transaction| record_from_transaction(transaction, &id, slot, height, network)).collect();
            // A forward step with its records.
            Ok(Step::Forward(Block { id, slot, height, records }))
        }
        // A rollback.
        Some("backward") => match response.get("point") {
            // Back to the start of the chain.
            Some(Value::String(point)) if point == "origin" => Ok(Step::Backward(None)),
            // Back to a block.
            Some(point) => Ok(Step::Backward(Some(point.get("slot").and_then(Value::as_u64).ok_or("rollback point without a slot")?))),
            // A rollback must say where to.
            None => Err("rollback without a point".into()),
        },
        // Anything else is not chain-sync as we know it.
        other => Err(format!("unknown direction {other:?}")),
    }
}

// A metadata text value: a string, or a list of chunks (values over 64 bytes are split, CIP-20).
fn text(value: &Value) -> Option<String> {
    // Look at the shape of the value.
    match value {
        // A short value.
        Value::String(text) => Some(text.clone()),
        // A long value, split into chunks: join them again.
        Value::Array(chunks) => chunks.iter().map(|chunk| chunk.as_str()).collect::<Option<Vec<_>>>().map(|parts| parts.concat()),
        // Not text.
        _ => None,
    }
}

// The lovelace an Ogmios value holds.
fn lovelace(value: &Value) -> Option<u64> {
    // Ogmios v6 puts ADA under value.ada.lovelace.
    value.get("ada")?.get("lovelace")?.as_u64()
}

// The Open Corridor record a transaction carries, if it carries one.
fn record_from_transaction(transaction: &Value, block_id: &str, slot: u64, height: u64, network: &str) -> Option<ChainRecord> {
    // The metadata under the Open Corridor label.
    let label = transaction.get("metadata")?.get("labels")?.get(OBP_METADATA_LABEL.to_string())?;
    // Ogmios gives JSON when the metadata can be shown as JSON, otherwise only CBOR.
    let metadata = label.get("json").cloned().unwrap_or_else(|| label.clone());
    // A field of the metadata, as text.
    let field = |name: &str| metadata.get(name).and_then(text);
    // The schema tag, or empty when there is none.
    let schema = field("schema").unwrap_or_default();
    // The transaction id.
    let tx_id = transaction.get("id")?.as_str()?.to_string();
    // The first signer's public key.
    let signer_key = transaction.get("signatories").and_then(Value::as_array).and_then(|signers| signers.first()).and_then(|signer| signer.get("key")).and_then(Value::as_str).map(str::to_string);
    // The signer's wallet: the enterprise address of its key, as the nodes' wallets are.
    let sender = signer_key.as_deref().and_then(|key| hex::decode(key).ok()).and_then(|bytes| <[u8; 32]>::try_from(bytes).ok()).and_then(|bytes| enterprise_address(&bytes, network).ok());
    // Every output.
    let outputs: Vec<Output> = transaction.get("outputs").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default().iter().filter_map(|output| Some(Output { address: output.get("address")?.as_str()?.to_string(), lovelace: lovelace(output.get("value")?)? })).collect();
    // Whether an output goes back to the sender.
    let is_sender = |output: &&Output| Some(&output.address) == sender.as_ref();
    // What the transaction left in the sender's wallet.
    let sender_left_lovelace = sender.as_ref().map(|_| outputs.iter().filter(is_sender).map(|output| output.lovelace).sum());
    // The outputs to other wallets.
    let paid: Vec<&Output> = outputs.iter().filter(|output| !is_sender(output)).collect();
    // The kind of record.
    let kind = kind_of(&schema);
    // An ADA settlement pays another wallet an amount; an introduction pays it only the minimum, so only who it reached counts.
    let (recipient, lovelace_sent) = match kind {
        // Who was paid, and how much.
        "ada_settlement" => (paid.first().map(|output| output.address.clone()), Some(paid.iter().map(|output| output.lovelace).sum())),
        // Who was introduced to.
        "introduction" => (paid.first().map(|output| output.address.clone()), None),
        // Nobody else.
        _ => (None, None),
    };
    // The fee, when Ogmios gives it.
    let fee_lovelace = transaction.get("fee").and_then(lovelace);
    // Put the record together.
    Some(ChainRecord {
        // The transaction.
        tx_id,
        // The block.
        slot,
        // The block height.
        height,
        // The block id.
        block_id: block_id.to_string(),
        // The block time.
        block_time: slot_time(slot, network),
        // The kind.
        kind: kind.to_string(),
        // The commitment.
        commitment: field("commitment"),
        // The node's timestamp.
        node_timestamp: field("ts"),
        // The ADA settlement key.
        idempotency_key: field("idempotency_key"),
        // The schema tag.
        schema,
        // Who signed.
        sender,
        // With which key.
        signer_key,
        // Who was paid.
        recipient,
        // How much.
        lovelace_sent,
        // What stayed with the sender.
        sender_left_lovelace,
        // The fee.
        fee_lovelace,
        // All outputs.
        outputs,
        // The metadata as on the chain.
        metadata,
    })
}

#[cfg(test)]
mod tests {
    // The functions under test.
    use super::*;
    // Building Ogmios-shaped JSON.
    use serde_json::json;

    // The first Open Corridor promise on preprod, as Ogmios returned it (signature left out).
    fn first_promise_transaction() -> Value {
        // Copied from a nextBlock answer of the local Ogmios.
        json!({
            "id": "4a4d71bc42f8f00c3e3a17853b8ea848481dd45bab6395fcbfe30a7d07502ae3",
            "metadata": {"hash": "e926e66386b252b961a093b428519b8cfd79a0aaa20a124fbb51cbdbced4aed9", "labels": {"5198160": {"json": {"schema": "obp.promise.v1", "commitment": "1cd9bf41ecb25abecfe594eb894e145ec54821cc431a378e8685f7e5ac1f0eff", "ts": "2026-11-02T09:58:12.603754536+00:00"}}}},
            "outputs": [
                {"address": "addr_test1vpfz0v80fh7pddvngzh3t9dtpyg2v7jnfau7y6nnsyshh3sdlvqqq", "value": {"ada": {"lovelace": 1000000}}},
                {"address": "addr_test1vpfz0v80fh7pddvngzh3t9dtpyg2v7jnfau7y6nnsyshh3sdlvqqq", "value": {"ada": {"lovelace": 9998825523u64}}}
            ],
            "signatories": [{"key": "c24fef79dfd5e473953f342daa01cd747dfd28ced403e70d90e527d8574d39c2"}]
        })
    }

    // A nextBlock answer holding the given transactions.
    fn forward(transactions: Vec<Value>) -> Value {
        // The block the first promise was in.
        json!({"direction": "forward", "block": {"id": "96dd0ec13a6ebdae22f3f3409e263dd0312897926d8b856db757d1f1a81244f4", "slot": 137930323u64, "height": 5364375u64, "transactions": transactions}, "tip": {"slot": 140680619u64, "height": 5488134u64, "id": "tip"}})
    }

    // A real promise reads as a promise from the wallet that signed it.
    #[test]
    fn a_real_promise_is_read_with_its_sender() {
        // Parse the block.
        let Step::Forward(block) = parse_step(&forward(vec![first_promise_transaction()]), "preprod").unwrap() else { panic!("expected a forward step") };
        // It holds one record.
        assert_eq!(block.records.len(), 1);
        // Take it.
        let record = &block.records[0];
        // It is a promise.
        assert_eq!(record.kind, "promise");
        // The key's enterprise address is the wallet the outputs go back to: the derivation matches the nodes'.
        assert_eq!(record.sender.as_deref(), Some("addr_test1vpfz0v80fh7pddvngzh3t9dtpyg2v7jnfau7y6nnsyshh3sdlvqqq"));
        // A promise pays no one else.
        assert_eq!(record.recipient, None);
        // The sender's wallet balance shows through the change output.
        assert_eq!(record.sender_left_lovelace, Some(9_999_825_523));
        // The node's timestamp is there to the nanosecond.
        assert_eq!(record.node_timestamp.as_deref(), Some("2026-11-02T09:58:12.603754536+00:00"));
        // The block time comes from the slot.
        assert_eq!(record.block_time.as_deref(), Some("2026-11-02T09:58:43Z"));
    }

    // An ADA settlement names its recipient, amount and key; long values are joined again.
    #[test]
    fn an_ada_settlement_shows_who_was_paid_and_how_much() {
        // A settlement from the same wallet to another one, with a key over 64 bytes.
        let mut transaction = first_promise_transaction();
        // Its metadata, with the key split in two chunks.
        transaction["metadata"]["labels"]["5198160"]["json"] = json!({"schema": "obp.settlement.ada.v1", "idempotency_key": ["a".repeat(64), "bc"]});
        // Its first output pays another wallet.
        transaction["outputs"][0] = json!({"address": "addr_test1other", "value": {"ada": {"lovelace": 61943319u64}}});
        // Parse it.
        let Step::Forward(block) = parse_step(&forward(vec![transaction]), "preprod").unwrap() else { panic!("expected a forward step") };
        // Take the record.
        let record = &block.records[0];
        // It is an ADA settlement.
        assert_eq!(record.kind, "ada_settlement");
        // To the other wallet.
        assert_eq!(record.recipient.as_deref(), Some("addr_test1other"));
        // For this much.
        assert_eq!(record.lovelace_sent, Some(61_943_319));
        // With the key joined again.
        assert_eq!(record.idempotency_key, Some(format!("{}bc", "a".repeat(64))));
    }

    // An introduction names the wallet it reached, and nothing about the banks.
    #[test]
    fn an_introduction_names_the_wallet_it_reached() {
        // A transaction from the same wallet.
        let mut transaction = first_promise_transaction();
        // With an introduction's metadata: only the commitment.
        transaction["metadata"]["labels"]["5198160"]["json"] = json!({"schema": "obp.introduction.v1", "commitment": "ab".repeat(32), "ts": "t"});
        // Paying another wallet.
        transaction["outputs"][0] = json!({"address": "addr_test1other_bank", "value": {"ada": {"lovelace": 1000000u64}}});
        // Parse it.
        let Step::Forward(block) = parse_step(&forward(vec![transaction]), "preprod").unwrap() else { panic!("expected a forward step") };
        // Take the record.
        let record = &block.records[0];
        // An introduction.
        assert_eq!(record.kind, "introduction");
        // To that wallet.
        assert_eq!(record.recipient.as_deref(), Some("addr_test1other_bank"));
        // Not counted as a payment.
        assert_eq!(record.lovelace_sent, None);
    }

    // Transactions without the Open Corridor label are not records.
    #[test]
    fn other_transactions_are_ignored() {
        // A transaction with no metadata.
        let plain = json!({"id": "ff", "outputs": []});
        // Parse a block holding only that.
        let Step::Forward(block) = parse_step(&forward(vec![plain]), "preprod").unwrap() else { panic!("expected a forward step") };
        // Nothing to keep.
        assert!(block.records.is_empty());
    }

    // Rollbacks are read with their slot, or as back to the start.
    #[test]
    fn rollbacks_are_read() {
        // Back to a block.
        assert_eq!(parse_step(&json!({"direction": "backward", "point": {"slot": 42, "id": "x"}}), "preprod").unwrap(), Step::Backward(Some(42)));
        // Back to the start.
        assert_eq!(parse_step(&json!({"direction": "backward", "point": "origin"}), "preprod").unwrap(), Step::Backward(None));
    }
}
