#!/usr/bin/env bash
# Copyright (C) 2025-2026 TESOBE GmbH
# SPDX-License-Identifier: AGPL-3.0-or-later
# Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.
# Restart all the OBP Bank Nodes (A :8088, B :8089, C :8093) and their UIs (A :8091, B :8092, C :8094), for example to pick up a change in the code or in the UI's static files.
# It stops the running nodes and UIs (including ones started by hand in other terminals), builds both crates once, then starts all six in the background and waits until each one answers.
# OBP-API A and B, both OBP-OIDCs, RabbitMQ and Ogmios must already be running: this script does not touch them.
#
# Usage: dev/restart_nodes.sh
# Logs: /tmp/obp-bank-node-{a,b,c}.log and /tmp/obp-bank-ui-{a,b,c}.log (follow one with tail -f).
# Stop them again with: pkill -f 'target/debug/obp-bank-node'

set -euo pipefail

# The repository root, one level above this script.
REPO="$(cd "$(dirname "$0")/.." && pwd)"
# How long to wait for each node or UI to answer after it starts, in seconds.
START_TIMEOUT_SECONDS="${START_TIMEOUT_SECONDS:-120}"

# Each line: name, start script in dev/, port, and the path that answers 200 when it is up.
SERVICES="node-a start_node_a.sh 8088 /health
node-b start_node_b.sh 8089 /health
node-c start_node_c.sh 8093 /health
ui-a start_ui_a.sh 8091 /
ui-b start_ui_b.sh 8092 /
ui-c start_ui_c.sh 8094 /"

cd "$REPO"

# 1. Stop the running nodes and UIs. The pattern matches both binaries (obp-bank-node and obp-bank-node-ui); cargo run, their parent, then ends too.
echo "Stopping the Bank Nodes and UIs..."
pkill -f 'target/debug/obp-bank-node' || echo "   None were running."
for servicePort in $(echo "$SERVICES" | awk '{print $3}'); do
  waited=0
  while ss -ltn "( sport = :$servicePort )" | grep -q LISTEN; do
    if [ "$waited" -ge 30 ]; then
      echo "Port $servicePort is still in use after 30 seconds. Stop whatever holds it (ss -ltnp | grep $servicePort), then run this again."
      exit 1
    fi
    sleep 1
    waited=$((waited + 1))
  done
done

# 2. Build both crates once, so the six starts below do not each wait for cargo's build lock.
echo "Building the Bank Node and the UI..."
cargo build -p obp-bank-node -p obp-bank-node-ui

# 3. Start each one in the background, with its own log.
while read -r serviceName startScript servicePort healthPath; do
  logFile="/tmp/obp-bank-$serviceName.log"
  echo "Starting $serviceName (:$servicePort), log $logFile"
  nohup "./dev/$startScript" > "$logFile" 2>&1 &
done <<< "$SERVICES"

# 4. Wait until each one answers.
failed=0
while read -r serviceName startScript servicePort healthPath; do
  waited=0
  until curl -sf -o /dev/null -m 5 "http://localhost:$servicePort$healthPath"; do
    if [ "$waited" -ge "$START_TIMEOUT_SECONDS" ]; then
      echo "❌ $serviceName (:$servicePort) did not answer within $START_TIMEOUT_SECONDS seconds. See its log in /tmp."
      failed=1
      continue 2
    fi
    sleep 2
    waited=$((waited + 2))
  done
  echo "✅ $serviceName is up on :$servicePort"
done <<< "$SERVICES"

exit "$failed"
