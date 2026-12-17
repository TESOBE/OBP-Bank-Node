# OBP Bank Node — Technical Specification

**Version:** 0.1.0-draft  
**Date:** May 2026  
**Author:** TESOBE GmbH  
**Repository:** `OpenBankProject/OBP-Bank-Node` (proposed)

---

## 1. Overview

The **OBP Bank Node** is a software component that runs inside a bank's network and connects the bank's Core Banking System (CBS) to an interbank payment network powered by an OBP (Open Bank Project) host run by TESOBE.

The OBP Bank Node is not a passive adapter. It has three distinct communication directions:

```
Bank CBS
   ↕  Interface A — South (bank-facing REST, described in this document)
OBP Bank Node
   ↕  Interface B — North outbound (OBP REST API — Transaction Requests)
   ↕  Interface C — North inbound (RabbitMQ — OBP instructions)
   ↕  Interface D — Blockchain (Cardano — Promise and Settlement records)
OBP API (netting engine, hosted by TESOBE)
   ↕
Cardano Blockchain
```

### 1.1 What the OBP Bank Node is NOT

- It is **not** a customer-facing component. SCA (Strong Customer Authentication) is handled by the bank before the OBP Bank Node is called.
- It is **not** an OBP Adapter in the traditional sense — it both listens and initiates.
- It does **not** expose the OBP API to the bank — only a small, well-defined subset is proxied locally (Section 3.4). The full OBP API runs upstream at the operator (TESOBE).
- It does **not** require the bank to run OBP.

### 1.2 Message Standards

The OBP Bank Node's RabbitMQ message format on Interface C follows the **OBP Message Doc** standard — the same envelope, correlation, and routing conventions used across the Open Bank Project ecosystem. Banks and operators familiar with OBP messaging will encounter no surprises.

The OBP Bank Node-specific message types layered on top of that envelope are:

- Promise notification
- Netting Snapshot
- Settlement instruction
- Credit notification

---

## 2. Architecture

### 2.1 Communication Interfaces

| Interface | Direction | Protocol | Purpose |
|---|---|---|---|
| **A1** — South inbound | Bank CBS → OBP Bank Node | REST / JSON (localhost) | Bank initiates outbound payment, queries status |
| **A2** — South outbound | OBP Bank Node → Bank CBS | webhook / Postgres write / file drop | OBP Bank Node notifies bank to credit customer |
| **B** — North outbound | OBP Bank Node → OBP API | HTTPS + OAuth2 | Submit Transaction Request to OBP API, fetch counterparty state |
| **C** — North inbound | OBP API → OBP Bank Node | AMQP (RabbitMQ) over TLS | Receive credit notifications, netting snapshots, settlement instructions, status updates |
| **D** — Blockchain | OBP Bank Node ↔ Cardano | JSON-RPC (Ogmios) over WebSocket | Write Promise / Settlement Reference / Exception records, read chain state |

See [`INTERFACES.md`](INTERFACES.md) for the canonical table with the
additional `Action` (Bank Node POV), `Trigger`, and `What flows` columns.
Per-interface detail follows in sections 3–6.

### 2.2 Deployment

The OBP Bank Node is delivered as a Docker image. The bank runs it as a container inside their network. It requires outbound network access to:

- OBP API gRPC/REST endpoints (hosted by TESOBE)
- RabbitMQ broker (hosted by TESOBE, credentials provisioned at registration)
- Cardano node (operated locally by the bank, or via a managed provider)

No inbound ports are exposed to the internet. All connections are outbound from the bank's network.

---

## 3. Interface A — South Side (Bank-Facing)

### 3.1 Design Principle

The south-side interfaces are designed to be as close as possible to existing OBP standards so that banks familiar with OBP APIs encounter no surprises. The bank-facing payment initiation request intentionally mirrors the OBP Transaction Request (COUNTERPARTY type).

The "client exposes an endpoint" pattern is intentional — the OBP Bank Node acts as a local proxy for the OBP API. The bank calls a local endpoint; the OBP Bank Node handles all complexity with the platform.

---

### 3.2 Interface A1 — Payment Initiation (Bank CBS → OBP Bank Node)

**Purpose:** The bank's CBS calls this endpoint when a customer has initiated an outbound cross-border payment. SCA is already complete before this call is made.

#### Endpoint

```
POST http://localhost:{OBP_BANK_NODE_PORT}/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks/{BANK_ID}/transaction-requests
```

The path is mounted under `/obp-bank-node/v5.X.X/` rather than `/obp/v5.X.X/` to make it explicit that the bank's CBS is calling the local node, not the upstream OBP API. The URL deliberately omits `bank_id`, `account_id`, and `view_id` — one Bank Node serves exactly one bank, so those values are config on the Bank Node, not parameters in the URL. The **request body** is byte-for-byte an OBP OPEN_CORRIDOR Transaction Request, so banks already familiar with OBP can reuse the same payload shapes and validators unchanged.

The OBP Bank Node currently implements the following OBP endpoint subset (see Section 3.4 for the full list). Additional OBP endpoints may be added progressively.

Default port: `8088` (configurable via `OBP_BANK_NODE_PORT` in config).

#### Authentication

The OBP Bank Node exposes this endpoint on localhost only (not on any network interface by default). Authentication is via a shared secret configured in the OBP Bank Node config file:

```
Authorization: Bearer {OBP_BANK_NODE_LOCAL_SECRET}
```

The `OBP_BANK_NODE_LOCAL_SECRET` is set by the bank in their OBP Bank Node configuration and is never transmitted over the network.

#### Request Body

Identical to OBP Transaction Request (OPEN_CORRIDOR) body. The bank provides beneficiary routing details inline — no pre-registered counterparty required.

```json
{
  "value": {
    "currency": "KES",
    "amount": "50000.00"
  },
  "description": "Invoice payment INV-2026-0042",
  "to": {
    "other_bank_routing_scheme": "OBP",
    "other_bank_routing_address": "ke.01.kcs",
    "other_account_routing_scheme": "OBP",
    "other_account_routing_address": "7bc9a8e4-5d02-40e3-b129-1c3bf89de9f1"
  },
  "originator": {
    "name": "Acme Coffee Ltd",
    "address": "12 Market Street, Nairobi, Kenya",
    "account_routing": { "scheme": "IBAN", "address": "KE12KCBL0000009876543210" }
  }
}
```

