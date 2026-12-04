// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! Reads the chain through Ogmios chain-sync, block by block, and keeps every Open Corridor record in the store. It starts where it got to last time, else at the configured start block, else at the tip, and follows rollbacks.

// Progress is shared with the web pages.
use std::sync::{Arc, Mutex};
// Timeouts and the reconnect pause.
use std::time::Duration;

// Ogmios requests are JSON.
use serde_json::{json, Value};
// Progress is reported to the pages as JSON.
use serde::Serialize;
// Log lines.
use tracing::{info, warn};

// The nodes' own Ogmios session.
use obp_blockchain::cardano::ogmios::{OgmiosError, OgmiosSession};

// Decoding blocks.
use crate::record::{parse_step, parse_tip, Step};
// Keeping what was read.
use crate::store::{Point, Store};

// How many recent blocks to remember for carrying on after a restart or a rollback.
const KEEP_POINTS: usize = 32;
// nextBlock waits on the server until a block comes; this long without one means the connection is dead.
const NEXT_BLOCK_WAIT: Duration = Duration::from_secs(900);
// The wait for every other request.
const CALL_WAIT: Duration = Duration::from_secs(15);
// The pause before connecting again.
const RECONNECT_PAUSE: Duration = Duration::from_secs(5);
// While catching up, save the cursor at least this often, in blocks.
const SAVE_EVERY_BLOCKS: u64 = 200;
// Within this many slots of the tip, save after every block.
const NEAR_TIP_SLOTS: u64 = 600;
// Ogmios's error code when none of the offered points is on its chain.
const INTERSECTION_NOT_FOUND: i64 = 1000;

// How far the reader has got, for the pages.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Progress {
    // Whether Ogmios is connected.
    pub connected: bool,
    // The slot of the last block read.
    pub read_slot: Option<u64>,
    // Its height.
    pub read_height: Option<u64>,
    // The chain tip's slot, as Ogmios last reported it.
    pub tip_slot: Option<u64>,
    // Its height.
    pub tip_height: Option<u64>,
    // The last connection problem, if any.
    pub last_error: Option<String>,
}

// Shared progress.
pub type SharedProgress = Arc<Mutex<Progress>>;

// What the reader needs to know.
#[derive(Debug, Clone)]
pub struct Reader {
    // ws://host:port of Ogmios.
    pub ogmios_url: String,
    // mainnet, preprod or preview.
    pub network: String,
    // The block to start from on the very first run; None starts at the tip.
    pub start: Option<Point>,
}

impl Reader {
    // Read the chain for ever, connecting again after any problem.
    pub async fn run(self, store: Store, progress: SharedProgress) {
        // Each pass is one connection.
        loop {
            // Read until the connection fails.
            if let Err(error) = self.follow(&store, &progress).await {
                // Say what went wrong.
                warn!(ogmios_url = %self.ogmios_url, %error, "chain reader disconnected; connecting again");
                // Show it on the pages too.
                let mut shared = progress.lock().expect("progress lock");
                // Not connected any more.
                shared.connected = false;
                // Why.
                shared.last_error = Some(error);
            }
            // Wait a little before trying again.
            tokio::time::sleep(RECONNECT_PAUSE).await;
        }
    }

