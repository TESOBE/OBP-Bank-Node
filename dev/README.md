# Two Bank Nodes on localhost

Everything in `dev/` is for running the full Open Corridor round trip on one machine: two banks,
each with its own Bank Node and UI, one OBP-API between them, RabbitMQ, and a real `cardano-node`
on the Cardano **preprod** testnet. The only stand-in is the banks' core banking system
(`cbs_stub.py`).

```
 UI A :8091 ──► Node A :8088 ─┐                              ┌─ Node B :8089 ◄── UI B :8092
 (bank A)       (debtor)      │  REST (client credentials)   │  (creditor)        (bank B)
                              ├────────► OBP-API :8080 ◄─────┤
                              │  RabbitMQ :5672, one vhost   │
                              │  per bank (/bank.<bank_id>)  │
                              │                              │
                              └──► Ogmios :1337 ◄────────────┘──► CBS stub :9009
                                   cardano-node (preprod)         (credit notifications)
```

Before running it, read [`../DOCS/TLDR.md`](../DOCS/TLDR.md), then
[`ARCHITECTURE.md`](../DOCS/ARCHITECTURE.md) and [`INTERFACES.md`](../DOCS/INTERFACES.md).
[`FIVE_STEPS.md`](../DOCS/FIVE_STEPS.md) explains, in plain language, what the UI shows at each step.

## Scripts to control the local stack

The same list is on each UI's help page (for example http://localhost:8091/help). The scripts in `dev/` and `docker/` are in this repository; run them from its root. The others are in the workspace's `commands/_helpers`.

### Start everything

Run one of these in a terminal of your own. Each opens one terminal window per service.

| Script | What it does |
|---|---|
| `/srv/work/workspace_2026/commands/_helpers/open_dev_env --oc` | Opens the terminals and Zed windows for the whole local stack. With --oc it also starts Cardano (cardano-node and Ogmios) and the second OBP host B: OBP-API B, its OBP-OIDC, Bank Node C and UI C. |
| `/srv/work/workspace_2026/commands/_helpers/open_dev_env_terminals_only --oc` | The same, without the Zed windows. |
| `/srv/work/workspace_2026/commands/_helpers/start_cardano.sh` | Starts cardano-node and Ogmios (preprod) on their own. The chain stays on disk, so a restart takes seconds. Ogmios answers on :1337. |

### Bank Nodes and UIs

The Bank Node scripts are in OBP-Bank-Node; run them from that folder.

| Script | What it does |
|---|---|
| `/srv/work/workspace_2026/commands/_helpers/bank_nodes_restart.sh` | Stops nodes A, B and C and UIs A, B and C, builds once, then starts all six in the background and waits until each answers. Use it after a change to the code or to the UI's pages. Logs: /tmp/obp-bank-node-a.log to -c.log, /tmp/obp-bank-ui-a.log to -c.log. |
| `dev/start_node_a.sh, dev/start_node_b.sh, dev/start_node_c.sh` | Start one node in the current terminal: A on :8088, B (the hub, on both OBP hosts) on :8089, C on :8093. Stop it with Ctrl+C. |
| `dev/start_ui_a.sh, dev/start_ui_b.sh, dev/start_ui_c.sh` | Start one UI in the current terminal: A on :8091, B on :8092, C on :8094. Stop it with Ctrl+C. |
| `dev/up.sh check` | Checks that what the nodes need is running. dev/up.sh setup waits for OBP-API and RabbitMQ, then runs the setup scripts. |

### OBP host B (localhost:8081)

OBP host A is OBP-API on :8080 with its OBP-OIDC on :9000, both started by open_dev_env.