| Field | Type | Required | Description |
|---|---|---|---|
| `value.currency` | string (ISO 4217) | Yes | Currency of the payment. Must match the sending account currency. |
| `value.amount` | string (decimal) | Yes | Payment amount. Must be positive. |
| `description` | string | Yes | Payment description / reference. Included in the OBP Transaction Request and the Cardano Promise record hash. |
| `to.other_bank_routing_scheme` | string | Yes | Routing scheme for the beneficiary bank. See supported schemes below. |
| `to.other_bank_routing_address` | string | Yes | Beneficiary bank identifier in the given scheme. |
| `to.other_account_routing_scheme` | string | Yes | Routing scheme for the beneficiary account. See supported schemes below. |
| `to.other_account_routing_address` | string | Yes | Beneficiary account identifier in the given scheme. |
| `originator.name` | string | Yes | Name of the upstream payer (the bank's customer). FATF Travel Rule. |
| `originator.address` | string | Yes | Address of the upstream payer. FATF Travel Rule. |
| `originator.account_routing` | object | Yes | `scheme` + `address` identifying the payer's account. FATF Travel Rule. |

#### Supported Routing Schemes

The OBP Bank Node accepts the following routing scheme combinations. It resolves them internally to OBP API identifiers — the bank uses whatever routing language its CBS already knows.

| `other_bank_routing_scheme` | `other_bank_routing_address` example | `other_account_routing_scheme` | `other_account_routing_address` example | Notes |
|---|---|---|---|---|
| `OBP` | `ke.01.kcs` | `OBP` | `7bc9a8e4-6d02-40e3-a129-0b2bf89de9f0` | OBP-native identifiers. Simplest for OBP-familiar banks. |
| `BIC` | `KCBLKENX` | `IBAN` | `KE12KCBL0000001234567890` | Standard international routing. Preferred for European corridors. |
| `BIC` | `KCBLKENX` | `ACCOUNT_NUMBER` | `1234567890` | BIC + local account number. Common in African banking. |
| `MOBILE_PHONE` | `+254712345678` | `MOBILE_PHONE` | `+254712345678` | Mobile money routing (e.g. M-Pesa). Bank and account are the same identifier. |
| `BANK_ID` | `bank-ke-001` | `ACCOUNT_ID` | `acct-7bc9a8e4` | OBP API native identifiers. Assigned at bank registration. |

The OBP Bank Node resolves all schemes to OBP API identifiers before submitting to the OBP API. If a routing address cannot be resolved, the OBP Bank Node returns `OBP-BANK-NODE-ROUTING-001` (see error codes below).

The OBP Bank Node does not look up the beneficiary bank itself. It caches the ACTIVE rows of the OBP API's routing-scheme catalogue (`GET /obp/v7.0.0/routing-schemes`), refreshes them periodically, and checks that each scheme exists and that each address matches the scheme's pattern. It then sends the routing details inline in the OPEN_CORRIDOR Transaction Request, and the OBP API finds the beneficiary bank by matching them against each bank's `bank_routings`.

To learn which other banks are on the OBP host, and how to address them, a node or its UI can call `GET /obp/v5.1.0/banks`. It lists every bank on the OBP host with its `bank_routings`, which are the same scheme/address pairs a payment uses. An OBP host can also hold banks that are not in the corridor, so each Open Corridor bank carries the bank attribute `OPEN_CORRIDOR_PARTICIPANT` with the value `true`, and getBanks returns each bank's active attributes. The Bank Node UI's setup page sets the attribute on the bank it sets up, and its bank pickers list only banks that carry it. A bank's own systems can filter the list the same way.

Resolution is structurally a lookup table from routing scheme/address to (bank, home OBP host). In the current release every address resolves to the node's own OBP host, and an unresolvable address is a routing error (`OBP-BANK-NODE-ROUTING-001`). The table shape is deliberate: a future network of OBP hosts adds entries whose home OBP host is a peer, without changing how resolution works (see `ARCHITECTURE.md`, "Multi-host posture"). Note that `bank_id` is an opaque identifier, local to its OBP host — network-meaningful addresses such as a BIC belong in the bank's `bank_routings` entries, never encoded into the `bank_id` itself.

#### Why OPEN_CORRIDOR rather than COUNTERPARTY

The OPEN_CORRIDOR type avoids the need for pre-registered counterparties, which would require banks to explicitly provision each corridor before making a payment. With OPEN_CORRIDOR, the bank provides routing details inline at payment time. The OBP Bank Node handles counterparty resolution and any internal registration with the OBP API transparently — the bank never sees or manages counterparties.

#### Synchronous Response

The OBP Bank Node responds synchronously with an acknowledgement. This response does not mean the payment has been processed — it means the OBP Bank Node has accepted the instruction and will process it.

**HTTP 202 Accepted:**

```json
{
  "transaction_request_id": "4050046c-63b3-4868-8a22-14b4181d33a6",
  "type": "OPEN_CORRIDOR",
  "from": {
    "bank_id": "gh.29.uk",
    "account_id": "8ca8a7e4-6d02-40e3-a129-0b2bf89de9f0"
  },
  "to": {
    "other_bank_routing_scheme": "BIC",
    "other_bank_routing_address": "KCBLKENXXXX",
    "other_account_routing_scheme": "IBAN",
    "other_account_routing_address": "KE12KCBL0000001234567890"
  },
  "originator": {
    "name": "Acme Coffee Ltd",
    "address": "12 Market Street, Nairobi, Kenya",
    "account_routing": { "scheme": "IBAN", "address": "KE12KCBL0000009876543210" },
    "source": "explicit"
  },
  "value": {
    "currency": "KES",
    "amount": "50000.00"
  },
  "description": "Invoice payment INV-2026-0042",
  "status": "INITIATED",
  "promise_id": null,
  "promise_blockchain": null,
  "start_date": "2026-05-04T10:23:45Z",
  "challenge": null
}
```

| Field | Description |
|---|---|
| `transaction_request_id` | The Transaction Request ID — assigned by the OBP Bank Node and propagated to the OBP API. Use this to correlate status updates from Interface A2. |
| `status` | `INITIATED` on acceptance. Subsequent status updates are delivered via the CBS webhook (Interface A2). |
| `promise_id` | Transaction ID of the Promise record on the blockchain. Null until written. |
| `promise_blockchain` | Blockchain on which the Promise was written (currently `Cardano`). Null until written. |
| `challenge` | Always `null` — SCA is pre-complete. The OBP Bank Node never triggers a challenge flow. |

#### Note on `challenge: null`

In standard OBP, a Transaction Request may return a challenge if SCA is required. The OBP Bank Node explicitly suppresses this — the bank has already completed SCA before calling the OBP Bank Node. The OBP Bank Node submits the Transaction Request to OBP with a pre-auth context that bypasses the challenge flow.

#### Error Responses

| HTTP Status | Error | Description |
|---|---|---|
| `400` | `OBP-10001` | Incorrect JSON format |
| `400` | `OBP-40008` | Amount is zero or negative |
| `400` | `OBP-40003` | Currency mismatch with sending account |
| `401` | `OBP-BANK-NODE-AUTH-001` | Invalid or missing local secret |
| `422` | `OBP-BANK-NODE-ROUTING-001` | Routing address could not be resolved to an OBP API participant |
| `503` | `OBP-BANK-NODE-PLATFORM-001` | OBP API unreachable — instruction queued in local outbox |

Note: `503` with `OBP-BANK-NODE-PLATFORM-001` does not mean the payment is lost. The OBP Bank Node outbox holds the instruction and will submit it when connectivity is restored. The `transaction_request_id` returned in the 202 response can be used to query status.

---

### 3.3 Interface A2 — Credit Delivery (OBP Bank Node → Bank CBS)

**Purpose:** When the OBP API instructs the bank to credit a customer (an inbound payment arriving from another bank), the OBP Bank Node delivers the credit instruction to the bank's CBS.

The delivery mechanism is configurable. The OBP Bank Node supports multiple modes to accommodate the wide range of CBS capabilities found across African banks — from modern REST APIs to legacy systems with no API at all. The bank chooses the mode that fits their existing infrastructure. No CBS development is required for the database and file modes.

---

#### Delivery Mode 1: REST Webhook — OBP Format (Recommended)

The OBP Bank Node POSTs a credit notification to a URL configured in the OBP Bank Node config file. The request body uses OBP Transaction Request (OPEN_CORRIDOR) format — familiar to any bank already connected to OBP, and straightforward to implement for those that are not.

**Config:**
```yaml
delivery_mode: "webhook_obp"
credit_webhook_url: "http://bank-cbs/api/credit-notifications"
```

**Request:**
```
POST {credit_webhook_url}
Authorization: Bearer {OBP_BANK_NODE_LOCAL_SECRET}
Content-Type: application/json
```

```json
{
  "transaction_request_id": "4050046c-63b3-4868-8a22-14b4181d33a6",
  "netting_snapshot_id": "snap-3a4b5c6d-7e8f-9a0b-1c2d-3e4f5a6b7c8d",
  "netting_blockchain": "Cardano",
  "from": {
    "bank_id": "gh.29.uk",
    "bank_routing": {
      "scheme": "OBP",
      "address": "gh.29.uk"
    }
  },
  "to": {
    "bank_id": "ke.01.kcs",
    "account_id": "7bc9a8e4-5d02-40e3-b129-1c3bf89de9f1",
    "account_routing": {
      "scheme": "OBP",
      "address": "7bc9a8e4-5d02-40e3-b129-1c3bf89de9f1"
    }
  },
  "originator": {
    "name": "Acme Coffee Ltd",
    "address": "12 Market Street, Nairobi, Kenya",
    "account_routing": { "scheme": "IBAN", "address": "KE12KCBL0000009876543210" }
  },
  "value": {
    "currency": "KES",
    "amount": "50000.00"
  },
  "description": "Invoice payment INV-2026-0042",
  "value_date": "2026-05-04",
  "promise_id": "abc123def456...",
  "promise_blockchain": "Cardano"
}
```

| Field | Description |
|---|---|
| `transaction_request_id` | OBP Bank Node-local reference — use the `transaction_request_id` to track status. Use this to acknowledge and reconcile. |
| `transaction_request_id` | OBP Transaction Request ID from the originating payment. |
| `netting_snapshot_id` | Cardano Netting Snapshot this credit relates to. |
| `originator` | FATF Travel Rule data (`name`, `address`, `account_routing`) on the upstream payer, propagated from the sending bank's A1 call. |
| `from.bank_id` | Originating bank OBP identifier. |
| `to.bank_id` / `to.account_id` | Receiving bank and beneficiary account — this bank's identifiers. |
| `value.currency` / `value.amount` | Credit amount and currency. |
| `value_date` | Value date for the credit posting. |
| `promise_id` | Transaction ID of the Promise record on the blockchain. |
| `promise_blockchain` | Blockchain on which the Promise was written (currently `Cardano`). |

**Expected response — HTTP 200:**
```json
{
  "status": "ACCEPTED",
  "cbs_reference": "CBS-TXN-20260504-98765"
}
```

---

#### Delivery Mode 2: REST Webhook — ISO 20022 JSON Format

For banks whose CBS teams prefer ISO 20022 field naming. The payload is semantically equivalent to a `camt.054` Bank-to-Customer Credit Notification, expressed in JSON rather than XML. Field names follow ISO 20022 conventions with an OBP Bank Node extension block for OBP Bank Node-specific fields.

**Config:**
```yaml
delivery_mode: "webhook_iso20022"
credit_webhook_url: "http://bank-cbs/api/payments/credit"
```

**Request:**
```
POST {credit_webhook_url}
Authorization: Bearer {OBP_BANK_NODE_LOCAL_SECRET}
Content-Type: application/json
```

```json
{
  "BkToCstmrDbtCdtNtfctn": {
    "GrpHdr": {
      "MsgId": "{transaction_request_id}",
      "CreDtTm": "2026-05-04T10:23:45Z"
    },
    "Ntfctn": {
      "Id": "4050046c-63b3-4868-8a22-14b4181d33a6",
      "Acct": {
        "Id": {
          "Othr": {
            "Id": "7bc9a8e4-5d02-40e3-b129-1c3bf89de9f1",
            "SchmeNm": "OBP"
          }
        }
      },
      "Ntry": {
        "Amt": {
          "value": "50000.00",
          "Ccy": "KES"
        },
        "CdtDbtInd": "CRDT",
        "Sts": "BOOK",
        "BookgDt": "2026-05-04",
        "ValDt": "2026-05-04",
        "AddtlNtryInf": "Invoice payment INV-2026-0042",
        "RltdPties": {
          "Dbtr": {
            "Agt": {
              "FinInstnId": {
                "Othr": {
                  "Id": "gh.29.uk",
                  "SchmeNm": "OBP"
                }
              }
            }
          }
        }
      }
    }
  },
  "obp_bank_node": {
      "netting_snapshot_id": "snap-3a4b5c6d-7e8f-9a0b-1c2d-3e4f5a6b7c8d",
  "netting_blockchain": "Cardano",
    "promise_id": "abc123def456...",
    "promise_blockchain": "Cardano"
  }
}
```

Note: the `OBP Bank Node` block is a non-standard extension following the ISO 20022 convention for supplementary data. The abbreviations are unavoidable in ISO 20022 — this is why Mode 1 (OBP format) is recommended for most banks.

**Expected response — HTTP 200:**
```json
{ "status": "ACCEPTED", "cbs_reference": "CBS-TXN-20260504-98765" }
```

---

#### Delivery Mode 3: Database Write

The OBP Bank Node writes the credit instruction directly to a staging table in the bank's database. The bank's CBS polls this table and processes credits from it. No webhook endpoint required — no REST development at the bank.

This is the recommended mode for banks with legacy CBS systems that have no REST API.

**Config:**
```yaml
delivery_mode: "database"
db_host: "cbs-db.bank.local"
db_port: 5432
db_name: "cbs_staging"
db_username: "obp_writer"
db_password: "..."
db_table: "obp_credit_instructions"
```

**The OBP Bank Node writes a row to `obp_credit_instructions`:**

| Column | Type | Value |
|---|---|---|
| `transaction_request_id` | varchar | OBP Transaction Request ID |
| `netting_snapshot_id` | varchar | Cardano Netting Snapshot ID |
| `to_account_id` | varchar | Beneficiary account ID |
| `currency` | char(3) | ISO 4217 currency code |
| `amount` | decimal(18,5) | Credit amount |
| `description` | varchar | Payment description |
| `value_date` | date | Value date |
| `promise_id` | varchar | Transaction ID of the Promise record on the blockchain |
| `promise_blockchain` | varchar | Blockchain on which the Promise was written (e.g. `Cardano`) |
| `status` | varchar | `PENDING` on insert |
| `cbs_reference` | varchar | Null on insert; CBS writes its reference here on processing |
| `created_at` | timestamp | Insert timestamp |
| `processed_at` | timestamp | Null on insert; CBS writes timestamp here on processing |

The OBP Bank Node polls the table and considers a row acknowledged when `status` is updated to `PROCESSED` and `cbs_reference` is populated. Unprocessed rows older than 24 hours trigger a Record 4 Exception on Cardano.

Supported databases: PostgreSQL, MySQL, Oracle, Microsoft SQL Server.

---

#### Delivery Mode 4: File Drop

The OBP Bank Node writes a JSON file to a watched directory. The bank's CBS file watcher picks it up and processes it. Works with any CBS regardless of age or technology.

**Config:**
```yaml
delivery_mode: "file"
file_drop_path: "/shared/credit-notifications/inbound/"
file_format: "json"        # or "csv"
acknowledgement_path: "/shared/credit-notifications/acknowledged/"
```

The OBP Bank Node writes `{transaction_request_id}.json` to `file_drop_path`. The CBS processes it and moves/copies an acknowledgement file to `acknowledgement_path`. File format matches the OBP JSON body from Mode 1.

---

#### Retry Behaviour (Modes 1 and 2)

If the bank's CBS webhook does not return HTTP 200:

- Attempt 1: immediate
- Attempt 2: 30 seconds
- Attempt 3: 5 minutes
- Attempt 4: 30 minutes
- Attempt 5+: hourly, up to 24 hours

After 24 hours without acknowledgement, the OBP Bank Node raises a Record 4 (Exception) on Cardano and alerts the OBP API. The credit obligation remains open and visible to both banks and their regulators — it cannot be silently lost.

---

## 3.4 OBP Bank Node Partial OBP API Proxy — Implemented Endpoints

The OBP Bank Node implements a subset of the OBP API. Banks call these endpoints on `localhost:{OBP_BANK_NODE_PORT}` exactly as they would call them on an OBP host. The OBP Bank Node proxies, enriches, or handles each call as appropriate.

The URLs name the OBP host and your bank there, as OBP-API's own URLs name a bank: `{OBP_HOST}` is the host (and port, if it has one) of the OBP-API the payment is made on, for example `obp-api.example.com`, and `{BANK_ID}` is your bank's id on that OBP host. A bank on several OBP hosts has a different `{BANK_ID}` on each. `GET /obp-bank-node/v5.1.0/hosts` lists the OBP hosts the node is on, with your bank on each. A URL naming an OBP host the node is not on, or another bank, is answered with 404 `OBP-BANK-NODE-NOT-FOUND-001`.

| Method | OBP Endpoint | OBP Bank Node Behaviour |
|---|---|---|
| `POST` | `/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks/{BANK_ID}/transaction-requests` | Core payment initiation — see Section 3.2. Submits to OBP API via OBP REST. Writes Cardano Promise record. |
| `GET` | `/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks/{BANK_ID}/transaction-requests/{TRANSACTION_REQUEST_ID}` | Returns current status of a Transaction Request including OBP Bank Node-specific fields (`promise_id`, `promise_blockchain`, `netting_snapshot_id`, `netting_blockchain`, `settlement_id`, `settlement_system`). |
| `GET` | `/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks/{BANK_ID}/transaction-requests` | Returns list of Transaction Requests submitted via this OBP Bank Node. |
| `GET` | `/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks/{BANK_ID}/settlements` (`POST` to settle), `.../settlements/{KEY}`, `.../settlements/{KEY}/corridor` | This bank's settlements on the OBP host, and the settle trigger. |
| `GET` | `/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks/{BANK_ID}/incoming-settlements` | Settlements this bank receives as creditor on the OBP host. |
| `GET` | `/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks/{BANK_ID}/evidence`, `.../evidence/{TRANSACTION_REQUEST_ID}` | Credits this bank received on the OBP host. |
| `GET` | `/obp-bank-node/v5.1.0/settlement-capacity` | Whether the node's settlement account can pay what its bank owes, for the whole node (one account pays for every OBP host). Lists settlements it has been instructed to pay and not paid, then its payments not yet in a settlement (an upper bound: payments the other way are netted off at settle time). For each, what paying it would take at the current rate plus a buffer (`settlement.capacity_buffer_percent`, default 5), and whether the account covers it, counting in that order. The balance is read in the background every `settlement.capacity_refresh_secs` (default 300) and after each settlement payment, because a Cardano wallet lookup can take over a minute. An estimate that only informs: it never stops a settlement. |
| `GET` | `/obp-bank-node/v5.1.0/hosts` | The OBP hosts the node is on, with the bank's `bank_id`, accounts and Interface C state on each. |
| `GET` | `/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks` | Returns that OBP host's getBanks (`GET /obp/v5.1.0/banks`) unchanged: every bank on the OBP host with its `bank_routings`, so the bank can see which other banks it can pay and how to address them. Mirrors OBP-API's own `GET /banks`. |
| `GET` | `/obp-bank-node/v5.1.0/health` | OBP Bank Node health and connection status (see Section 9). |

### Version Support

The OBP Bank Node currently exposes a single version prefix: `/obp-bank-node/v5.1.0/`. Additional version aliases (e.g. forwards-compatibility for a future `v5.2.0`, or backwards-compatibility to `v5.0.0`) can be added by routing the extra prefixes to the same internal handlers when a deployment requires it. Pre-emptive multi-version routing was rejected as route duplication without users.

### Non-Implemented Endpoints

Calls to OBP endpoints not listed above return:

```json
{
  "error": "OBP-BANK-NODE-NOT-PROXIED",
  "message": "This OBP endpoint is not implemented in the OBP Bank Node. Use the OBP API directly for this operation.",
  "obp_endpoint": "/obp-bank-node/v5.1.0/banks/..."
}
```

---

## 4. Interface B — Outbound to OBP API (OBP Transaction Request)

The OBP Bank Node calls the upstream OBP REST API to submit a Transaction Request. This is the standard OBP Transaction Request (COUNTERPARTY) endpoint:

```
POST {OBP_API_URL}/obp-bank-node/v5.1.0/banks/{BANK_ID}/accounts/{ACCOUNT_ID}/views/owner/transaction-request-types/OPEN_CORRIDOR/transaction-requests
```

The OBP Bank Node authenticates to the OBP API using OAuth2 credentials provisioned during bank registration. The OBP Bank Node maps the Interface A1 request body directly to this OBP call — no translation required since the formats are identical.

---

## 5. Interface C — Inbound from OBP API (RabbitMQ)

Wire pattern follows OBP-API's existing RabbitMQ connector (see `obp-api/.../rabbitmq/RabbitMQUtils.scala`):

- **Queue**: the bank's own `obp_bank_node_queue`, on the bank's own vhost (configurable as `request_queue`, but OBP-API always publishes to `obp_bank_node_queue`). It is deliberately not `obp_rpc_queue`, which OBP-API's RabbitMQ Connector uses for Adapters: a Bank Node and an Adapter reading one queue would take each other's messages.
- **Pattern**: request/reply RPC. OBP-API publishes a request with AMQP properties `MessageId` (operation name), `CorrelationId` (UUID), and `ReplyTo` (per-request reply queue). The OBP Bank Node dispatches on `MessageId`, processes, and publishes a JSON inbound envelope back to `ReplyTo` with the same `CorrelationId`.
- **Reply envelope**:
  ```json
  {
    "inboundAdapterCallContext": { "correlationId": "..." },
    "status": { "errorCode": "", "backendMessages": [] },
    "data": { ... }
  }
  ```
  On handler error, `status.errorCode` carries the failure reason. On unknown `MessageId`, `errorCode` is `OBP-BANK-NODE-NOT-IMPLEMENTED`.

The following message types (AMQP `MessageId` values) are recognised:

| MessageId | Description | OBP Bank Node Action |
|---|---|---|
| `obp_credit_notification` | OBP API instructs bank to credit a customer | Check the promise on the chain (see below), then call the Interface A2 webhook |
| `obp_netting_snapshot` | New netting snapshot published | Write to local log; used for Cardano record reconciliation |
| `obp_settlement_instruction` | OBP API instructs settlement | Initiate settlement via the indicated system (Cardano / CHAPS / NIBSS / …) |
| `obp_status_update` | Transaction Request status changed | Update local status record; visible via the south-side status query endpoint |

---

## 6. Interface D — Cardano Blockchain

The OBP Bank Node writes and reads the five Cardano record types defined in the OBP Architecture Decisions document:

| Record | When Written | OBP Bank Node Role |
|---|---|---|
| Record 1 — Promise | On outbound payment submission | OBP Bank Node writes after OBP Transaction Request accepted |
| Record 2 — Netting Snapshot | Triggered by OBP API | OBP Bank Node receives via RabbitMQ; writes to Cardano |
| Record 3 — On-Chain Settlement | If ADA bearer settlement used | OBP Bank Node initiates ADA transfer; transaction IS Record 3 |
| Record 4 — Exception | On unresolvable error | OBP Bank Node writes to signal dispute/failure |
| Record 5 — Settlement Reference | On settlement confirmation | OBP Bank Node writes to close netting snapshot |

The OBP Bank Node uses the bank's configured Cardano wallet address and signing key (held in HSM or config) for on-chain operations.

### Checking a promise on the chain before crediting

A credit notification is not trusted on its own. On Cardano, the receiving node credits its customer only when all of these hold:

1. The salt and preimage in the message give the commitment in the message.
2. The promise named by `promise_id` is on the chain, at least `settlement.finality_depth` blocks deep. The node's chain follower keeps every Open Corridor record it sees, from any bank, so it can find it.
3. That transaction is a promise (`obp.promise.v1`) carrying the same commitment.
4. It was signed by the wallet the sending bank published: `promise_signer_address` in the message, which OBP-API takes from the CARDANO routing on that bank's incoming settlement account.
5. That wallet is the one the node remembers for the sending bank (`promise_signer_bank_id`). The node remembers the wallet its operator accepted in that bank's introduction (below). With no introduction accepted, it remembers a bank's wallet the first time one of its promises passes these checks.

Until the promise is on the chain and deep enough, the node replies `OBP-BANK-NODE-PROMISE-NOT-CONFIRMED`, and OBP-API sends the message again later. A wrong commitment replies `OBP-BANK-NODE-COMMITMENT-MISMATCH`. A promise signed by another wallet replies `OBP-BANK-NODE-PROMISE-SIGNER-MISMATCH`. A published wallet different from the remembered one replies `OBP-BANK-NODE-PROMISE-SIGNER-CHANGED`. OBP-API parks those three for an operator. `promise_signer_bank_id` and `promise_signer_address` are required in every credit notification: one without them is a bad message. OBP-API refuses a promise report from a bank that has not published its wallet (OBP-40078), so it never sends a notification without them. A message missing any of the fields the check needs replies `OBP-BANK-NODE-BAD-MESSAGE`, and nothing is credited.

If a bank's wallet really has changed, the operator deletes that bank's row from the `promise_signers` table of the evidence database. The next resend then remembers the new wallet. With the mock blockchain, there are no other banks' promises to read, so credits rest on the message alone, and the node says so at startup.

### Introductions

Two banks agree on the chain which wallet each signs with, before any payment.

1. Bank A's operator calls `POST /obp-bank-node/v5.1.0/hosts/{obp_host}/banks/{bank_id}/introductions` with `to_bank_id` and `to_wallet`. The node pays the minimum (1 ADA) to bank B's wallet. The transaction metadata carries only `{schema: obp.introduction.v1, commitment, ts}`: the commitment is a salted SHA-256 over the details (the OBP host, both banks and wallets, the introduction it answers, and the time). The node keeps the details and salt and returns them, for bank A to give bank B by other means.
2. Bank B's node finds introductions paid to its wallet through its chain follower. `GET …/introductions` lists them, with those it sent.
3. Bank B's operator checks the introduction independently, for example by contacting bank A, and accepts it with `POST …/introductions/{tx_id}/accept`, naming the bank. If the details and salt are given too, the node checks them against the commitment, and checks that they name the signing wallet, its own wallet and that bank. The introduction must be `settlement.finality_depth` blocks deep. Accepting makes the introducing wallet the one that bank's promises must be signed with, replacing any remembered before. The node then pays an introduction back to that wallet as the reply.
4. Bank A's operator accepts the reply the same way. Accepting a reply sends nothing more.

The public sees that two wallets set up a relationship, and when, but not which banks they are. An accepted introduction is never sent automatically: the operator's independent check is what gives it meaning.

### Commitment Preimage Rule

The Record 1 Promise commitment is `SHA-256(salt ‖ canonical_instruction)`; only the hash reaches the chain. The v1 preimage binds `transaction_request_id`, `originating_bank_id`, `originating_account_id`, and the original instruction payload. Because `originating_bank_id` is local to its OBP host, a v1 commitment can only be verified by a party that knows that OBP host's identifiers.

Committed rule: any preimage revision (v2) MUST additionally bind network-scoped routing identifiers — a `bank_routing` scheme/address pair (e.g. `BIC` + address) for both the originating and beneficiary banks, and the originating OBP host — so that any party in a network of OBP hosts can verify a revealed commitment without knowledge of any OBP host's local identifiers. A preimage change never invalidates prior commitments (each record carries its schema version), but v2 is a prerequisite for payments across OBP hosts.

---

## 7. Configuration

The OBP Bank Node is configured via a single YAML file (`obp-bank-node-config.yaml`) provided by the OBP API at registration:

```yaml
obp_bank_node:
  port: 8088
  local_secret: "change-me-on-first-run"

# The OBP hosts the node is on, each with the bank there. One entry for a bank on one OBP host.
hosts:
  - obp_api:
      # The OBP host is the host (and port) of base_url, here localhost:8080.
      base_url: "http://localhost:8080"
      # OAuth2 client credentials (machine-to-machine), read from the environment variables
      # named here. Secrets are never written in this file.
      token_url: "http://localhost:8080/oauth2/token"
      client_id_env: "OBP_BANK_NODE_CLIENT_ID"
      client_secret_env: "OBP_BANK_NODE_CLIENT_SECRET"
      # scope: "..."          # optional
      # Alternative: a pre-obtained DirectLogin token, from an environment variable.
      # direct_login_token_env: "OBP_BANK_NODE_DIRECT_LOGIN_TOKEN"
    rabbitmq:
      # Defaults match the rabbitmq:3-management Docker image:
      #   AMQP        amqp://guest:guest@localhost:5672/
      #   Management  http://localhost:15672  (guest / guest)
      host: "localhost"
      port: 5672
      username: "guest"
      password: "guest"
      virtual_host: "/"
      request_queue: "obp_bank_node_queue"
    bank:
      bank_id: "ke.01.kcs"
      account_id: "7bc9a8e4-5d02-40e3-b129-1c3bf89de9f1"
      view_id: "owner"

cardano:
  wallet_address: "addr1q..."
  signing_key_path: "/secrets/cardano.skey"
  network: "preprod"
  ogmios_url: "ws://localhost:1337"

cbs_delivery:
  # Choose mode: webhook_obp | webhook_iso20022 | database | file
  mode: "webhook_obp"

  # Mode: webhook_obp or webhook_iso20022
  webhook:
    url: "http://bank-cbs/api/credit-notifications"
    timeout_seconds: 30

  # Mode: database
  database:
    host: "cbs-db.bank.local"
    port: 5432
    name: "cbs_staging"
    username: "obp_writer"
    password: "..."
    table: "obp_credit_instructions"
    driver: "postgresql"   # postgresql | mysql | oracle | sqlserver

  # Mode: file
  file:
    drop_path: "/shared/credit-notifications/inbound/"
    acknowledgement_path: "/shared/credit-notifications/acknowledged/"
    format: "json"         # json | csv

telemetry:
  type: "prometheus"
  port: 9090
  log_level: "INFO"
```

---

## 8. Status Query Endpoint

The OBP Bank Node exposes a status endpoint for the bank to query the state of a payment instruction:

```
GET http://localhost:{OBP_BANK_NODE_PORT}/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks/{BANK_ID}/transaction-requests/{TRANSACTION_REQUEST_ID}
```

**Response:**

```json
{
  "transaction_request_id": "4050046c-63b3-4868-8a22-14b4181d33a6",
  "status": "COMPLETED",
  "promise_id": "abc123def456...",
  "promise_blockchain": "Cardano",
  "netting_snapshot_id": "snap-3a4b5c6d-7e8f-9a0b-1c2d-3e4f5a6b7c8d",
  "netting_blockchain": "Cardano",
  "settlement_id": "def456abc789...",
  "settlement_system": "Cardano",
  "created_at": "2026-05-04T10:23:45Z",
  "settled_at": "2026-05-07T09:15:00Z"
}
```

**Possible Status Values:**

| Status | Description |
|---|---|
| `INITIATED` | OBP Bank Node has accepted the instruction; not yet submitted to OBP API |
| `SUBMITTED` | Submitted to OBP API via OBP Transaction Request |
| `PROMISE_WRITTEN` | Cardano Promise record (Record 1) confirmed on-chain |
| `PENDING_NETTING` | Awaiting inclusion in a Netting Snapshot |
| `PENDING_SETTLEMENT` | Netting Snapshot published; awaiting settlement |
| `COMPLETED` | Settlement confirmed; Record 5 written to Cardano |
| `EXCEPTION` | Exception raised; Record 4 written to Cardano |

---

## 9. Health and Readiness

```
GET http://localhost:{OBP_BANK_NODE_PORT}/health
GET http://localhost:{OBP_BANK_NODE_PORT}/ready
```

**Health response:**

```json
{
  "status": "healthy",
  "service": "OBP-Open-Corridor-Client",
  "version": "0.1.0",
  "connections": {
    "obp_api": "connected",
    "rabbitmq": "connected",
    "cardano": "connected"
  },
  "timestamp": "2026-05-04T10:00:00Z"
}
```

---

## 10. Security Considerations

1. The south-side REST endpoint (Interface A1) binds to `localhost` only by default. It MUST NOT be exposed on any network interface accessible outside the bank's network without additional authentication.
2. The `OBP_BANK_NODE_LOCAL_SECRET` must be rotated on first deployment and stored in the bank's secrets management system.
3. The Cardano signing key must be stored in an HSM where possible. File-based key storage (`signing_key_path`) is acceptable for development and lower-tier deployments.
4. All outbound connections to the OBP API use TLS 1.3 minimum.
5. RabbitMQ credentials are provisioned per-bank by the OBP API and should be stored in the bank's secrets management system, not in plaintext config files.
6. The OBP Bank Node logs all Interface A1 requests and Interface A2 webhook calls with full request/response bodies (excluding the `OBP_BANK_NODE_LOCAL_SECRET`) for audit purposes.
7. The bank's Cardano signing key doubles as the bank's network identity (see `ARCHITECTURE.md`, "Multi-host posture"). Key rotation MUST preserve identity: a rotation is recorded as a succession record signed by the outgoing key, naming the incoming key. A rotated key's prior signatures and commitments remain valid for their period of use.

---

## 11. Outbox and Resilience

The OBP Bank Node maintains a local SQLite outbox for all outbound messages. If the OBP API or RabbitMQ is unreachable:

- Interface A1 calls are acknowledged to the bank with HTTP 202 and queued in the outbox
- The outbox is replayed on reconnection in strict order
- Outbox entries are kept until the bank decides otherwise: `outbox.retention_days` (default 0, keep everything) deletes finished entries older than that many days. An entry holds the commitment salt and the full payment request, so the period should follow the bank's record-keeping obligations
- The outbox survives container restarts (mounted as a Docker volume)

This ensures no payment instruction is lost due to intermittent connectivity — important for the African network environments the OBP Bank Node is designed for.

---

## 12. Getting Started

### Step 1 — Register with OBP API

Contact TESOBE to register your bank on the OBP API network. You will receive:

- OBP OAuth2 credentials for the OBP API
- RabbitMQ connection credentials
- Ogmios URL of the bank's `cardano-node` (or managed provider)
- Your bank's OBP API `bank_id`
- A pre-populated `obp-bank-node-config.yaml`

### Step 2 — Deploy

```bash
docker pull tesobe/obp-bank-node:latest

docker run -d \
  --name obp-bank-node \
  -p 8088:8088 \
  -p 9090:9090 \
  -v /path/to/obp-bank-node-config.yaml:/app/obp-bank-node-config.yaml \
  -v /path/to/cardano.skey:/secrets/cardano.skey \
  -v /path/to/outbox:/app/outbox \
  tesobe/obp-bank-node:latest
```

### Step 3 — Implement Bank CBS Integration

Your CBS team implements two things:

1. **Call Interface A1** when a customer initiates an outbound interbank payment — `POST localhost:8088/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks/{BANK_ID}/transaction-requests`

2. **Receive Interface A2** — expose a webhook endpoint at your configured `CBS_CREDIT_WEBHOOK_URL` that accepts the credit notification body and posts the credit to the beneficiary account.

### Step 4 — Sandbox Testing

A sandbox OBP API is available at `https://apisandbox.openbankproject.com`. Use sandbox credentials to test the full payment flow before connecting to production.

### Step 5 — Certification

Complete the OBP Bank Node certification checklist (provided separately). Passing certification is required before connecting to the production OBP API.

---

## 13. Open Questions

1. Should the OBP Bank Node support batched payment submission (multiple Transaction Requests in a single Interface A1 call) for banks with high transaction volumes?
2. Cardano signing key management — define HSM integration path and supported HSM vendors for production deployments.
3. Should the OBP Bank Node support a callback/webhook alternative to polling for Interface A1 status updates — i.e. the OBP Bank Node calls the bank's CBS when a payment reaches `COMPLETED` or `EXCEPTION` status?

---
---

## 14. Bank Interface Essentials

*This section is intended for bank technical teams evaluating or beginning an OBP Bank Node integration. It summarises everything your team needs to know in plain terms — without requiring knowledge of the OBP API internals, Cardano, or RabbitMQ.*

---

### What is the OBP Bank Node?

The OBP Bank Node is a small piece of software you run inside your own network. It connects your Core Banking System (CBS) to the interbank payment network. You do not need to run any OBP API infrastructure — the platform is hosted by TESOBE. The OBP Bank Node handles all communication with the platform on your behalf.

Think of it like a SWIFT Alliance client — it sits inside your network, talks to the outside world, and gives your CBS a simple local interface.

---

### What your team needs to implement

You need to implement exactly two things:

**1. Send a payment instruction to the OBP Bank Node (outbound payments)**

When one of your customers initiates a cross-border interbank payment, your CBS calls a local REST endpoint on the OBP Bank Node. This is the same format as an OBP Transaction Request — if your team already knows OBP, there is nothing new to learn.

```
POST http://localhost:8088/obp-bank-node/v5.1.0/hosts/{OBP_HOST}/banks/{BANK_ID}/transaction-requests
Authorization: Bearer {your-local-secret}
Content-Type: application/json

{
  "value": {
    "currency": "KES",
    "amount": "50000.00"
  },
  "description": "Invoice payment INV-2026-0042",
  "to": {
    "other_bank_routing_scheme": "BIC",
    "other_bank_routing_address": "KCBLKENX",
    "other_account_routing_scheme": "ACCOUNT_NUMBER",
    "other_account_routing_address": "1234567890"
  },
  "originator": {
    "name": "Acme Coffee Ltd",
    "address": "12 Market Street, Nairobi, Kenya",
    "account_routing": { "scheme": "IBAN", "address": "KE12KCBL0000009876543210" }
  }
}
```

The OBP Bank Node responds immediately with an acknowledgement and a `transaction_request_id`. Your CBS stores this reference. Everything else — submitting to the OBP API, writing to the blockchain, netting — is handled by the OBP Bank Node automatically.

**2. Receive a credit instruction from the OBP Bank Node (inbound payments)**

When a payment arrives for one of your customers from another participating bank, the OBP Bank Node delivers a credit instruction to your CBS. You choose how it is delivered based on what your CBS can handle:

| Mode | What your CBS does | Best for |
|---|---|---|
| REST webhook (OBP format) | Expose one HTTP endpoint | Banks with a REST API |
| REST webhook (ISO 20022 JSON) | Expose one HTTP endpoint | Banks preferring ISO 20022 naming |
| Database write | OBP Bank Node writes to your staging table; CBS polls it | Legacy CBS with no REST API |
| File drop | OBP Bank Node writes a file; CBS picks it up | Any CBS, no integration work |

For most banks we recommend the REST webhook (OBP format). For banks with legacy systems, the database write mode requires zero CBS development — the OBP Bank Node does all the work.

---

### What the credit instruction looks like (OBP format)

```
POST {your-configured-url}
Authorization: Bearer {your-local-secret}
Content-Type: application/json

{
  "transaction_request_id": "4050046c-63b3-4868-8a22-14b4181d33a6",
  "from": {
    "bank_id": "gh.29.uk",
    "bank_routing": {
      "scheme": "OBP",
      "address": "gh.29.uk"
    }
  },
  "to": {
    "bank_id": "ke.01.kcs",
    "account_id": "7bc9a8e4-5d02-40e3-b129-1c3bf89de9f1",
    "account_routing": {
      "scheme": "OBP",
      "address": "7bc9a8e4-5d02-40e3-b129-1c3bf89de9f1"
    }
  },
  "originator": {
    "name": "Acme Coffee Ltd",
    "address": "12 Market Street, Nairobi, Kenya",
    "account_routing": { "scheme": "IBAN", "address": "KE12KCBL0000009876543210" }
  },
  "value": {
    "currency": "KES",
    "amount": "50000.00"
  },
  "description": "Invoice payment INV-2026-0042",
  "value_date": "2026-05-04",
  "promise_id": "abc123def456...",
  "promise_blockchain": "Cardano"
}
```

Your CBS should respond with HTTP 200 to confirm the credit has been accepted for posting:

```json
{ "status": "ACCEPTED", "cbs_reference": "CBS-TXN-20260504-98765" }
```

That is the entire integration surface. Your CBS does not need to know about the OBP API, RabbitMQ, Cardano, or netting. The OBP Bank Node handles all of that.

---

### What you do NOT need to implement

- Any RabbitMQ client or configuration
- Any Cardano wallet or blockchain integration
- Any OBP API calls
- Any counterparty registration or corridor setup before making payments
- Any SCA/challenge flow — your existing customer authentication applies; the OBP Bank Node never challenges

---

### Routing — how to identify the beneficiary

You provide the beneficiary's routing details inline with each payment. The OBP Bank Node resolves them to OBP API identifiers automatically. Supported routing combinations:

| Scheme | Example use |
|---|---|
| `BIC` + `IBAN` | European payments |
| `BIC` + `ACCOUNT_NUMBER` | African interbank payments |
| `MOBILE_PHONE` + `MOBILE_PHONE` | M-Pesa and mobile money |
| `OBP` + `OBP` | Banks already using OBP |
| `BANK_ID` + `ACCOUNT_ID` | OBP API native identifiers |

If a routing address cannot be resolved to an OBP API participant, the OBP Bank Node returns a clear error — no silent failures.

---

### Deployment

The OBP Bank Node is delivered as a Docker container. To deploy:

```bash
docker pull tesobe/obp-bank-node:latest

docker run -d \
  --name obp-bank-node \
  -p 8088:8088 \
  -v /path/to/obp-bank-node-config.yaml:/app/obp-bank-node-config.yaml \
  -v /path/to/outbox:/app/outbox \
  tesobe/obp-bank-node:latest
```

TESOBE provides the pre-populated `obp-bank-node-config.yaml` with your bank's credentials when you register. You configure:

- Your bank ID and account ID
- Your CBS delivery mode and URL (or database/file path)
- Your local secret for authenticating calls between your CBS and the OBP Bank Node

Everything else in the config is pre-filled by TESOBE.

---

### Connectivity requirements

The OBP Bank Node makes outbound connections only. Your firewall needs to allow outbound TCP from the OBP Bank Node container to:

| Destination | Port | Purpose |
|---|---|---|
| `api.openbankproject.com` | 443 | OBP API REST API |
| `rmq.openbankproject.com` | 5672 | RabbitMQ (or 5671 for TLS) |
| Cardano node / managed provider (Ogmios) | 1337 (or 443 if managed/TLS) | Blockchain record writing |

No inbound ports need to be opened to the internet. The OBP Bank Node does not expose any public endpoint.

---

### Reliability — what happens when connectivity is lost

The OBP Bank Node is designed for African network environments where connectivity is intermittent. All outbound payment instructions are written to a local outbox before transmission. If the OBP API is unreachable, your CBS still receives an immediate acknowledgement and the OBP Bank Node queues the instruction and retries automatically when connectivity is restored. No payment instruction is lost due to a network outage.

For inbound credit deliveries, if your CBS is temporarily unavailable, the OBP Bank Node retries for up to 24 hours. If delivery cannot be confirmed after 24 hours, the situation is flagged on the OBP API and your TESOBE account manager is alerted.

---

### How to get started

1. Contact TESOBE to register your bank on the OBP API network
2. TESOBE provides your `obp-bank-node-config.yaml`, credentials, and sandbox access
3. Deploy the OBP Bank Node Docker container in your test environment
4. Call the payment initiation endpoint from your CBS test environment
5. Confirm you can receive a credit instruction via your chosen delivery mode
6. Complete the OBP Bank Node certification checklist
7. Go live on the production OBP API

---

*Questions? Contact the TESOBE team: obp@tesobe.com*

---

## 15. OBP Bank Node Dashboard

The OBP Bank Node includes a built-in web dashboard accessible at `http://localhost:{OBP_BANK_NODE_PORT}/dashboard`. It provides real-time visibility into the bank's cross-border payment activity — for operations, treasury, and compliance teams — without requiring access to the OBP API or any blockchain tooling directly.

The dashboard is read-only. All data is sourced from the OBP Bank Node's local outbox database and the Cardano API. It is intended for internal bank use only and is bound to localhost by default.

---

### 15.1 Operations View

For the bank's payments and operations team. Shows the current state of all payment activity flowing through the OBP Bank Node.

**Outbound Payments**

A live table of all outbound payment instructions submitted by the bank's CBS, showing:

- `transaction_request_id` — with a link to query the OBP API for full detail
- Beneficiary routing (scheme and address)
- Amount and currency
- Current status (`INITIATED` → `PROMISE_WRITTEN` → `PENDING_NETTING` → `PENDING_SETTLEMENT` → `COMPLETED` / `EXCEPTION`)
- `promise_id` — with a direct link to the Cardano explorer for that transaction
- Time in current status
- Any exception detail

**Inbound Credits**

A live table of all inbound credit instructions received from the OBP API, showing:

- `transaction_request_id`
- Originating bank
- Beneficiary account
- Amount and currency
- Delivery mode used (REST / database / file)
- Delivery status (delivered and acknowledged / retrying / failed)
- `promise_id` with Cardano explorer link

**Exceptions**

A dedicated alert panel showing any Record 4 (Exception) events — payments that could not be completed or credits that could not be delivered. Each exception shows the full detail and the Cardano record link. This panel is empty in normal operation.

---

### 15.2 Treasury View

For the bank's treasury team. Shows the bank's current net position across all active corridors.

**Net Positions by Corridor**

A table showing, for each active bank pair and currency:

- Corridor (e.g. Bank A ↔ Bank B, KES)
- Gross outbound since last netting snapshot
- Gross inbound since last netting snapshot
- Current net position (positive = we are owed; negative = we owe)
- Last netting snapshot date and amount
- Next scheduled netting event
- Gross-to-net ratio for this corridor

**ADA Settlement Balance**

The bank's current ADA wallet balance available for settlement, shown alongside:

- Projected ADA required for next netting settlement (based on current net positions and current ADA/local currency rate)
- Buffer status (sufficient / low / critical)
- Link to top up (informational — the actual top-up is done outside the OBP Bank Node)

**Netting Snapshot History**

A timeline of past netting snapshots, each showing:

- Snapshot ID with Cardano explorer link
- Currencies and amounts netted
- Settlement system used (`Cardano`, `CHAPS`, `NIBSS` etc.)
- Settlement status and confirmation reference

---

### 15.3 Compliance View

For the bank's compliance and audit team. Provides a complete, independently verifiable audit trail.

**Transaction Audit Trail**

Full detail for any transaction, searchable by `transaction_request_id`, date range, amount, or counterparty bank. Each record shows the complete lifecycle:

1. Payment initiated (timestamp, CBS reference)
2. Submitted to OBP API (OBP Transaction Request ID)
3. Promise written to blockchain (`promise_id`, `promise_blockchain`, Cardano explorer link)
4. Included in netting snapshot (`netting_snapshot_id`, Cardano link)
5. Settlement confirmed (`settlement_id`, `settlement_system`, confirmation reference)

**Cardano Record Verification**

For any transaction, the dashboard provides a direct link to each on-chain record on the Cardano explorer. Compliance teams can independently verify that the OBP Bank Node's records match the blockchain — without needing any blockchain expertise. The link opens the Cardano explorer at the exact transaction.

**Export**

All views support CSV and PDF export for regulatory reporting. Exports include full audit trail data and on-chain references.

---

### 15.4 Technical View

For the bank's IT team. Shows the health and connectivity status of the OBP Bank Node.

- OBP API connection status and latency
- RabbitMQ connection status, queue depth, last message received
- Cardano API connection status and last block seen
- Outbox status — number of queued items, oldest item age
- Recent error log
- OBP Bank Node version and config summary (credentials redacted)

This is an extension of the existing health endpoint (Section 9) rendered as a visual dashboard.

---

### 15.5 Dashboard Access Control

The dashboard is accessible on localhost only by default. To make it available to internal bank teams on the corporate network, set:

```yaml
dashboard:
  enabled: true
  bind_address: "0.0.0.0"   # default: "127.0.0.1"
  port: 8081                  # separate from the API port
  auth:
    enabled: true
    username: "admin"
    password: "..."           # change on first deployment
```

The dashboard does not expose any write operations. It is read-only by design.

---

---

## 16. Implementation — Technology Decisions

### 16.1 Language: Rust

The OBP Bank Node is implemented in Rust. `ARCHITECTURE.md` is the source of
truth for this decision and its rationale (Cardano's serious tooling — `pallas`,
`cardano-multiplatform-lib`, `oura`, `mithril` — is Rust, and doing Cardano
natively avoids running a Rust sidecar from a Go node). Summary of properties:

1. **Single static binary** — compiles to one self-contained binary (musl static
   linking). Docker images are small (~20MB), no runtime dependencies.
2. **Low memory footprint** — targets <50MB RAM, for deployment alongside CBS
   software on constrained hardware in African banking environments.
3. **Cardano tooling is native** — chain codecs, transaction building, and the
   Ogmios client all run in-process; no second language for the chain code.
4. **Fast startup** — ready in milliseconds after `docker run`.
5. **Async concurrency** — `tokio` handles the node's concurrent concerns (RabbitMQ
   consumer, REST server, Cardano writer, outbox worker) in one runtime.

