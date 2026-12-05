# Open Corridor observer

Shows what anyone can learn about Open Corridor from the public chain.

Each Bank Node writes a record to Cardano for each promise, settlement and exception, under transaction metadata label 5198160. The observer reads every block through Ogmios, keeps the Open Corridor records in its own SQLite file, and serves pages that show the records, the wallets that signed them, and what each kind of record reveals and keeps private.

It has no wallet key, no salt, and no connection to a Bank Node, RabbitMQ or OBP-API. Its only setting for the outside world is the Ogmios address. So what it shows is what the public can see. It depends on `obp-blockchain` only to read the chain and records exactly as the nodes write them.

## Run it

You need an Ogmios in front of a synced cardano-node. The Bank Node demo's one on `ws://localhost:1337` will do (`docker/cardano-bootstrap.sh up`, see `dev/README.md`).

From the repository root:

```sh
cargo run --release -p open-corridor-observer
```

Then open http://127.0.0.1:8097.

On the first run it reads preprod from 14 June 2026, the day the nodes started writing under the Open Corridor label. Catching up takes a while the first time (about 670,000 blocks by December 2026, around 15 minutes with a local Ogmios), and the header shows how far it has read. After that it follows the tip, and a restart carries on from where it stopped.

## Pages

- `/` Public Information: how many records of each type there are.
- `/promises` Promises per day, split by the wallet that made them, and a table per wallet. A promise names no other bank, so promises are kept apart from settlements.
- `/settlements` Money actually moving between banks in ADA: who paid whom, settlements per day by paying wallet, and a table per wallet.
- `/introductions` Which wallets have introduced themselves to each other, whether each introduction was answered, and how long that took: a graph and a table by pair of wallets.
- `/records` Every record, filtered by kind or wallet. Each opens `/record?tx=…` with everything it shows, including its metadata exactly as on the chain.
- `/wallets` What the chain shows about each wallet.
- `/verify` Check hashed details: if a bank gives you a record's details (the preimage) and salt, check that they give the commitment on the chain, as the receiving bank's node does.
- `/help` What it is, what each part of a record tells people, what stays private, and its settings.

The pages read JSON from `/api/status`, `/api/records`, `/api/records/{tx_id}`, `/api/wallets`, `/api/flows`, `/api/days/wallets?kind=…`, `/api/introductions` and `POST /api/verify`. `/alive` and `/health` are for monitoring.

## Settings

Each has a default. Set them in `open-corridor-observer.yaml` in the directory it is started from, or as environment variables with the `OBSERVER_` prefix.

| Setting | Default | What it is |
| --- | --- | --- |
| `listen` | `127.0.0.1:8097` | Where the pages are served. |
| `ogmios_url` | `ws://localhost:1337` | The Ogmios to read the chain through. Reading needs no key. |
| `network` | `preprod` | `mainnet`, `preprod` or `preview`. |
| `database` | `./open-corridor-observer.db` | Its SQLite file. It holds only what is on the chain: delete it to read the chain again from `start`. |
| `start` | the last preprod block before 14 June 2026 | The block to start from on the first run, as `slot` and `id`. Leave it out (`start: null`) to start at the tip. |
| `explorer_url` | `https://preprod.cardanoscan.io` | The block explorer transactions link to. |

For example:

```yaml
listen: "0.0.0.0:8097"
ogmios_url: "ws://ogmios.example:1337"
```

## Tests

`cargo test -p open-corridor-observer`. One test makes a promise with the nodes' own code over an instruction holding an amount, a name and an account number, writes its metadata the way `CardanoBackend::write_notary` does, reads it as the observer does, and checks that none of these nor the salt appears in any JSON the pages can fetch. When the nodes change what they write to the chain, change that test's metadata to match, so it keeps checking the real thing.
