# OBP-Bank-Node

The OBP Bank Node forms part of Open Corridor, a new bank to bank payment / message / settlement system.

An OBP Bank Node runs at the at the bank's datacenter and calls out to the Open Corridor REST APIs and Rabbit MQ provided by an OBP host, and the Cardano blockchain.

See [`DOCS/OBP-Bank-Node-Spec.md`](DOCS/OBP-Bank-Node-Spec.md) for the full specification.

## TL;DR

Every step of a cross-border payment leaves a tamper-proof, independently
checkable record — written to a public blockchain (Cardano) and signed by the
bank. The records are cryptographic fingerprints, so the public ledger never
exposes who paid whom or how much. Anyone entitled to it — a regulator, or the
bank on the other end of the corridor — can verify the whole trail without
trusting any single bank's private database.

Each stage of a payment produces its own record:

| Record               | Think of it as…        | What it proves                                                                                                                                                       |
| -------------------- | ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Promise**          | An IOU receipt         | One bank has committed, at a specific moment, to pay a specific amount across the corridor. Signed and time-stamped, so it can't be backdated or denied.             |
| **Netting Snapshot** | A statement / tally    | Rather than moving money for every single payment, a batch of IOUs is tallied into one net figure. The snapshot records which IOUs went in and what the net came to. |
| **Settlement**       | A "paid" receipt       | The net amount was actually moved and the books cleared — a reference record that it happened, plus, on the Cardano rail, the value transfer itself.                 |
| **Exception**        | A flag on the record   | A payment that couldn't complete (timeout, dispute) is recorded as such — failures are visible and accountable, not quietly dropped.                                 |
| **Reversal**         | A cancellation receipt | If something has to be unwound, that is recorded too, so the history stays honest end to end.                                                                        |

What this gives you:

- Every stage from "I owe you" to "paid" has its own record, and even failures
  and reversals are on the record — there are no off-book steps.
- The public proof is a fingerprint, not a name or an amount, so privacy is
  preserved.
- A regulator or the receiving bank can confirm each record independently,
  rather than relying on one institution's word.
- Netting means banks settle the net difference rather than thousands of
  individual transfers.
- If two parties disagree, the Promise and its off-ledger details can be
  revealed to prove exactly what was committed and when.

Current state: the **Promise**, **Settlement**, and **Exception** records are
built. **Reversal** is implemented as a return flow: a credit the beneficiary
bank's CBS refuses (unknown account, name mismatch) is answered with a RETURN
promise that nets against the original, repaying the originator — the return
is linked to the original on the record, and a refused return is parked for
an operator rather than bounced again. A distinct reversal record beyond the
return flow, and the **Netting Snapshot** record, are designed but not yet
implemented.

## Other uses of this codebase

The evidence and settlement layers are corridor-agnostic: `crates/obp-blockchain`
(commit–reveal records, Cardano transaction building, wallet, Ogmios client,
chain follower) and the durable outbox have no dependency on the corridor
message flow. The same node design can act as a tokenized-deposit /
stablecoin issuance node: mint and burn of a bank-issued Cardano native
asset, driven by the outbox against a reserve account in OBP-API, with
reserve attestations anchored on-chain. That direction is explored in the
[TEuro](https://github.com/OpenBankProject/TEuro) repository (its `node/`
workspace starts from a copy of these crates); this repository stays
corridor-only.

## See it running

- **On-chain evidence (Cardano preprod):** example promise transaction
  [`3e1ba1c996c9f9a8d9ef1a9335e80aed0b58d02df18e1d27e65fe4ec79f1dcaf`](https://preprod.cardanoscan.io/transaction/3e1ba1c996c9f9a8d9ef1a9335e80aed0b58d02df18e1d27e65fe4ec79f1dcaf)
  — a salted SHA-256 commitment in transaction metadata; no amounts, names, or
  PII on-chain.
- **Where the Cardano integration lives:**
  [`crates/obp-blockchain`](crates/obp-blockchain) — promise anchoring,
  evidence, and settlement through the bank's own `cardano-node` + Ogmios,
  with bank-held keys. The platform side is implemented in the
  [Open Bank Project API](https://github.com/OpenBankProject/OBP-API)
  (open source since 2011), of which Open Corridor is a part.
- **What the public can see:** [`crates/open-corridor-observer`](crates/open-corridor-observer) reads every Open Corridor record from the chain with no bank key or node access, and shows what each one reveals and what stays private. Run `cargo run --release -p open-corridor-observer` and open http://127.0.0.1:8097.
- **Full two-bank round trip:** [`dev/run_roundtrip.sh`](dev/run_roundtrip.sh)
  drives the real stack — two nodes, OBP-API, RabbitMQ, and a real
  `cardano-node` on preprod; only the bank core-banking system is a stub.

## Build and run

Requires Rust 1.75+ ([rustup](https://rustup.rs)).

```sh
cargo build --release
```

Run the node:

```sh
cp obp-bank-node-config.yaml.example obp-bank-node-config.yaml   # then edit
cargo run --release -p obp-bank-node
curl http://localhost:8088/health
```

Config is read from `./obp-bank-node-config.yaml` (override the path with
`OBP_BANK_NODE_CONFIG`); any field can also be set by environment variable
(`OBP_BN_` prefix, `__` between levels, e.g.
`OBP_BN_SERVER__BIND=0.0.0.0:8088`). Without a config file the node boots on
defaults: port 8088, mock blockchain, broker consumer off. Settling on Cardano needs `blockchain.type: "cardano"`
and a `cardano-node` + Ogmios — see
[`docker/docker-compose.cardano.yml`](docker/docker-compose.cardano.yml).

Run the demo UI (serves the storyline pages over one or more nodes, default
`http://localhost:8090`):

```sh
cargo run --release -p obp-bank-node-ui
```

For a full two-bank round trip — two nodes, two UIs, OBP-API, RabbitMQ,
a real `cardano-node` on preprod, and a stub CBS, all on one machine —
follow [`dev/README.md`](dev/README.md): prerequisites, a Mithril snapshot
for the Cardano node, wallets and test ADA, then `dev/up.sh`.

## Licence

Copyright (C) 2026 TESOBE GmbH.

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.

This program is distributed in the hope that it will be useful, but WITHOUT
ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS
FOR A PARTICULAR PURPOSE. See the GNU Affero General Public License in
[LICENSE](LICENSE) for details.