### 16.2 Key Dependencies

See `ARCHITECTURE.md` → "Library picks" for the authoritative crate list. Summary:

| Concern | Crate | Notes |
|---|---|---|
| Async runtime | `tokio` (multi-thread) | Forced by every other async crate |
| REST API server | `axum` + `tower-http` | Tokio-native router (south side) |
| HTTP client (OBP) | `reqwest` | OBP API client + webhook delivery |
| RabbitMQ client | `lapin` | Tokio-native AMQP |
| SQLite outbox | `sqlx` | Async, compile-time-checked queries |
| Cardano / Ogmios | `pallas` + `cardano-multiplatform-lib` + custom Ogmios client over `tokio-tungstenite` | JSON-RPC over WebSocket to local cardano-node |
| Configuration | `figment` | YAML + env + CLI layered |
| Logging | `tracing` + `tracing-subscriber` | Structured JSON output |
| Metrics | `metrics` + `metrics-exporter-prometheus` | Prometheus scrape endpoint |
| Errors | `thiserror` (library) + `anyhow` (binary) | Typed enums / glue layer |

### 16.3 Project Structure

A Cargo workspace with two crates. See `ARCHITECTURE.md` → "Crate layout" for the
authoritative tree and the reasoning (Cardano deps are heavy, so chain code is
isolated in `obp-blockchain` to keep `obp-bank-node` fast to rebuild).