    // One connection: find where to carry on from, then read block after block.
    async fn follow(&self, store: &Store, progress: &SharedProgress) -> Result<(), String> {
        // Connect.
        let mut session = OgmiosSession::connect(&self.ogmios_url).await.map_err(|error| error.to_string())?;
        // Where we got to last time.
        let (mut points, _) = store.cursor().await.map_err(|error| error.to_string())?;
        // Agree a starting block with Ogmios.
        let intersection = self.intersect(&mut session, store, &mut points).await.map_err(|error| error.to_string())?;
        // Log it.
        info!(?intersection, "chain reader started");
        // Connected now.
        {
            // Update the shared progress.
            let mut shared = progress.lock().expect("progress lock");
            // Connected.
            shared.connected = true;
            // No problem now.
            shared.last_error = None;
        }
        // Blocks read since the cursor was last saved.
        let mut unsaved: u64 = 0;
        // Read for as long as the connection lasts.
        loop {
            // The next step of the chain.
            let response = session.request("nextBlock", json!({}), NEXT_BLOCK_WAIT).await.map_err(|error| error.to_string())?;
            // Where the tip is now.
            let tip = parse_tip(&response);
            // What the step was.
            match parse_step(&response, &self.network) {
                // A new block.
                Ok(Step::Forward(block)) => {
                    // Remember it as a point to carry on from.
                    points.push(Point { slot: block.slot, id: block.id.clone() });
                    // Keep only the latest few.
                    if points.len() > KEEP_POINTS {
                        // Drop the oldest.
                        points.drain(..points.len() - KEEP_POINTS);
                    }
                    // One more block not yet saved.
                    unsaved += 1;
                    // Whether we are close to the tip.
                    let near_tip = tip.map_or(true, |(tip_slot, _)| tip_slot.saturating_sub(block.slot) < NEAR_TIP_SLOTS);
                    // Save when there are records, when close to the tip, or every so often while catching up.
                    if !block.records.is_empty() || near_tip || unsaved >= SAVE_EVERY_BLOCKS {
                        // Say when a record is found.
                        for record in &block.records {
                            // One line per record.
                            info!(tx_id = %record.tx_id, kind = %record.kind, slot = record.slot, "Open Corridor record read");
                        }
                        // Keep the records and the cursor together.
                        store.save_block(&block, &points).await.map_err(|error| error.to_string())?;
                        // Nothing unsaved now.
                        unsaved = 0;
                    }
                    // Update the shared progress.
                    let mut shared = progress.lock().expect("progress lock");
                    // The block just read.
                    (shared.read_slot, shared.read_height) = (Some(block.slot), Some(block.height));
                    // The tip.
                    if let Some((tip_slot, tip_height)) = tip {
                        // As Ogmios reported it.
                        (shared.tip_slot, shared.tip_height) = (Some(tip_slot), Some(tip_height));
                    }
                }
                // A rollback.
                Ok(Step::Backward(slot)) => {
                    // How many points there were before.
                    let before = points.len();
                    // Keep only points still on the chain.
                    points.retain(|point| slot.is_some_and(|cut| point.slot <= cut));
                    // Every session starts with a rollback to its starting block, which drops nothing; only a real one is worth a warning.
                    if points.len() < before {
                        // Say so.
                        warn!(?slot, "the chain rolled back");
                    }
                    // Forget the records that are gone, and save the points.
                    store.roll_back(slot, &points).await.map_err(|error| error.to_string())?;
                    // The reader is now back at the rollback point.
                    progress.lock().expect("progress lock").read_slot = slot;
                }
                // A block we cannot read: say so and carry on, the stream itself is fine.
                Err(error) => warn!(%error, "skipping a nextBlock answer that could not be read"),
            }
        }
    }

    // Agree a starting block: the remembered points, else the start block, else the tip.
    async fn intersect(&self, session: &mut OgmiosSession, store: &Store, points: &mut Vec<Point>) -> Result<Value, OgmiosError> {
        // Carry on from the remembered points, newest first, if there are any.
        if !points.is_empty() {
            // Offer them all.
            let offered: Vec<Value> = points.iter().rev().map(|point| json!({"slot": point.slot, "id": point.id})).collect();
            // Ask Ogmios which it knows.
            match session.request("findIntersection", json!({ "points": offered }), CALL_WAIT).await {
                // One of them.
                Ok(intersection) => return Ok(intersection),
                // None of them: the node's chain has moved on without us.
                Err(OgmiosError::Rpc { code: INTERSECTION_NOT_FOUND, .. }) => {
                    // Say so.
                    warn!("none of the remembered blocks is on the chain; starting again from the start block");
                    // Forget them.
                    points.clear();
                    // And in the store too; the records stay, and any read again are simply replaced.
                    store.save_points(points).await.map_err(|error| OgmiosError::Protocol(error.to_string()))?;
                }
                // Any other problem ends this connection.
                Err(error) => return Err(error),
            }
        }
        // Next, the configured start block.
        if let Some(start) = &self.start {
            // Offer it.
            match session.request("findIntersection", json!({ "points": [{"slot": start.slot, "id": start.id}] }), CALL_WAIT).await {
                // Ogmios knows it.
                Ok(intersection) => return Ok(intersection),
                // It does not: a wrong block, or another network.
                Err(OgmiosError::Rpc { code: INTERSECTION_NOT_FOUND, .. }) => warn!(slot = start.slot, id = %start.id, "the start block is not on this chain; starting at the tip"),
                // Any other problem ends this connection.
                Err(error) => return Err(error),
            }
        }
        // Last, the tip.
        let tip = session.request("queryNetwork/tip", json!({}), CALL_WAIT).await?;
        // Offer just its slot and id.
        session.request("findIntersection", json!({ "points": [{"slot": tip.get("slot"), "id": tip.get("id")}] }), CALL_WAIT).await
    }
}
