// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Open Corridor observer: shows what anyone can read about Open Corridor from the public chain.
//!
//! It reads Cardano through Ogmios, keeps every transaction under the Open Corridor metadata label in its own SQLite file, and serves pages that show those records, the wallets that signed them and what each one reveals. Its settings name an Ogmios endpoint and nothing else: it has no wallet key, no salt, and no way to reach a Bank Node, RabbitMQ or OBP-API, so what it shows is what the public can see.

// Shared progress between the reader and the pages.
use std::sync::{Arc, Mutex};

// Errors with context.
use anyhow::Context;
// Settings from a YAML file and the environment.
use figment::providers::{Env, Format, Serialized, Yaml};
// The settings builder.
use figment::Figment;
// Settings are read with serde.
use serde::{Deserialize, Serialize};
// Log lines.
use tracing::info;

// Reading the chain.
mod follow;
// Decoding records.
mod record;
// Keeping records.
mod store;
// Pages and JSON.
mod web;

// Tests that need the whole app.
#[cfg(test)]
mod tests;

// The settings file, read from the working directory if it is there.
const CONFIG_FILE: &str = "open-corridor-observer.yaml";

// The observer's settings. Each has a default, so it runs with no file against a local preprod Ogmios.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    // The address the pages are served on.
    pub listen: String,
    // ws://host:port of Ogmios.
    pub ogmios_url: String,
    // mainnet, preprod or preview.
    pub network: String,
    // The SQLite file the records are kept in.
    pub database: String,
    // The block to start reading from on the first run; leave it out to start at the tip.
    pub start: Option<store::Point>,
    // The block explorer transactions link to.
    pub explorer_url: String,
}

impl Default for Config {
    // Local preprod, from before the first Open Corridor record.
    fn default() -> Self {
        // Every setting.
        Config {
            // Only this machine, on a port the Bank Node demo does not use.
            listen: "127.0.0.1:8097".into(),
            // The Ogmios the Bank Node demo runs.
            ogmios_url: "ws://localhost:1337".into(),
            // The pre-production testnet.
            network: "preprod".into(),
            // Next to where it is started.
            database: "./open-corridor-observer.db".into(),
            // The last preprod block before 14 June 2026, the day the nodes started writing under the Open Corridor label.
            start: Some(store::Point { slot: 125_711_923, id: "d95d8d357dee2c8b0742ba36aa7c7fa867a578c60f66ba3637a16cbae306e38a".into() }),
            // Cardanoscan for preprod.
            explorer_url: "https://preprod.cardanoscan.io".into(),
        }
    }
}

// Read the settings: the defaults, then the file, then OBSERVER_* environment variables.
fn load_config() -> anyhow::Result<Config> {
    // Later sources win.
    Figment::from(Serialized::defaults(Config::default()))
        // The file, if there is one.
        .merge(Yaml::file(CONFIG_FILE))
        // For example OBSERVER_LISTEN=0.0.0.0:8097.
        .merge(Env::prefixed("OBSERVER_"))
        // Into the struct.
        .extract()
        // Say where the problem is.
        .context("reading the settings")
}

// Start the reader and the pages.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Log lines to standard output; RUST_LOG changes the level.
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).init();
    // The settings.
    let config = load_config()?;
    // Say what they are.
    info!(listen = %config.listen, ogmios_url = %config.ogmios_url, network = %config.network, database = %config.database, "starting the Open Corridor observer");
    // The Unix time of slot 0, which also checks the network name.
    let slot_zero_unix = record::slot_zero_unix(&config.network).context("network must be mainnet, preprod or preview")?;
    // Open the records file.
    let store = store::Store::open(&config.database).await.context("opening the database")?;
    // Shared progress.
    let progress: follow::SharedProgress = Arc::new(Mutex::new(follow::Progress::default()));
    // The chain reader.
    let reader = follow::Reader { ogmios_url: config.ogmios_url.clone(), network: config.network.clone(), start: config.start.clone() };
    // Run it in the background.
    tokio::spawn(reader.run(store.clone(), progress.clone()));
    // The pages.
    let app = web::router(web::AppState { store, progress, network: config.network.clone(), explorer_url: config.explorer_url.clone(), slot_zero_unix });
    // Listen.
    let listener = tokio::net::TcpListener::bind(&config.listen).await.with_context(|| format!("listening on {}", config.listen))?;
    // Say where.
    info!("pages at http://{}", config.listen);
    // Serve until stopped.
    axum::serve(listener, app).await.context("serving the pages")
}