```
OBP-Bank-Node/
├── Cargo.toml                  # workspace root
├── Cargo.lock
├── crates/
│   ├── obp-bank-node/          # main binary
│   │   └── src/
│   │       ├── main.rs
│   │       ├── config.rs       # figment-based layered config
│   │       ├── rest/           # axum south-side API (A1/A2)
│   │       ├── amqp/           # lapin RabbitMQ consumer (Interface C)
│   │       ├── outbox/         # sqlx SQLite outbox (durability)
│   │       ├── delivery/       # CBS delivery modes (webhook OBP / ISO 20022 / db / file)
│   │       ├── obp_api/        # reqwest client + OAuth2 (Interface B)
│   │       └── health.rs
│   └── obp-blockchain/         # backend trait + impls (Interface D)
│       └── src/
│           ├── lib.rs          # BlockchainBackend trait, chain-agnostic types
│           ├── cardano/        # CardanoBackend (pallas + CML + Ogmios)
│           └── mock.rs         # MockBackend for tests
├── docker/
│   ├── docker-compose.cardano.yml
│   └── cardano-bootstrap.sh
├── docs/
├── obp-bank-node-config.yaml.example
├── README.md
└── ARCHITECTURE.md
```

### 16.4 Core Interfaces

The OBP Bank Node is built around traits that keep concerns cleanly separated.
The blockchain trait is the load-bearing one (see `ARCHITECTURE.md` →
"Blockchain backend layer" for the rules that keep it chain-agnostic):

```rust
#[async_trait]
pub trait BlockchainBackend: Send + Sync {
    async fn write_promise(&self, p: &PromiseRecord) -> Result<TxReference>;
    async fn write_settlement(&self, s: &SettlementRecord) -> Result<TxReference>;
    async fn write_exception(&self, e: &ExceptionRecord) -> Result<TxReference>;
    async fn confirm(&self, r: &TxReference) -> Result<ConfirmationStatus>;
}
```

Delivery (how credits reach the CBS) and the OBP API client (Interface B) sit
behind their own traits in the same way. Each has a `Mock` implementation for
tests and a real implementation for production, so they are swappable without
touching callers.

Note: `BlockchainBackend` is the pluggable chain backend — it is deliberately
**not** called a "connector" so the word stays reserved for the OBP-API
Connector concept. See the terminology note in `ARCHITECTURE.md`.

### 16.5 Repository

```
github.com/OpenBankProject/OBP-Bank-Node
```

GNU Affero General Public License v3.0 (AGPLv3).

---


*© TESOBE GmbH 2026 — OBP Bank Node Project*