| Script | What it does |
|---|---|
| `/srv/work/workspace_2026/commands/_helpers/obp_api_b_restart.sh` | Starts OBP-API B on :8081 with the jar OBP-API A was last built into. If B runs an older build, it is restarted, so B always runs the same code as A. Log: /tmp/obp-api-b.log. |
| `/srv/work/workspace_2026/commands/_helpers/obp_api_b_stop.sh` | Stops OBP-API B. A is not touched. |
| `/srv/work/workspace_2026/commands/_helpers/obp_api_b_oidc_start.sh` | Starts B's OBP-OIDC on :9001. Start OBP-API B first. Log: /tmp/obp-oidc-b.log. |
| `/srv/work/workspace_2026/commands/_helpers/obp_api_b_oidc_stop.sh` | Stops B's OBP-OIDC. |
| `/srv/work/workspace_2026/commands/_helpers/obp_api_b_cardano.sh start|stop` | Starts or stops OBP-API B, its OBP-OIDC and Cardano together, in the right order. |
| `/srv/work/workspace_2026/commands/_helpers/obp_api_b_frontend_start.sh portal|api-manager` | Starts Portal B (http://127.0.0.1:5194) or API Manager B (http://127.0.0.1:3013). Stop them with obp_api_b_frontend_stop.sh. Build them first with obp_api_b_frontend_build.sh. |

### Set up (once; safe to run again)

Each of these skips what already exists.

| Script | What it does |
|---|---|
| `dev/create_consumers.sh` | Creates the nodes' and UIs' Consumers on OBP host A and writes their logins to dev/local.env. |
| `dev/setup_rabbitmq.sh` | Creates each bank's RabbitMQ vhost and user. |
| `dev/setup_obp.sh` | Sets up the banks on OBP host A: corridor and settlement accounts, routing schemes, each node's view and access, routing policies and settlement addresses. |
| `/srv/work/workspace_2026/commands/_helpers/obp_api_b_setup.sh` | One-off setup for OBP-API B: its database, runtime folder and secrets. |
| `/srv/work/workspace_2026/commands/_helpers/obp_api_b_bank_node_setup.sh` | Sets up Bank C on OBP host B for node C, and gives each bank its settlement address. |
| `/srv/work/workspace_2026/commands/_helpers/obp_api_b_add_bank_b.sh` | Adds Bank B to OBP host B, so Bank B is the hub between the two OBP hosts. |
| `/srv/work/workspace_2026/commands/_helpers/obp_api_b_frontend_setup.sh` | Creates the Consumers for Portal B and API Manager B. |
| `/srv/work/workspace_2026/commands/_helpers/sync_obp_consumers.sh` | Creates the Consumers for the local dev apps and writes their logins to each app's .env. Run it if a UI's setup page says 'Invalid client'. |

### Demo data and checks

| Script | What it does |
|---|---|
| `dev/run_roundtrip.sh` | Sends one payment from node A and follows it through every stage. |
| `dev/bump_banks.sh` | Moves the demo to a fresh set of bank ids, so the tables start empty. Nothing is deleted. |
| `docker/cardano-bootstrap.sh status` | Shows how far cardano-node has synced. The first sync from genesis takes 2 to 4 hours. |
| `/srv/work/workspace_2026/commands/_helpers/oc_remove_bank_h.sh` | Removes what is left of the old hub bank H. |

### Ports

| What | Port |
|---|---|
| OBP-API A, its OBP-OIDC | :8080, :9000 |
| OBP-API B, its OBP-OIDC | :8081, :9001 |
| Bank Nodes A, B, C | :8088, :8089, :8093 |
| UIs A, B, C | :8091, :8092, :8094 |
| Ogmios (Cardano) | :1337 |
| RabbitMQ, its management page | :5672, :15672 |
| CBS stub (the banks' core banking stand-in) | :9009 |

## What runs where

| What | Where | Notes |
|---|---|---|
| OBP-API | `http://localhost:8080` | one OBP host for both banks, `open_corridor_enabled=true`, on Postgres |
| OBP-OIDC | `http://localhost:9000` | the nodes' client-credentials tokens, and the login to the UIs' `/setup` pages |
| RabbitMQ | `:5672`, management `:15672` (guest/guest) | vhosts `/bank.<bank_id>`, users `bank_a_node` / `bank_b_node` |
| cardano-node + Ogmios | `ws://localhost:1337` | preprod; `docker/cardano-bootstrap.sh` |
| Node A | `http://localhost:8088` | `dev/node-a.yaml`, bank `rt.bank.a3`, Consumer `obp-bank-node-a`, wallet `secrets/cardano.skey` |
| Node B | `http://localhost:8089` | `dev/node-b.yaml`, bank `rt.bank.b3`, Consumer `obp-bank-node-b`, wallet `secrets/creditor.skey` |
| UI A / UI B | `http://localhost:8091` / `:8092` | `dev/ui-a.yaml` / `ui-b.yaml`; each fronts its own node only |
| CBS stub | `http://localhost:9009` | writes what it receives to `dev/data/cbs_received.jsonl` |

Both nodes run on Cardano: either side can be the debtor and settle. The bank ids end in a
generation number (`a3`, `b3`); `dev/bump_banks.sh` moves to a fresh pair (see below).

Each node is a **Platform App**: it calls OBP-API as itself, with its own Consumer and OAuth2
client credentials from OBP-OIDC. No person or stand-in user is involved. It needs:

- **Scopes** at its own bank: `CanAttachOpenCorridorPromise` (reporting each promise back) and
  `CanSettleOpenCorridor` (settling when an operator asks). At startup the node declares them
  (`PUT /obp/v7.0.0/consumers/current/platform-app`), so OBP-API's administrators see which are
  missing.
- **Consumer Account Access** to a view of each of its corridor accounts, to create the
  `OPEN_CORRIDOR_PROMISE` Transaction Requests. This is `_open-corridor-node` (`bank.view_id` in
  `node-*.yaml`), a custom view with only `can_add_transaction_request_to_any_account`. A Consumer
  can't be given the owner view.

`dev/setup_obp.sh` sets all of this up. See the Glossary entries "Platform Apps" and
"Consumer Account Access" in OBP-API.

## One-time setup

### 1. Tools

Rust ([rustup](https://rustup.rs)), Python 3 with `cryptography` (`pip install cryptography`),
`curl`, and Docker or Podman with compose. `psql` is optional: `create_consumers.sh` uses it to
recover the key and secret of a Consumer that already exists.

### 2. OBP-API and OBP-OIDC

Run [OBP-API](https://github.com/OpenBankProject/OBP-API) (`develop` from 6 November 2026 or
later: it needs Consumer Account Access) and [OBP-OIDC](https://github.com/OpenBankProject/OBP-OIDC)
next to it, on `:9000`. OBP-OIDC reads its clients from OBP-API's Consumers, so the Consumers
`create_consumers.sh` makes can log in with client credentials. In OBP-API's props
(`obp-api/src/main/resources/props/default.props`):

- `open_corridor_enabled=true`
- `db.url=jdbc:postgresql://...` (Postgres is recommended: `create_consumers.sh` reads an existing
  Consumer's secret from it, because OBP-API only returns a secret when the Consumer is created)
- the `oidc_operator_*` props that OBP-OIDC's README describes; `create_consumers.sh` logs in
  with them
- your own user in `super_admin_user_ids`; `setup_obp.sh` logs in as that user

Restart OBP-API after changing props. A props change made after the build is not in a jar
that was built before it.

### 3. RabbitMQ

With the management plugin, which `setup_rabbitmq.sh` uses:

```sh
docker run -d --name rabbitmq -p 5672:5672 -p 15672:15672 rabbitmq:3-management
```

(or a system RabbitMQ with `sudo rabbitmq-plugins enable rabbitmq_management`).

### 4. Cardano: cardano-node + Ogmios from a Mithril snapshot

```sh
docker/cardano-bootstrap.sh up            # create the stack
docker/cardano-bootstrap.sh mithril -y    # replace its chain DB with a certified snapshot
docker/cardano-bootstrap.sh status        # repeat until networkSynchronization is 1.0
```

[Mithril](https://mithril.network) downloads a signed snapshot of the preprod chain (about 20 GB,
verified against Mithril's keys) instead of replaying the chain from genesis, which takes 12 to
20 hours or more. After the download the node only catches up the last few hours. The snapshot is
made by a newer cardano-node than our image runs. If the logs say the ledger is being replayed,
the node is rebuilding its ledger state from the downloaded blocks. That is slower, but it is
not stuck and needs no network sync. Allow 30–50 GB of disk.

The chain DB stays in a Docker volume, so after `docker/cardano-bootstrap.sh down` (which frees
about 5 GB of memory), the next `up` resumes in seconds. More in
[`../docker/README.md`](../docker/README.md).

### 5. Wallets and test ADA

```sh
python3 dev/wallets.py              # creates secrets/cardano.skey + creditor.skey, prints both addresses
python3 dev/wallets.py --balance    # check the balances (works while Ogmios is still syncing)
```

Paste each address into the [Cardano testnet faucet](https://docs.cardano.org/cardano-testnets/tools/faucet)
(network **Preprod**). With an IOG faucet API key in `CARDANO_FAUCET_API_KEY`, `wallets.py`
requests the ADA itself. Keys never leave `secrets/` (gitignored), and an existing key is never
overwritten.

### 6. `dev/local.env` and the OBP Consumers

```sh
cp dev/local.env.example dev/local.env    # set RT_OBP_PROPS_FILE, RT_SA_USER, RT_SA_PASS
dev/create_consumers.sh                   # creates the 5 Consumers, writes their values to dev/local.env
```

The Consumers are:

- `obp-bank-node-a` and `obp-bank-node-b`: the nodes. Their key and secret are the OAuth2 client
  id and secret the node logs in to OBP-OIDC with.
- `obp-bank-node-roundtrip`: the DirectLogin consumer key the setup scripts' admin logs in with.
- `obp-bank-node-app-a` and `-b`: the UIs' `/setup` login, with redirect URLs
  `http://localhost:8091/setup/callback` and `:8092/setup/callback`.

`dev/local.env` is gitignored.

## Every time

```sh
dev/up.sh check     # what is missing
dev/up.sh           # set up OBP-API + RabbitMQ, start the CBS stub, both nodes and both UIs
dev/up.sh status
dev/up.sh stop
```

`dev/up.sh` runs, in order:

1. Waits for OBP-API and RabbitMQ.
2. Runs `setup_rabbitmq.sh`: the per-bank vhosts and users.
3. Runs `setup_obp.sh`: banks, routing schemes, the corridor and settlement accounts, the nodes'
   view on each corridor account and their Consumers' access to it, the nodes as Platform Apps
   with their Scopes, FX rates and broker registrations. It writes the admin's DirectLogin token
   (for `run_roundtrip.sh`) to `dev/env.sh`.
4. Starts `cbs_stub.py`.
5. Builds the nodes and UIs, then starts all four in the background, with logs in `dev/data/logs/`.

Everything is idempotent, so re-running is safe. The nodes fetch and refresh their own
client-credentials tokens. The admin token in `dev/env.sh` expires: run `dev/up.sh setup` again
before `run_roundtrip.sh` if it fails with an authentication error.

Prefer one terminal per process? Run `dev/up.sh setup` and `dev/up.sh cbs` first, then
`dev/start_node_a.sh`, `dev/start_node_b.sh`, `dev/start_ui_a.sh` and `dev/start_ui_b.sh`, each
in its own terminal.

Then, the first time for each bank generation:

1. Open `http://localhost:8091/setup`, log in as your OBP-API super admin, and **Apply** the
   missing items until everything is green. This is mainly the bank's CARDANO settlement address
   on `OBP-INCOMING-SETTLEMENT-ACCOUNT`. The section "The Bank Node as a Platform App" checks the
   node's Consumer: that it exists, is marked as a Platform App, holds its Scopes at this bank, and
   has access to its view on each corridor account. The page can fix all of these except creating
   the Consumer, which `dev/create_consumers.sh` does, because its secret goes to the node. Do the same on
   `http://localhost:8092/setup`. Each page sets up its own bank only, as two real banks would.
2. Send a payment from UI A (`http://localhost:8091`), and watch it arrive in UI B.

`dev/run_roundtrip.sh [amount]` does the same from the shell. It sends KES from A to B, waits
for the promise on chain, settles the pair, waits for finality (2 blocks, about 40 s), and shows
what node B and the CBS stub received. It prints a cardanoscan link for each transaction.

## Files

| File | What it does |
|---|---|
| `up.sh` | brings everything up in order, and has the `check` / `setup` / `cbs` / `status` / `stop` steps |
| `create_consumers.sh` | creates the five OBP Consumers and writes them to `local.env` |
| `setup_rabbitmq.sh`, `setup_obp.sh` | RabbitMQ and OBP-API data for the current bank pair, and the `env.sh` admin token |
| `start_node_a.sh` / `_b.sh`, `start_ui_a.sh` / `_b.sh` | start one process each (`cargo run`) |
| `node-a.yaml` / `node-b.yaml`, `ui-a.yaml` / `ui-b.yaml` | the nodes' and UIs' config |
| `wallets.py` | Cardano wallets, addresses, faucet, balances |
| `cbs_stub.py` | stand-in core banking system: books credits, or refuses a beneficiary whose name contains `_invalid` |
| `run_roundtrip.sh` | one full payment, from the shell |
| `bump_banks.sh` | moves to a fresh bank pair (`rt.bank.a3` to `a4`), so a demo starts with empty tables |
| `STATUS.md` | history: the log of the first round trip (July 2026), not current instructions |

Runtime state is in `dev/data/` (outbox, evidence and settlement databases per node, logs,
CBS receipts). It is gitignored. The databases hold commitment salts and originator data, so
don't share them.

## Starting over with fresh banks

```sh
dev/up.sh stop
dev/bump_banks.sh          # rt.bank.aN/bN -> aN+1/bN+1, new dev/data/node-*N+1 dirs, RabbitMQ vhosts
dev/up.sh                  # then Apply on both /setup pages again
```

Nothing is deleted: the old banks stay in OBP-API and their data stays in the old
`dev/data/node-*N` directories. The wallets and the nodes' Consumers carry over.

## Coming from the DirectLogin setup

Before 6 November 2026 the nodes logged in as the service users `rt.node.a` and `rt.node.b`, and
those users owned the corridor accounts. Your admin can't add the node's view to accounts it
doesn't own, so move to fresh banks once:

```sh
dev/up.sh stop
dev/create_consumers.sh    # adds obp-bank-node-a / -b to dev/local.env
dev/bump_banks.sh
dev/up.sh
```

The `rt.node.*` users are no longer used and can stay where they are.

## When something is wrong

- `dev/up.sh check` first.
- A node's log is in `dev/data/logs/node-a.log` / `node-b.log`. The node's own status:
  `curl localhost:8088/health`.
- "Invalid client" on a `/setup` login: the UI Consumer is missing or has a different redirect URL.
  Run `dev/create_consumers.sh` again.
- A node logs `OAuth2 token request` or `OAuth2 token endpoint returned` errors, or OBP-API
  answers 401: OBP-OIDC isn't running, or the node's client id or secret in `dev/local.env` is
  wrong (`dev/create_consumers.sh`).
- Payments are retried with a 403 from OBP-API: the node's Consumer lacks its access to the view
  (creating the promise) or a Scope (reporting it back). Run `dev/setup_obp.sh` again. At startup
  each node logs whether OBP-API accepted its Platform App declaration.
- Credit notifications stuck in PENDING: the bank's RabbitMQ vhost was missing when the node
  started. Run `dev/setup_rabbitmq.sh`, then restart the node.
- Settlement waits forever: Ogmios is not synced (`docker/cardano-bootstrap.sh status`), or the
  debtor's wallet has no tADA (`python3 dev/wallets.py --balance`).
