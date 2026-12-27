// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

// OBP Bank Node UI — vanilla JS, no build step.
// The app displays; the nodes decide. Everything below is fetch + render.

const POLL_MS = 3000;
const CARDANOSCAN = "https://preprod.cardanoscan.io/transaction/";
// Where Cardanoscan shows a wallet: its balance and every transaction in or out.
const CARDANOSCAN_ADDRESS = "https://preprod.cardanoscan.io/address/";

let NODES = []; // [{name}] from /api/nodes, config order

const $ = (sel) => document.querySelector(sel);

async function getJson(url) {
  const resp = await fetch(url); // NOSONAR — called only with this page's own /api/ addresses
  const body = await resp.json().catch(() => null);
  return { ok: resp.ok, status: resp.status, body };
}

async function postJson(url, payload) {
  const resp = await fetch(url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });
  const body = await resp.json().catch(() => null);
  return { ok: resp.ok, status: resp.status, body };
}

const nodeUrl = (node, path) => `/api/nodes/${encodeURIComponent(node)}/${path}`;

function short(id, n = 12) {
  if (!id) return "";
  return id.length <= n ? id : id.slice(0, n) + "…";
}

function txLink(txId) {
  if (!txId) return "";
  return `<a href="${CARDANOSCAN}${txId}" target="_blank" rel="noopener" title="${txId}">${short(txId)}</a>`;
}

function chip(status) {
  const cls = (status || "unknown").toLowerCase().replace(/[^a-z]/g, "-");
  return `<span class="chip chip-${cls}">${status || "?"}</span>`;
}

function esc(s) {
  return String(s ?? "").replace(/[&<>"']/g, (c) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
  })[c]);
}

// A container's `data-limit` caps how many rows its tables show (the index
// shows the most recent few; the dedicated pages omit the attribute and show
// everything). Rows arrive from the node APIs newest first.
function rowLimit(el) {
  const n = Number(el.dataset.limit);
  return Number.isFinite(n) && n > 0 ? n : Infinity;
}

function moreLink(total, shown, href, what) {
  if (total <= shown) return "";
  return `<p class="more">showing ${shown} of ${total} · <a href="${href}">all ${what}</a></p>`;
}

// ---- header: node health -------------------------------------------------

async function renderHealth() {
  const parts = await Promise.all(NODES.map(async (n) => {
    const r = await getJson(nodeUrl(n.name, "health"));
    const up = r.ok && r.body && r.body.status === "healthy";
    const chain = up ? ` · ${esc(r.body.blockchain)}` : "";
    // "disabled" is a deliberate config; anything else non-connected means the
    // node cannot receive settlement instructions or credit notifications.
    const ifc = up && r.body.interface_c && !["connected", "disabled"].includes(r.body.interface_c);
    if (ifc) {
      return `<span class="node-chip warn" title="${esc(r.body.interface_c_detail || r.body.interface_c)}">
        ${esc(nodeName(n.name))} · up${chain} · AMQP ${esc(r.body.interface_c)}</span>`;
    }
    return `<span class="node-chip ${up ? "up" : "down"}">${esc(nodeName(n.name))} · ${up ? "up" : "down"}${chain}</span>`;
  }));
  // Group the node chips by the OBP host each node is on.
  // A hub node is on several OBP hosts, so it appears in each group.
  const groups = new Map();
  NODES.forEach((n, i) => {
    const names = hostNames(n.name);
    for (const name of names.length ? names : ["?"]) {
      if (!groups.has(name)) groups.set(name, []);
      groups.get(name).push(parts[i]);
    }
  });
  $("#node-health").innerHTML = [...groups].map(([name, chips]) =>
    `<span class="host-group"><span class="host-name" title="OBP host">${esc(name)}</span>${chips.join("")}</span>`,
  ).join("");
  void renderSendNodeAccount();
}

// Per-node /status (configuration detail: corridor_accounts map etc.).
// Fetched once per node — /status only changes on a node restart.
const NODE_STATUS = {};

async function fetchStatus(name) {
  if (!NODE_STATUS[name]) {
    const r = await getJson(nodeUrl(name, "status"));
    if (r.ok && r.body) NODE_STATUS[name] = r.body; // NOSONAR — the name is a node from this UI's own configuration
  }
  return NODE_STATUS[name];
}

// A node's own name, from its /status (the node's config `name`). This UI's config also names each node, and uses that name in its URLs; it is shown until the node's /status has answered.
function nodeName(uiName) {
  return NODE_STATUS[uiName]?.name || uiName;
}

// The OBP hosts a node is on, from its /status. One today;
// a hub node lists several.
function nodeHosts(name) {
  return NODE_STATUS[name]?.hosts || [];
}

function hostNames(name) {
  return nodeHosts(name).map((host) => host.host);
}

// The node's bank on an OBP host (the selected one unless named): its entry in the node's /status `hosts`, or null when the node is not on that OBP host.
function nodeHostEntry(node, host = CURRENT_HOST) {
  return nodeHosts(node).find((entry) => entry.host === host) || null;
}

// A URL for the node's bank on the selected OBP host: /hosts/HOST/banks/BANK_ID/PATH, mirroring OBP-API's own URLs. Null when the node is not on the selected OBP host.
function nodeBankUrl(node, path) {
  const entry = nodeHostEntry(node);
  if (!entry) return null;
  return nodeUrl(node, `hosts/${encodeURIComponent(entry.host)}/banks/${encodeURIComponent(entry.bank_id)}/${path}`);
}

// GET a URL from nodeBankUrl; a missing URL (node not on the selected OBP host) reads as a failed request.
async function getBankJson(url) {
  return url ? getJson(url) : { ok: false, status: 404, body: null };
}

// A node's heading in the tables: its name and the OBP host(s) it is on.
function nodeTitle(name) {
  const names = hostNames(name);
  return names.length
    ? `${esc(nodeName(name))} <span class="dim">· on ${esc(names.join(", "))}</span>`
    : esc(nodeName(name));
}

// ---- OBP host tabs ---------------------------------------------------------

// The UI shows one OBP host at a time: the
// tables, the Send and Settle forms and the latest settlement cover the nodes
// on the selected OBP host. The header still shows every node. The choice is
// kept in the browser, so it stays the same from page to page.
const HOST_KEY = "bank-node-ui:host";
// The tab for nodes whose /status has not answered, so their OBP host is not known.
const UNKNOWN_HOST = "?";
// A link can open a given OBP host's tab with ?host=HOST.
let CURRENT_HOST = new URLSearchParams(location.search).get("host")
  || localStorage.getItem(HOST_KEY) || "";

// The OBP hosts a node is on, or the unknown tab when its /status has not answered.
function nodeHostNames(name) {
  const names = hostNames(name);
  return names.length ? names : [UNKNOWN_HOST];
}

// Every OBP host any node is on, in the order of the configured nodes.
function allHosts() {
  return [...new Set(NODES.flatMap((n) => nodeHostNames(n.name)))];
}

// The OBP-API URL on an OBP host, from the first node on it.
function hostUrl(hostName) {
  for (const n of NODES) {
    const host = nodeHosts(n.name).find((h) => h.host === hostName);
    if (host) return host.obp_api_url;
  }
  return "";
}

// The nodes on the selected OBP host. A hub node is on several, so it is on several tabs.
function visibleNodes() {
  return NODES.filter((n) => nodeHostNames(n.name).includes(CURRENT_HOST));
}

// Draw the tab bar under the header, and keep the selection on an OBP host that
// exists. Returns true when the selection changed, so the caller can redraw.
function renderHostTabs() {
  const header = $("header");
  // The Network page shows every OBP host at once, so it has no tabs.
  if (!header || $("#network-view")) return false;
  const hosts = allHosts();
  const before = CURRENT_HOST;
  if (!hosts.includes(CURRENT_HOST)) CURRENT_HOST = hosts[0] || "";
  let nav = $("#host-tabs");
  if (!nav) {
    nav = document.createElement("nav");
    nav.id = "host-tabs";
    nav.className = "host-tabs";
    nav.setAttribute("aria-label", "OBP hosts");
    header.after(nav);
  }
  nav.innerHTML = hosts.map((name) => {
    const url = hostUrl(name);
    const title = name === UNKNOWN_HOST
      ? "nodes whose OBP host is not known yet: their /status has not answered"
      : `OBP host · OBP-API ${url}`;
    const active = name === CURRENT_HOST;
    return `<button type="button" class="host-tab${active ? " active" : ""}" data-host="${esc(name)}"
      title="${esc(title)}" aria-pressed="${active}">${esc(name)}</button>`;
  }).join("");
  return CURRENT_HOST !== before;
}

// Show another OBP host: redraw the tabs, the node pickers and the tables.
async function selectHost(name) {
  CURRENT_HOST = name;
  localStorage.setItem(HOST_KEY, name);
  renderHostTabs();
  await refillForms();
  await refresh();
}

// Read-only line under the Payment currency: the corridor account the
// promise TR for the entered currency will be booked on — or a warning when
// the node has no account for that currency (the node would refuse with
// OBP-BANK-NODE-ROUTING-001).
async function renderSendNodeAccount() {
  const el = $("#send-node-account");
  if (!el) return;
  const node = $("#send-node")?.value;
  if (!node) { el.textContent = ""; return; }
  await fetchStatus(node);
  // The node's bank on the selected OBP host.
  const entry = nodeHostEntry(node);
  if (!entry) { el.textContent = ""; return; }
  const currency = ($("#send-form")?.elements.namedItem("currency")?.value || "")
    .trim().toUpperCase();
  const map = entry.corridor_accounts || {};
  if (Object.keys(map).length && currency) {
    el.textContent = map[currency]
      ? `corridor account: ${bankLabel(entry.bank_id, node)} / ${map[currency]} · on ${entry.host}`
      : `no corridor account for ${currency} — the node will refuse this send`;
    return;
  }
  el.textContent = `corridor account: ${bankLabel(entry.bank_id, node)} / ${entry.account_id} · on ${entry.host}`;
}

// ---- the other bank: picked from getBanks ---------------------------------

// "node|OBP host" -> the banks on that OBP host, as the node relays its getBanks
// (GET /obp-bank-node/v5.1.0/hosts/HOST/banks); null when the node could not list them.
const BANKS = {};
// When each entry of BANKS was fetched, so a list is fetched again once it is a minute old.
// A hub's onward routes arrive some minutes after the nodes start, and the page must show them without a reload.
const BANKS_FETCHED_AT = {};
const BANKS_MAX_AGE_MS = 60 * 1000;

// The cache key for a node's banks on an OBP host (the selected one unless named).
const banksKey = (node, host = CURRENT_HOST) => `${node}|${host}`;

// A node's banks on the selected OBP host.
async function fetchBanks(node) {
  return fetchBanksOn(node, CURRENT_HOST);
}

// A node's banks on an OBP host. null when the node is not on that OBP host or could not list them.
async function fetchBanksOn(node, host) {
  // Only for an OBP host the node is on.
  const entry = nodeHostEntry(node, host);
  if (!entry) return null;
  const key = banksKey(node, host);
  // Ask again when an earlier try failed (null), for example because the node was down, or when the list is a minute old.
  if (!BANKS[key] || Date.now() - (BANKS_FETCHED_AT[key] || 0) > BANKS_MAX_AGE_MS) {
    const r = await getJson(nodeUrl(node, `hosts/${encodeURIComponent(entry.host)}/banks`));
    const banks = r.ok && Array.isArray(r.body?.banks) ? r.body.banks : null;
    // Keep the last good list when a later fetch fails.
    if (banks || !BANKS[key]) BANKS[key] = banks; // NOSONAR — the key always holds a "|", so it is never a built-in name
    BANKS_FETCHED_AT[key] = Date.now();
  }
  return BANKS[banksKey(node, host)];
}

// The bank attribute the setup page sets on each Open Corridor bank. getBanks
// lists every bank on the OBP host; only the ones carrying this are in the corridor.
const PARTICIPANT_ATTRIBUTE = "OPEN_CORRIDOR_PARTICIPANT";

function isParticipant(bank) {
  return (bank.attributes || []).some((attribute) =>
    attribute.name === PARTICIPANT_ATTRIBUTE && String(attribute.value).toLowerCase() === "true");
}

// The banks a node can pay: the OBP host's Open Corridor participants, except
// its own bank. null when the list could not be fetched.
async function otherBanks(node) {
  await fetchStatus(node);
  // The node's own bank on the selected OBP host.
  const ownBankId = nodeHostEntry(node)?.bank_id;
  const banks = await fetchBanks(node);
  return banks ? banks.filter((bank) => bank.bank_id !== ownBankId && isParticipant(bank)) : null;
}

// A bank's BIC: the address of its BIC bank routing. "" when it has none.
function bankBic(bank) {
  const routing = (bank.bank_routings || []).find((r) => String(r.scheme).toUpperCase() === "BIC");
  return routing?.address || "";
}

// A bank_id with its BIC, for example "rt.bank.b4 · BIC DEMBZZ22", as plain text.
// A bank_id is local to one OBP host, so the bank is looked up in the banks
// of the node the row belongs to. Just the bank_id when its BIC is not known.
function bankLabel(bankId, node) {
  if (!bankId) return "";
  const bank = (BANKS[banksKey(node)] || []).find((b) => b.bank_id === bankId);
  const bic = bank ? bankBic(bank) : "";
  return bic ? `${bankId} · BIC ${bic}` : bankId;
}

function bankOption(bank) {
  const routings = (bank.bank_routings || [])
    .map((routing) => `${routing.scheme} ${routing.address}`).join(", ");
  const name = bank.full_name && bank.full_name !== bank.bank_id ? `${bank.full_name} (${bank.bank_id})` : bank.bank_id;
  return `<option value="${esc(bank.bank_id)}">${esc(routings ? `${name} · ${routings}` : name)}</option>`;
}

// Fill a bank picker with the node's other banks. Keeps `wantedBankId` selected
// when it is in the list, else selects the first. Returns the selected bank id,
// or "" when there is nothing to pick.
async function fillBankSelect(select, node, wantedBankId) {
  if (!select || !node) return "";
  const banks = await otherBanks(node);
  if (!banks || banks.length === 0) {
    const why = banks ? "no other Open Corridor banks on this OBP host" : "the node could not list the banks";
    select.innerHTML = `<option value="">${why}</option>`;
    select.disabled = true;
    delete select.dataset.options;
    return "";
  }
  select.disabled = false;
  // Redraw only when the list changed: redrawing closes the list if it is open.
  const options = banks.map(bankOption).join("");
  if (select.dataset.options !== options) {
    select.innerHTML = options;
    select.dataset.options = options;
  }
  const note = select.parentElement?.querySelector(".fnote");
  const names = hostNames(node);
  if (note && names.length) note.textContent = `Open Corridor banks on ${names.join(", ")} (getBanks)`;
  if (banks.some((bank) => bank.bank_id === wantedBankId)) select.value = wantedBankId;
  return select.value;
}

// ---- the Send form's bank picker ------------------------------------------

// The banks a payment from the selected OBP host can go to, as the Send form's picker lists them.
// Picking one only fills in the routing fields: the picker itself is not sent.
let SEND_BANK_CHOICES = [];

// The bank routing a choice fills in: the bank's BIC when it has one, so the same routing works on
// this OBP host and through a hub; else the bank's first routing.
function preferredRouting(routings) {
  const bic = routings.find((routing) => ["BIC", "SWIFT_BIC"].includes(String(routing.scheme).toUpperCase()));
  return bic ? { scheme: "BIC", address: bic.address } : routings[0] || null;
}

// A routing as one comparable string, such as "BIC DEMCZZ22".
const routingKey = (routing) => `${routing.scheme} ${routing.address}`.trim().toUpperCase();

// The banks a node can pay from the selected OBP host. First the other Open Corridor members on this
// OBP host (direct, no hub in between). Then the banks one hop away: the banks that members' onward
// routes say they can reach on other OBP hosts. A bank reached both ways is listed once, as direct.
// null when the node could not list the banks.
async function payableBanks(node) {
  await fetchStatus(node);
  // The node's own bank on the selected OBP host. It does not pay itself, and does not pay through itself.
  const ownBankId = nodeHostEntry(node)?.bank_id;
  const banks = await fetchBanks(node);
  if (!banks) return null;
  const members = banks.filter((bank) => isParticipant(bank) && bank.bank_id !== ownBankId);
  // The routings already listed, so a bank is listed only once.
  const listed = new Set();
  const choices = [];
  for (const bank of members) {
    const routings = bank.bank_routings || [];
    routings.forEach((routing) => listed.add(routingKey(routing)));
    const routing = preferredRouting(routings) || { scheme: "OBP", address: bank.bank_id };
    const name = bank.full_name && bank.full_name !== bank.bank_id ? `${bank.full_name} (${bank.bank_id})` : bank.bank_id;
    choices.push({ kind: "direct", routing, label: `${name} · ${routing.scheme} ${routing.address}` });
  }
  for (const hub of members) {
    for (const route of hub.onward_routes || []) {
      // A route past its valid_until is no longer stated by the hub.
      if (route.valid_until && Date.parse(route.valid_until) < Date.now()) continue;
      const routings = route.bank_routings || [];
      if (routings.length === 0 || routings.some((routing) => listed.has(routingKey(routing)))) continue;
      routings.forEach((routing) => listed.add(routingKey(routing)));
      const routing = preferredRouting(routings);
      choices.push({
        kind: "hop", routing,
        label: `${route.full_name || routing.address} · ${routing.scheme} ${routing.address} · via ${hub.bank_id} to ${route.obp_host}`,
      });
    }
  }
  return choices;
}

// Fill the Send form's beneficiary from a picked bank: its routing, and the default name.
// The account stays as typed: it is the beneficiary's account at their bank, which only that bank knows.
async function applySendChoice(choice) {
  if (!choice) return;
  const send = $("#send-form").elements;
  send.namedItem("other_bank_scheme").value = choice.routing.scheme;
  send.namedItem("other_bank").value = choice.routing.address;
  send.namedItem("beneficiary_name").value = `Beneficiary at ${choice.routing.address}`;
}

// Fill the Send form's bank picker, grouped by the number of hops. The routing already in the form is
// kept when a choice matches it; otherwise the first choice is applied.
// With keepForm (the regular refresh), the picker is redrawn only when the list of banks changed,
// and the form is never changed: a routing typed by hand stays, with no choice selected.
async function fillSendBanks(keepForm = false) {
  const select = $("#send-other-bank");
  if (!select) return;
  const send = $("#send-form").elements;
  const current = routingKey({ scheme: send.namedItem("other_bank_scheme").value, address: send.namedItem("other_bank").value });
  const choices = await payableBanks($("#send-node").value);
  const labels = (list) => JSON.stringify((list || []).map((choice) => choice.label));
  if (keepForm && choices && labels(choices) === labels(SEND_BANK_CHOICES)) return;
  SEND_BANK_CHOICES = choices || [];
  if (!choices || choices.length === 0) {
    const why = choices ? "no Open Corridor banks to pay from this OBP host" : "the node could not list the banks";
    select.innerHTML = `<option value="">${why}</option>`;
    select.disabled = true;
    return;
  }
  select.disabled = false;
  const group = (kind, title) => {
    const options = choices.map((choice, index) => [choice, index]).filter(([choice]) => choice.kind === kind)
      .map(([choice, index]) => `<option value="${index}">${esc(choice.label)}</option>`).join("");
    return options ? `<optgroup label="${title}">${options}</optgroup>` : "";
  };
  select.innerHTML = group("direct", "Direct: on this OBP host") + group("hop", "One hop: through a hub");
  const matching = choices.findIndex((choice) => routingKey(choice.routing) === current);
  if (matching >= 0) {
    select.value = String(matching);
  } else if (keepForm) {
    select.value = "";
  } else {
    select.value = "0";
    await applySendChoice(choices[0]);
  }
}

async function fillSettleBanks() {
  const select = $("#settle-other-bank");
  if (!select) return;
  // The node picked in section 0 triggers the settlement.
  await fillBankSelect(select, $("#send-node").value, select.value);
}

// ---- step 2: promises (outbox tables) ------------------------------------

let TRS = {}; // node name -> array of transaction request status rows

async function fetchTrs() {
  TRS = {};
  for (const n of visibleNodes()) {
    const r = await getBankJson(nodeBankUrl(n.name, "transaction-requests"));
    TRS[n.name] = r.ok && Array.isArray(r.body) ? r.body : [];
  }
}

// What a row is waiting for, or why it stopped: the node's last error while it
// retries, the reason for EXCEPTION, else what the next step is.
const TR_NEXT = {
  INITIATED: "submitting to OBP-API",
  SUBMITTED: "writing the promise on-chain",
  PROMISE_WRITTEN: "reporting the promise to OBP-API",
  REPORTED: "awaiting settlement",
};

function trDetails(tr) {
  if (tr.status === "EXCEPTION") return tr.exception_reason || "";
  if (tr.last_error) {
    const tries = tr.attempt_count === 1 ? "1 attempt" : `${tr.attempt_count} attempts`;
    return `retrying (${tries}): ${tr.last_error}`;
  }
  if (tr.status === "REPORTED" && tr.settlement_id) return "settled";
  return TR_NEXT[tr.status] || "";
}

function renderTrTables() {
  const el = $("#tr-tables");
  if (!el) return;
  const html = visibleNodes().map((n) => {
    const rows = TRS[n.name] || [];
    if (rows.length === 0) {
      return `<h3>${nodeTitle(n.name)}</h3><p class="empty">no outbound transaction requests</p>`;
    }
    const shown = rows.slice(0, rowLimit(el));
    const body = shown.map((tr) => `
      <tr>
        <td>${copyButton("row")}</td>
        <td class="id-full">${esc(tr.transaction_request_id)}</td>
        <td>${chip(tr.status)}</td>
        <td class="num">${esc(tr.value ? `${tr.value.amount} ${tr.value.currency}` : "")}</td>
        <td>${esc(bankLabel(tr.other_bank_id, n.name))}</td>
        <td>${tr.promise_id ? txLink(tr.promise_id) : ""}</td>
        <td class="id-full">${esc(tr.settlement_id || "")}</td>
        <td>${esc(tr.settled_at ? tr.settled_at.slice(0, 19) : "")}</td>
        <td class="details">${esc(trDetails(tr))}</td>
      </tr>`).join("");
    return `<h3>${nodeTitle(n.name)} ${copyButton("table")}</h3>
      <table>
        <thead><tr><th></th><th>transaction request id</th><th>status</th><th>value</th><th>to bank</th>
          <th>promise tx</th><th>settlement</th><th>settled at</th><th>details</th></tr></thead>
        <tbody>${body}</tbody>
      </table>
      ${moreLink(rows.length, shown.length, "/promises", "promises")}`;
  }).join("");
  el.innerHTML = html;
}

// ---- copy buttons ----------------------------------------------------------

// The page refreshes every few seconds, which makes selecting text with the mouse hard.
// A copy button copies a table row, or a whole table under its heading, as tab-separated text.
function copyButton(what) {
  const title = what === "table" ? "Copy this table" : "Copy this row";
  return `<button type="button" class="copy" data-copy="${what}" title="${title}" aria-label="${title}">⧉</button>`;
}

// A table row's cells as tab-separated text, leaving out the copy button's own cell.
function rowText(row) {
  return [...row.cells]
    .filter((cell) => !cell.querySelector(".copy"))
    .map((cell) => cell.textContent.replace(/\s+/g, " ").trim())
    .join("\t");
}

// The text a copy button copies: its row, or the table after its heading (heading and header row first).
function copyText(button) {
  if (button.dataset.copy === "text") return button.dataset.text || "";
  if (button.dataset.copy === "row") return rowText(button.closest("tr"));
  const heading = button.closest("h3");
  let table = heading?.nextElementSibling;
  while (table && table.tagName !== "TABLE") table = table.nextElementSibling;
  if (!table) return "";
  // The header row's first cell is the empty one above the row buttons.
  const header = [...table.rows[0].cells].slice(1).map((cell) => cell.textContent.trim()).join("\t");
  const rows = [...table.tBodies[0].rows].map(rowText);
  return [heading.textContent.replace("⧉", "").trim(), header, ...rows].join("\n");
}

async function copyFrom(button) {
  const text = copyText(button);
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // Without the clipboard API (a page served over plain http from another machine), copy through a hidden text area.
    const area = document.createElement("textarea");
    area.value = text;
    document.body.append(area);
    area.select();
    document.execCommand("copy");
    area.remove();
  }
  button.textContent = "✓";
  setTimeout(() => { button.textContent = "⧉"; }, 1200);
}

// A button that copies a piece of text, such as an introduction's details or salt.
function copyTextButton(text, title) {
  return `<button type="button" class="copy" data-copy="text" data-text="${esc(text)}" title="${esc(title)}" aria-label="${esc(title)}">⧉</button>`;
}

// ---- introductions ---------------------------------------------------------

// What the introductions tables were last drawn from, so a refresh only redraws when something changed.
let INTRO_SIGNATURE = "";

// A node's wallet, from its /status.
function nodeWallet(name) {
  return NODE_STATUS[name]?.wallet || "";
}

// This UI's node whose wallet this is, if any.
function nodeByWallet(wallet) {
  return wallet ? NODES.find((n) => nodeWallet(n.name) === wallet) : undefined;
}

// The From and To pickers, kept to the nodes on the selected OBP host.
function fillIntroduceForm() {
  const from = $("#introduce-node");
  if (!from) return;
  const pickedFrom = from.value;
  from.innerHTML = visibleNodes().map((n) => `<option value="${esc(n.name)}">${esc(nodeName(n.name))} · ${esc(nodeHostEntry(n.name)?.bank_id || "")}</option>`).join("");
  if (visibleNodes().some((n) => n.name === pickedFrom)) from.value = pickedFrom;
  const to = $("#introduce-pick");
  const pickedTo = to.value;
  const others = visibleNodes().filter((n) => n.name !== from.value && nodeWallet(n.name));
  to.innerHTML = `<option value="">— another bank —</option>` + others.map((n) => `<option value="${esc(n.name)}">${esc(nodeName(n.name))} · ${esc(nodeHostEntry(n.name)?.bank_id || "")}</option>`).join("");
  if (others.some((n) => n.name === pickedTo)) to.value = pickedTo;
}

// Picking one of this UI's banks fills in its bank id and wallet.
function onIntroducePick() {
  const name = $("#introduce-pick").value;
  if (!name) return;
  const form = $("#introduce-form");
  form.elements.namedItem("to_bank_id").value = nodeHostEntry(name)?.bank_id || "";
  form.elements.namedItem("to_wallet").value = nodeWallet(name);
}

// An introduction's details and salt, to give to the other bank.
function introductionSecrets(sent) {
  return `<table>
    <tbody>
      <tr><th>details</th><td class="id-full">${esc(sent.preimage || "")}</td><td>${copyTextButton(sent.preimage || "", "Copy the details")}</td></tr>
      <tr><th>salt</th><td class="id-full">${esc(sent.salt || "")}</td><td>${copyTextButton(sent.salt || "", "Copy the salt")}</td></tr>
    </tbody>
  </table>`;
}

async function onIntroduce(e) {
  e.preventDefault();
  const form = e.target;
  const node = form.elements.namedItem("node").value;
  const out = $("#introduce-result");
  const url = nodeBankUrl(node, "introductions");
  if (!url) return;
  const r = await postJson(url, {
    to_bank_id: form.elements.namedItem("to_bank_id").value.trim(),
    to_wallet: form.elements.namedItem("to_wallet").value.trim(),
  });
  out.innerHTML = r.ok
    ? `<div class="result result-ok">Introduction written: ${txLink(r.body.tx_id)}, paid to ${esc(short(r.body.to_wallet, 24))}.
        Give bank ${esc(r.body.to_bank_id)} these details and this salt by other means, so its operator can check the introduction before accepting it.
        ${introductionSecrets(r.body)}</div>`
    : `<pre class="result result-err">${esc(`HTTP ${r.status}\n` + JSON.stringify(r.body, null, 2))}</pre>`;
  INTRO_SIGNATURE = "";
  await renderIntroductions();
}

// The details and salt for a received introduction, when another of this UI's nodes sent it.
function knownSecrets(txId, lists) {
  for (const list of Object.values(lists)) {
    const sent = (list.sent || []).find((s) => s.tx_id === txId);
    if (sent) return sent;
  }
  return null;
}

async function onAccept(form) {
  const out = form.querySelector(".accept-result");
  const r = await postJson(nodeBankUrl(form.dataset.node, `introductions/${encodeURIComponent(form.dataset.tx)}/accept`), {
    bank_id: form.elements.namedItem("bank_id").value.trim(),
    preimage: form.elements.namedItem("preimage").value.trim() || null,
    salt: form.elements.namedItem("salt").value.trim() || null,
  });
  if (!r.ok) {
    out.innerHTML = `<pre class="result result-err">${esc(`HTTP ${r.status}\n` + JSON.stringify(r.body, null, 2))}</pre>`;
    return;
  }
  INTRO_SIGNATURE = "";
  await renderIntroductions();
}

async function renderIntroductions() {
  const el = $("#introductions-view");
  if (!el) return;
  fillIntroduceForm();
  // Leave the tables alone while someone is typing in them.
  if (el.contains(document.activeElement) && document.activeElement.matches("input, textarea")) return;
  const lists = {};
  await Promise.all(visibleNodes().map(async (n) => {
    const r = await getBankJson(nodeBankUrl(n.name, "introductions"));
    lists[n.name] = r.ok && r.body ? r.body : { sent: [], received: [], error: r.body?.message || `HTTP ${r.status}` };
  }));
  const signature = JSON.stringify(lists);
  if (signature === INTRO_SIGNATURE) return;
  INTRO_SIGNATURE = signature;
  el.innerHTML = visibleNodes().map((n) => {
    const list = lists[n.name];
    if (list.error) return `<h3>${nodeTitle(n.name)}</h3><p class="empty">introductions unavailable: ${esc(list.error)}</p>`;
    const received = list.received.map((intro) => {
      const fromNode = nodeByWallet(intro.from_wallet);
      const fromBank = fromNode ? nodeHostEntry(fromNode.name)?.bank_id || "" : "";
      const accepted = intro.accepted_as
        ? `<span class="chip chip-accepted">accepted as ${esc(intro.accepted_as)}</span>${intro.reply_tx_id ? `<div class="dim">reply ${txLink(intro.reply_tx_id)}</div>` : ""}`
        : (() => {
            const known = knownSecrets(intro.tx_id, lists);
            return `<form class="accept-form" data-node="${esc(n.name)}" data-tx="${esc(intro.tx_id)}">
              <div class="party-row">
                <label class="short">As bank <input name="bank_id" required value="${esc(known ? JSON.parse(known.preimage || "{}").from_bank_id || fromBank : fromBank)}"></label>
                <label>Details (optional) <input name="preimage" value="${esc(known?.preimage || "")}"></label>
                <label class="short">Salt (optional) <input name="salt" value="${esc(known?.salt || "")}"></label>
              </div>
              ${known ? `<p class="dim">Details and salt filled in from ${esc(nodeName(fromNode?.name || ""))}, which sent it. In real use they come from the other bank by other means.</p>` : ""}
              <button type="submit">Accept and reply</button>
              <div class="accept-result"></div>
            </form>`;
          })();
      return `<tr>
        <td>${txLink(intro.tx_id)}</td>
        <td class="id-full" title="${esc(intro.from_wallet)}">${esc(short(intro.from_wallet, 24))}${fromNode ? `<div class="dim">${esc(nodeName(fromNode.name))}'s wallet</div>` : ""}</td>
        <td class="num">${esc(intro.depth)}</td>
        <td>${accepted}</td>
      </tr>`;
    }).join("");
    const sent = list.sent.map((s) => `<tr>
        <td>${txLink(s.tx_id)}</td>
        <td>${esc(s.other_bank_id)}</td>
        <td class="id-full" title="${esc(s.other_wallet)}">${esc(short(s.other_wallet, 24))}</td>
        <td>${s.in_reply_to ? `reply to ${txLink(s.in_reply_to)}` : "first"}</td>
        <td>${esc((s.created_at || "").slice(0, 19))}</td>
        <td>${copyTextButton(s.preimage || "", "Copy the details")} ${copyTextButton(s.salt || "", "Copy the salt")}</td>
      </tr>`).join("");
    return `<h3>${nodeTitle(n.name)} <span class="dim">· wallet ${esc(short(nodeWallet(n.name), 24))}</span></h3>
      <h4>Received</h4>
      ${received ? `<table><thead><tr><th>transaction</th><th>from wallet</th><th>depth</th><th>status</th></tr></thead><tbody>${received}</tbody></table>` : `<p class="empty">no introductions received</p>`}
      <h4>Sent</h4>
      ${sent ? `<table><thead><tr><th>transaction</th><th>to bank</th><th>to wallet</th><th>kind</th><th>sent</th><th>details · salt</th></tr></thead><tbody>${sent}</tbody></table>` : `<p class="empty">no introductions sent</p>`}`;
  }).join("");
}

// ---- step 3: position (this bank's outbound exposure) --------------------

const IN_CORRIDOR = new Set(["SUBMITTED", "PROMISE_WRITTEN", "REPORTED"]);

function outboundExposure(rows) {
  // "other_bank|currency" -> { other, currency, total, count } over unsettled
  // in-corridor outbound legs. A node only knows its own outbound side; the
  // authoritative bilateral net is OBP-API's, at settle time.
  const acc = {};
  for (const tr of rows) {
    if (!IN_CORRIDOR.has(tr.status) || tr.settlement_id || !tr.value) continue;
    const amount = Number(tr.value.amount);
    if (!Number.isFinite(amount)) continue;
    const key = `${tr.other_bank_id || "?"}|${tr.value.currency}`;
    acc[key] = acc[key] || {
      other: tr.other_bank_id || "?", currency: tr.value.currency, total: 0, count: 0,
    };
    acc[key].total += amount;
    acc[key].count += 1;
  }
  return Object.values(acc);
}

function renderPosition() {
  const el = $("#position-view");
  if (!el) return;
  const html = visibleNodes().map((n) => {
    const corridors = outboundExposure(TRS[n.name] || []);
    if (corridors.length === 0) {
      return `<h3>${nodeTitle(n.name)}</h3><p class="empty">no unsettled outbound corridor legs</p>`;
    }
    const rows = corridors.map((c) => `<tr>
      <td>${esc(c.other === "?" ? "?" : bankLabel(c.other, n.name))}</td>
      <td>${esc(c.currency)}</td>
      <td class="num net">${c.total.toFixed(2)}</td>
      <td class="num">${c.count}</td>
    </tr>`).join("");
    return `<h3>${nodeTitle(n.name)}</h3>
      <table>
        <thead><tr><th>other bank</th><th>currency</th>
          <th>unsettled outbound</th><th>promises</th></tr></thead>
        <tbody>${rows}</tbody>
      </table>`;
  }).join("");
  el.innerHTML = html;
}

// ---- step 4: settlements -------------------------------------------------

// Minor units (assumed exponent 2) -> major, e.g. 175500 -> "1755.00".
function fmtMinor(minor) {
  const n = Number(minor);
  return Number.isFinite(n) ? (n / 100).toFixed(2) : String(minor ?? "");
}

// The rail reports on-chain base units; ADA has 6 decimals (lovelace).
// Settle-time rate cell: "1 ADA = 79.98 KES" plus source · quote-time.
function fmtFx(s) {
  if (!s.fx_minor_per_whole_asset) return "";
  const rate = (Number(s.fx_minor_per_whole_asset) / 100).toFixed(2);
  const when = s.fx_as_of ? s.fx_as_of.slice(11, 19) : "";
  return `<span class="num">1 ${esc(s.asset || "")} = ${esc(rate)} ${esc(s.currency)}</span>
    <div class="dim">${esc(s.fx_source || "")}${when ? ` · ${esc(when)}Z` : ""}</div>`;
}

function fmtRail(amount, asset) {
  if (!amount) return "";
  const n = Number(amount);
  if (asset === "ADA" && Number.isFinite(n)) return `${(n / 1_000_000).toFixed(6)} ADA`;
  return `${amount} ${asset || ""}`;
}

// A retryable ERROR is temporary: the attempt provably never reached the chain,
// OBP-API resends the instruction, and the node tries again (often ending
// FINAL). Only a sticky ERROR needs someone to reconcile it.
function settlementStatus(s) {
  return s.status === "ERROR" && s.retryable ? "RETRYING" : s.status;
}

function settlementError(s) {
  if (!s.error_reason) return "";
  if (s.status !== "ERROR") return s.error_reason;
  return s.retryable
    ? `temporary, OBP-API resends the instruction and this node tries again: ${s.error_reason}`
    : `needs reconciling, the payment may have reached the chain: ${s.error_reason}`;
}

// Settlements a node receives as creditor: NETTED when OBP-API's advice
// arrives (before the debtor pays), PAID once the debtor reports a tx,
// RECEIVED once the node has seen the payment reach its own address.
function incomingTable(n, rows) {
  if (rows.length === 0) return "";
  const body = rows.map((s) => `
      <tr>
        <td class="id-full">${esc(s.settlement_id)}</td>
        <td>${chip(s.status)}</td>
        <td>${esc(bankLabel(s.debtor_bank_id, n.name))}</td>
        <td class="num">${esc(s.net_amount || "")} ${esc(s.currency || "")}</td>
        <td class="num">${esc(fmtRail(s.received_amount || s.asset_amount, s.asset))}</td>
        <td>${txLink(s.tx_id)}</td>
        <td class="details">${esc(s.detail || "")}</td>
      </tr>`).join("");
  return `<h4>${nodeTitle(n.name)} — incoming (as creditor)</h4>
      <table>
        <thead><tr><th>settlement id</th><th>status</th><th>from bank</th><th>net</th>
          <th>rail amount</th><th>tx</th><th>details</th></tr></thead>
        <tbody>${body}</tbody>
      </table>`;
}

// Each node's outgoing settlements (it pays) and incoming ones (it is paid),
// fetched once per refresh for both the tables and the latest-settlement panel.
let SETTLEMENTS = {}; // node name -> { out: [...], in: [...] }

async function fetchSettlements() {
  const entries = await Promise.all(visibleNodes().map(async (n) => {
    const [r, inc] = await Promise.all([
      getBankJson(nodeBankUrl(n.name, "settlements")),
      getBankJson(nodeBankUrl(n.name, "incoming-settlements")),
    ]);
    const list = (x) => (x.ok && Array.isArray(x.body) ? x.body : []);
    return [n.name, { out: list(r), in: list(inc) }];
  }));
  SETTLEMENTS = Object.fromEntries(entries);
}

// The newest settlement across all nodes, followed end to end: the paying
// node's leg (SUBMITTED → FINAL) and the receiving node's check
// (NETTED → PAID → RECEIVED).
function renderLatestSettlement() {
  const el = $("#latest-settlement");
  if (!el) return;
  const byId = {};
  for (const [node, s] of Object.entries(SETTLEMENTS)) {
    for (const o of s.out) {
      const id = o.settlement_id || o.idempotency_key;
      byId[id] = { ...byId[id], id, out: o, payer: node, at: o.created_at };
    }
    for (const i of s.in) {
      const e = byId[i.settlement_id] || { id: i.settlement_id };
      byId[i.settlement_id] = { ...e, in: i, payee: node, at: e.at || i.received_at };
    }
  }
  const latest = Object.values(byId).sort((a, b) => (b.at || "").localeCompare(a.at || ""))[0];
  if (!latest) {
    el.innerHTML = `<p class="empty">no settlements yet</p>`;
    return;
  }
  const o = latest.out;
  const i = latest.in;
  const net = o ? `${fmtMinor(o.net_amount_minor)} ${o.currency}` : `${i.net_amount || ""} ${i.currency || ""}`;
  const rail = o ? fmtRail(o.asset_amount, o.asset) : fmtRail(i.received_amount || i.asset_amount, i.asset);
  const from = o ? nodeName(latest.payer) : (bankLabel(i.debtor_bank_id, latest.payee) || "?");
  const to = i ? nodeName(latest.payee) : "";
  const payLeg = o
    ? `${chip(settlementStatus(o))} depth ${o.depth}/${o.finality_depth} ${txLink(o.tx_id)}
       <div class="details">${esc(settlementError(o))}</div>`
    : `<span class="dim">not paid from a node in this app</span>`;
  const receiveLeg = i
    ? `${chip(i.status)} <div class="details">${esc(i.detail || "")}</div>`
    : `<span class="dim">no node in this app has received the advice yet</span>`;
  el.innerHTML = `
    <p class="latest-head"><span class="id-full">${esc(latest.id)}</span> ·
      <strong>${esc(net)}</strong>${rail ? ` · ${esc(rail)}` : ""} ·
      ${esc((latest.at || "").slice(0, 19).replace("T", " "))}Z</p>
    <table>
      <tbody>
        <tr><th>paid by ${esc(from)}</th><td>${payLeg}</td></tr>
        <tr><th>received by ${esc(to || "creditor")}</th><td>${receiveLeg}</td></tr>
      </tbody>
    </table>`;
}

async function renderSettlements() {
  const el = $("#settlement-tables");
  if (!el) return;
  const parts = visibleNodes().map((n) => {
    const data = SETTLEMENTS[n.name] || { out: [], in: [] };
    const rows = data.out;
    const incoming = incomingTable(n, data.in.slice(0, rowLimit(el)));
    if (rows.length === 0) {
      return `<h3>${nodeTitle(n.name)}</h3><p class="empty">no outgoing settlements</p>${incoming}`;
    }
    const shown = rows.slice(0, rowLimit(el));
    const body = shown.map((s) => `
      <tr>
        <td class="id-full" title="${esc(s.idempotency_key)}">${esc(s.settlement_id || s.idempotency_key)}${
          s.purpose === "PLATFORM_FEE" ? `<div class="dim">platform fee</div>` : ""}</td>
        <td>${chip(settlementStatus(s))}</td>
        <td class="num">${esc(fmtMinor(s.net_amount_minor))} ${esc(s.currency)}</td>
        <td class="num">${esc(fmtRail(s.asset_amount, s.asset))}</td>
        <td>${fmtFx(s)}</td>
        <td class="num">${s.depth}/${s.finality_depth}</td>
        <td>${txLink(s.tx_id)}</td>
        <td class="details">${esc(settlementError(s))}</td>
        <td><button class="small corridor-btn" data-node="${esc(n.name)}"
              data-key="${esc(s.settlement_id || s.idempotency_key)}"
              title="OBP-API's authoritative settlement view — covered promises from both banks; also reconciles this node's linkage">corridor view</button></td>
      </tr>`).join("");
    return `<h3>${nodeTitle(n.name)}</h3>
      <table>
        <thead><tr><th>settlement id</th><th>status</th><th>net</th><th>rail amount</th>
          <th>rate</th><th>depth</th><th>tx</th><th>error</th><th></th></tr></thead>
        <tbody>${body}</tbody>
      </table>
      ${moreLink(rows.length, shown.length, "/settlements", "settlements")}${incoming}`;
  });
  el.innerHTML = parts.join("");
}

async function showCorridor(node, key) {
  const view = $("#corridor-view");
  view.hidden = false;
  view.textContent = "loading corridor view…";
  const r = await getBankJson(nodeBankUrl(node, `settlements/${encodeURIComponent(key)}/corridor`));
  view.textContent = JSON.stringify(r.body, null, 2);
}

// ---- step 5: credit evidence ---------------------------------------------

async function renderEvidence() {
  const el = $("#evidence-tables");
  if (!el) return;
  const parts = await Promise.all(visibleNodes().map(async (n) => {
    const r = await getBankJson(nodeBankUrl(n.name, "evidence"));
    const rows = r.ok && Array.isArray(r.body) ? r.body : [];
    if (rows.length === 0) {
      return `<h3>${nodeTitle(n.name)}</h3><p class="empty">no received credits</p>`;
    }
    const shown = rows.slice(0, rowLimit(el));
    const body = shown.map((ev) => `
      <tr>
        <td class="id-full">${esc(ev.transaction_request_id)}${
          ev.return_of_transaction_request_id
            ? `<div class="dim">↩ return of ${esc(short(ev.return_of_transaction_request_id, 8))}</div>` : ""}${
          ev.returned_by_transaction_request_id
            ? `<div class="dim">↩ returned by ${esc(short(ev.returned_by_transaction_request_id, 8))}</div>` : ""}${
          ev.forwarded_as_transaction_request_id
            ? `<div class="dim" title="${esc(ev.forwarded_as_transaction_request_id)}">→ carried on as ${esc(short(ev.forwarded_as_transaction_request_id, 8))} on ${esc(ev.forwarded_on_obp_host || "")}</div>` : ""}</td>
        <td>${ev.verified
          ? `<span class="chip chip-verified">verified</span>`
          : `<span class="chip chip-error">MISMATCH</span>`}</td>
        <td class="num">${esc(ev.amount ? `${ev.amount} ${ev.currency || ""}` : "")}</td>
        <td>${esc(ev.originator_name || "")}</td>
        <td>${ev.cbs_status ? chip(ev.cbs_status) : ""} ${esc(ev.cbs_reference || "")}${
          ev.beneficiary_name || ev.beneficiary_account_routing_address
            ? `<div class="dim">→ ${esc(ev.beneficiary_name || "")}</div>
               <div class="id-full">${esc([ev.beneficiary_account_routing_scheme,
                 ev.beneficiary_account_routing_address].filter(Boolean).join(" · "))}</div>`
            : ""}</td>
        <td class="mono" title="${esc(ev.promise_commitment)}">${short(ev.promise_commitment, 16)}</td>
        <td>${esc(ev.received_at ? ev.received_at.slice(0, 19) : "")}</td>
        <td title="${esc(ev.settlement_id || "")}">${ev.settled_at
          ? `<span class="chip chip-verified">settled</span>`
          : `<span class="chip chip-initiated">unsettled</span>`}</td>
      </tr>`).join("");
    return `<h3>${nodeTitle(n.name)}</h3>
      <table>
        <thead><tr><th>transaction request id</th><th>commitment check</th><th>amount</th>
          <th>originator</th><th>CBS delivery</th><th>commitment</th><th>received</th><th>settlement</th></tr></thead>
        <tbody>${body}</tbody>
      </table>
      ${moreLink(rows.length, shown.length, "/credits", "credits")}`;
  }));
  el.innerHTML = parts.join("");
}

// ---- forms ---------------------------------------------------------------

function sendPayload(form) {
  const f = new FormData(form);
  return {
    value: { currency: f.get("currency"), amount: f.get("amount") },
    description: f.get("description"),
    to: {
      name: f.get("beneficiary_name"),
      description: `${f.get("other_account")} at ${f.get("other_bank")}`,
      other_bank_routing_scheme: f.get("other_bank_scheme"),
      other_bank_routing_address: f.get("other_bank"),
      other_account_routing_scheme: f.get("other_account_scheme"),
      other_account_routing_address: f.get("other_account"),
    },
    originator: {
      name: f.get("originator_name"),
      address: f.get("originator_address"),
      account_routing: {
        scheme: f.get("originator_account_scheme"),
        address: f.get("originator_account"),
      },
    },
    charge_policy: "SHARED",
    // Another currency for the beneficiary to receive. Left out when they receive the currency sent.
    ...(String(f.get("beneficiary_currency") || "").trim()
      ? { beneficiary_currency: String(f.get("beneficiary_currency")).trim().toUpperCase() }
      : {}),
  };
}

function showResult(el, r) {
  el.hidden = false;
  el.className = "result " + (r.ok ? "result-ok" : "result-err");
  el.textContent = `HTTP ${r.status}\n` + JSON.stringify(r.body, null, 2);
}

async function onSend(e) {
  e.preventDefault();
  const form = e.target;
  // The sending node is picked in section 0, outside the Send form.
  const node = $("#send-node").value;
  // Sent by the node's bank on the selected OBP host.
  const url = nodeBankUrl(node, "transaction-requests");
  if (!url) return showResult($("#send-result"), { ok: false, status: 0, body: { message: `${node} is not on OBP host ${CURRENT_HOST}` } });
  const r = await postJson(url, sendPayload(form));
  showResult($("#send-result"), r);
  void refresh();
}

async function onSettle(e) {
  e.preventDefault();
  const form = e.target;
  // The node picked in section 0 triggers the settlement.
  const node = $("#send-node").value;
  // Settled by the node's bank on the selected OBP host.
  const url = nodeBankUrl(node, "settlements");
  if (!url) return showResult($("#settle-result"), { ok: false, status: 0, body: { message: `${node} is not on OBP host ${CURRENT_HOST}` } });
  // A disabled picker is not checked by the browser, so say why nothing was sent.
  if (!form.elements.other_bank_id.value) {
    return showResult($("#settle-result"), { ok: false, status: 0, body: { message: "Pick the other bank first. The list is empty while the node cannot list the banks; it fills in by itself when the node answers." } });
  }
  const r = await postJson(url, {
    other_bank_id: form.elements.other_bank_id.value,
    currency: form.elements.currency.value,
  });
  showResult($("#settle-result"), r);
  void refresh();
}

// ---- field history (demo convenience) ------------------------------------

// Each text input in the Send/Settle forms gets a datalist of the last few
// values submitted from this browser (newest first) and is pre-filled with the
// newest one. Last-used wins over configured/HTML defaults; history is keyed
// by field name, so fields shared between forms (e.g. currency) share history.
const HIST_MAX = 8;

function histGet(name) {
  try {
    const v = JSON.parse(localStorage.getItem(`hist:${name}`));
    return Array.isArray(v) ? v : [];
  } catch { return []; }
}

function histAdd(name, value) {
  if (!value) return;
  const vals = [value, ...histGet(name).filter((v) => v !== value)].slice(0, HIST_MAX);
  try { localStorage.setItem(`hist:${name}`, JSON.stringify(vals)); } catch {}
}

function histInputs(form) {
  return [...form.querySelectorAll("input[name]")].filter((i) => !i.type || i.type === "text");
}

// Values a field always suggests, after its history: the bank routing schemes a payment can name.
const FIELD_SUGGESTIONS = {
  other_bank_scheme: ["OBP", "BIC"],
  other_account_scheme: ["NG.NUBAN", "IBAN", "OBP"],
};

function fillHistDatalist(name) {
  const dl = document.getElementById(`hist-${name}`);
  if (!dl) return;
  const history = histGet(name);
  const values = [...history, ...(FIELD_SUGGESTIONS[name] || []).filter((v) => !history.includes(v))];
  dl.innerHTML = values.map((v) => `<option value="${esc(v)}"></option>`).join("");
}

function initFieldHistory(form) {
  if (!form) return;
  for (const input of histInputs(form)) {
    if (!document.getElementById(`hist-${input.name}`)) {
      const dl = document.createElement("datalist");
      dl.id = `hist-${input.name}`;
      form.append(dl);
    }
    input.setAttribute("list", `hist-${input.name}`);
    input.setAttribute("autocomplete", "off"); // browser autofill fights the datalist
    const hist = histGet(input.name);
    if (hist.length) input.value = hist[0];
    fillHistDatalist(input.name);
  }
  form.addEventListener("submit", () => {
    for (const input of histInputs(form)) {
      histAdd(input.name, input.value.trim());
      fillHistDatalist(input.name);
    }
  });
  // Enter in a text field implicitly submits the form — i.e. fires a payment —
  // and with the datalists that's one keystroke away while picking a value.
  // Only the submit button submits.
  form.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && e.target.matches("input")) e.preventDefault();
  });
}

// ---- boot + polling ------------------------------------------------------

// Fill the node picker in section 0 with the selected OBP host's nodes, keeping the picked node when
// it is still there. The picked node sends payments and triggers settlements.
function fillNodeSelects() {
  const sel = $("#send-node");
  if (!sel) return;
  const picked = sel.value;
  sel.innerHTML = visibleNodes().map((n) => `<option value="${esc(n.name)}">${esc(nodeName(n.name))}</option>`).join(""); // NOSONAR — esc() escapes both values as plain text
  if (visibleNodes().some((n) => n.name === picked)) sel.value = picked;
  // With only one node to choose, there is no choice to make, so section 0 is hidden.
  const section = $("#select");
  if (section) section.hidden = visibleNodes().length <= 1;
}

// Refill everything in the forms that depends on the selected OBP host.
async function refillForms() {
  fillNodeSelects();
  await fillSendBanks();
  await fillSettleBanks();
  await renderSendNodeAccount();
}

// Apply this app's configured prefill (/api/ui-defaults) to any Send or
// Settle input whose name matches a key. Config wins over the HTML defaults.
async function applyUiDefaults() {
  const forms = [$("#send-form"), $("#settle-form")].filter(Boolean);
  if (forms.length === 0) return;
  const r = await getJson("/api/ui-defaults");
  if (!r.ok || typeof r.body !== "object" || r.body === null) return;
  for (const [name, value] of Object.entries(r.body)) {
    for (const form of forms) {
      const field = form.elements.namedItem(name);
      if (field && field.tagName === "INPUT") field.value = value;
    }
  }
}

// ---- the Network page ------------------------------------------------------

// What the Network page draws, rebuilt on each refresh.
// hosts: [{ host, obpApiUrl, banks: [{ bankId, bic, nodes: [node names on it] }] }]
// payments: [{ host, fromBankId, toBankId, count }]
let NETWORK = { hosts: [], payments: [] };

// Gather, for every OBP host any of this UI's nodes is on: its Open Corridor banks (as the first node on it that answers lists them), which of them are this UI's nodes' banks, and the payments each node's bank has sent there.
async function fetchNetwork() {
  const hosts = [];
  const payments = [];
  for (const hostName of allHosts().filter((name) => name !== UNKNOWN_HOST)) {
    // The UI's nodes on this OBP host.
    const nodesHere = NODES.filter((n) => hostNames(n.name).includes(hostName));
    // The OBP host's banks, from the first of those nodes that can list them.
    let banks = null;
    for (const n of nodesHere) {
      banks = await fetchBanksOn(n.name, hostName);
      if (banks) break;
    }
    // Every Open Corridor bank on the OBP host, with the UI's nodes that serve it.
    const bankRows = (banks || []).filter(isParticipant).map((bank) => ({
      bankId: bank.bank_id,
      bic: bankBic(bank),
      nodes: nodesHere.filter((n) => nodeHostEntry(n.name, hostName)?.bank_id === bank.bank_id).map((n) => n.name),
    }));
    // A node's own bank is drawn even when the bank list could not be fetched.
    for (const n of nodesHere) {
      const ownBankId = nodeHostEntry(n.name, hostName)?.bank_id;
      if (ownBankId && !bankRows.some((row) => row.bankId === ownBankId)) {
        bankRows.push({ bankId: ownBankId, bic: "", nodes: [n.name] });
      }
    }
    hosts.push({ host: hostName, obpApiUrl: hostUrl(hostName), banks: bankRows, listed: banks !== null });
    // The payments each node's bank sent on this OBP host, counted per receiving bank.
    for (const n of nodesHere) {
      const entry = nodeHostEntry(n.name, hostName);
      const url = nodeUrl(n.name, `hosts/${encodeURIComponent(entry.host)}/banks/${encodeURIComponent(entry.bank_id)}/transaction-requests`);
      const r = await getJson(url);
      const rows = r.ok && Array.isArray(r.body) ? r.body : [];
      const counts = {};
      for (const tr of rows) {
        if (tr.other_bank_id) counts[tr.other_bank_id] = (counts[tr.other_bank_id] || 0) + 1;
      }
      for (const [toBankId, count] of Object.entries(counts)) {
        payments.push({ host: hostName, fromBankId: entry.bank_id, toBankId, count });
      }
    }
  }
  NETWORK = { hosts, payments };
}

// A BIC that is on more than one of the drawn OBP hosts belongs to a hub.
function hubBics() {
  const seen = {};
  for (const host of NETWORK.hosts) {
    for (const bic of new Set(host.banks.map((bank) => bank.bic).filter(Boolean))) {
      seen[bic] = (seen[bic] || 0) + 1;
    }
  }
  return new Set(Object.keys(seen).filter((bic) => seen[bic] > 1));
}

// Shorten a label for the drawing.
function clip(text, max) {
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}

// Draw the OBP hosts side by side, each bank as a circle, hubs joined across OBP hosts, and payment lines between banks.
function renderNetworkView() {
  const el = $("#network-view");
  if (!el) return;
  if (NETWORK.hosts.length === 0) {
    el.innerHTML = `<p class="empty">no OBP host known yet: no node has answered /status</p>`;
    return;
  }
  const hubs = hubBics();
  // Sizes of the drawing.
  const boxWidth = 380, boxHeight = 400, gap = 140, top = 40, bankRadius = 24;
  const width = NETWORK.hosts.length * boxWidth + (NETWORK.hosts.length - 1) * gap + 20;
  const height = boxHeight + top + 20;
  // Where each bank is drawn: "host|bankId" -> {x, y}.
  const position = {};
  const boxes = NETWORK.hosts.map((host, hostIndex) => {
    const boxX = 10 + hostIndex * (boxWidth + gap);
    const centreX = boxX + boxWidth / 2, centreY = top + boxHeight / 2 + 10;
    // Hubs first, so they sit on the side facing the next OBP host (or the previous one for the last box).
    const banks = [...host.banks].sort((a, b) => (hubs.has(b.bic) ? 1 : 0) - (hubs.has(a.bic) ? 1 : 0));
    const facingAngle = hostIndex === NETWORK.hosts.length - 1 && hostIndex > 0 ? Math.PI : 0;
    const ringRadius = banks.length > 1 ? 120 : 0;
    banks.forEach((bank, bankIndex) => {
      const angle = facingAngle + (2 * Math.PI * bankIndex) / banks.length;
      position[`${host.host}|${bank.bankId}`] = {
        x: centreX + ringRadius * Math.cos(angle),
        y: centreY + ringRadius * Math.sin(angle),
      };
    });
    const note = host.listed ? "" : `<text x="${centreX}" y="${top + boxHeight - 12}" class="net-note" text-anchor="middle">could not list this OBP host's banks</text>`;
    return `<g>
      <rect x="${boxX}" y="${top}" width="${boxWidth}" height="${boxHeight}" rx="14" class="net-host"/>
      <text x="${boxX + 14}" y="${top + 24}" class="net-host-name">OBP host ${esc(host.host)}</text>
      ${note}
    </g>`;
  });
  // Payment lines inside each OBP host, labelled with the number of payments near the sending end, so lines both ways between two banks keep their labels apart.
  const paymentLines = NETWORK.payments.map((payment) => {
    const from = position[`${payment.host}|${payment.fromBankId}`];
    const to = position[`${payment.host}|${payment.toBankId}`];
    if (!from || !to) return "";
    const label = payment.count === 1 ? "1 payment" : `${payment.count} payments`;
    return `<g>
      <line x1="${from.x}" y1="${from.y}" x2="${to.x}" y2="${to.y}" class="net-payment" marker-end="url(#net-arrow)"/>
      <text x="${from.x + (to.x - from.x) / 3}" y="${from.y + (to.y - from.y) / 3 - 6}" class="net-edge-label" text-anchor="middle">${label}</text>
    </g>`;
  }).join("");
  // Dashed lines joining a hub's banks on neighbouring OBP hosts.
  const hubLines = [];
  for (let hostIndex = 0; hostIndex + 1 < NETWORK.hosts.length; hostIndex++) {
    const left = NETWORK.hosts[hostIndex], right = NETWORK.hosts[hostIndex + 1];
    for (const leftBank of left.banks.filter((bank) => hubs.has(bank.bic))) {
      const rightBank = right.banks.find((bank) => bank.bic === leftBank.bic);
      if (!rightBank) continue;
      const from = position[`${left.host}|${leftBank.bankId}`];
      const to = position[`${right.host}|${rightBank.bankId}`];
      hubLines.push(`<g>
        <line x1="${from.x}" y1="${from.y}" x2="${to.x}" y2="${to.y}" class="net-hub-link"/>
        <text x="${(from.x + to.x) / 2}" y="${(from.y + to.y) / 2 - 8}" class="net-edge-label" text-anchor="middle">hub · BIC ${esc(leftBank.bic)}</text>
      </g>`);
    }
  }
  // The banks, drawn last so they sit on top of the lines.
  const bankMarks = NETWORK.hosts.flatMap((host) => host.banks.map((bank) => {
    const point = position[`${host.host}|${bank.bankId}`];
    // A bank can be both: a hub node's bank is served by this UI and is a hub.
    const kind = ["net-bank", bank.nodes.length ? "own" : "", hubs.has(bank.bic) ? "hub" : ""].join(" ").trim();
    const nodeLine = bank.nodes.length ? `<text x="${point.x}" y="${point.y + 4}" class="net-node-name" text-anchor="middle">${esc(clip(bank.nodes.map(nodeName).join(", "), 10))}</text>` : "";
    const title = `${bank.bankId}${bank.bic ? ` · BIC ${bank.bic}` : ""} on ${host.host}${bank.nodes.length ? ` · node ${bank.nodes.map(nodeName).join(", ")}` : ""}${hubs.has(bank.bic) ? " · hub" : ""}`;
    return `<g>
      <title>${esc(title)}</title>
      <circle cx="${point.x}" cy="${point.y}" r="${bankRadius}" class="${kind}"/>
      ${nodeLine}
      <text x="${point.x}" y="${point.y + bankRadius + 14}" class="net-bank-id" text-anchor="middle">${esc(clip(bank.bankId, 22))}</text>
      <text x="${point.x}" y="${point.y + bankRadius + 28}" class="net-bic" text-anchor="middle">${esc(bank.bic ? `BIC ${bank.bic}` : "no BIC")}</text>
    </g>`;
  })).join("");
  el.innerHTML = `<svg class="net-svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}" role="img" aria-label="Open Corridor banks per OBP host">
    <defs><marker id="net-arrow" viewBox="0 0 10 10" refX="27" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" class="net-arrow"/></marker></defs>
    ${boxes.join("")}${hubLines.join("")}${paymentLines}${bankMarks}
  </svg>
  <p class="hint net-legend"><span class="net-key own"></span> a bank served by one of this UI's nodes · <span class="net-key hub"></span> a hub (the same BIC on two OBP hosts) · <span class="net-key"></span> another Open Corridor bank</p>`;
}

// Under the drawing: per OBP host, the banks as text, for reading and copying.
function renderNetworkHosts() {
  const el = $("#network-hosts");
  if (!el) return;
  const hubs = hubBics();
  el.innerHTML = NETWORK.hosts.map((host) => {
    const rows = host.banks.map((bank) => {
      const sent = NETWORK.payments.filter((p) => p.host === host.host && p.fromBankId === bank.bankId)
        .map((p) => `${p.count} to ${p.toBankId}`).join(", ");
      return `<tr>
        <td>${esc(bank.bankId)}</td>
        <td>${esc(bank.bic)}</td>
        <td>${esc(bank.nodes.map(nodeName).join(", "))}</td>
        <td>${hubs.has(bank.bic) ? "hub" : ""}</td>
        <td>${esc(sent)}</td>
      </tr>`;
    }).join("");
    return `<h3>OBP host ${esc(host.host)} <span class="dim">· OBP-API ${esc(host.obpApiUrl)}</span></h3>
      <table>
        <thead><tr><th>bank id</th><th>BIC</th><th>this UI's node</th><th>role</th><th>payments sent</th></tr></thead>
        <tbody>${rows || `<tr><td colspan="5" class="empty">no Open Corridor banks listed</td></tr>`}</tbody>
      </table>`;
  }).join("");
}

// One app.js serves every page: each renderer no-ops when its container is
// absent, so refresh() only fetches what the current page shows.
// ---- can we settle? ------------------------------------------------------

// node -> its settlement capacity report, or null when the node did not answer.
let CAPACITY = {};

// Each visible node's settlement capacity report. The node answers from cached readings, so this is cheap to poll.
async function fetchCapacity() {
  const next = {};
  for (const n of visibleNodes()) {
    const r = await getJson(nodeUrl(n.name, "settlement-capacity"));
    next[n.name] = r.ok ? r.body : null;
  }
  CAPACITY = next;
}

// A decimal amount for reading: thousands separators, at most two decimal places.
function capAmount(value) {
  const n = Number(value);
  return Number.isFinite(n) ? n.toLocaleString("en-GB", { maximumFractionDigits: 2 }) : String(value);
}

// A time as hours and minutes, local.
function capTime(iso) {
  const d = iso ? new Date(iso) : null;
  return d && !isNaN(d) ? d.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" }) : "";
}

// One node's verdict as a class and a sentence.
function capacityVerdict(report) {
  const rail = report?.rails?.[0];
  if (!report) return { cls: "capacity-unknown", text: "the node did not answer" };
  if (!rail) return { cls: "capacity-unknown", text: "no settlement rail on this node" };
  const asset = rail.asset || "";
  const held = rail.available != null
    ? `account ${capAmount(rail.available)} ${asset} (read ${capTime(rail.available_as_of)})`
    : "balance not read yet (it takes a minute or more)";
  const needs = rail.needed != null ? `owes about ${capAmount(rail.needed)} ${asset}` : "what it owes could not be priced";
  const failed = rail.balance_error ? ` · last reading failed: ${rail.balance_error}` : "";
  if (report.owed.length === 0) return { cls: "capacity-ok", text: `✅ Nothing to settle · ${held}${failed}` };
  if (rail.can_settle === true) return { cls: "capacity-ok", text: `✅ Can settle · ${held} · ${needs}${failed}` };
  if (rail.can_settle === false) return { cls: "capacity-short", text: `❌ Short by about ${capAmount(rail.shortfall)} ${asset} · ${held} · ${needs}${failed}` };
  return { cls: "capacity-unknown", text: `⏳ Not known yet · ${held} · ${needs}${failed}` };
}

// The "Can we settle?" panel, and the warning next to Trigger settlement.
function renderCapacity() {
  const el = $("#capacity-view");
  if (el) {
    el.innerHTML = visibleNodes().map((n) => {
      const report = CAPACITY[n.name];
      const verdict = capacityVerdict(report);
      const rail = report?.rails?.[0];
      const asset = rail?.asset || "";
      const rows = (report?.owed || []).map((line) => {
        const what = line.kind === "instructed"
          ? `settlement ${esc(short(line.settlement_id || ""))} (${esc(line.status || "")})`
          : `${line.payments} payment${line.payments === 1 ? "" : "s"} not yet settled`;
        const covered = line.covered === true ? "✅" : line.covered === false ? "❌" : "–";
        return `<tr><td>${what}</td><td>to ${esc(line.counterparty)}</td>` +
          `<td>${esc(line.currency)} ${capAmount(line.amount)}</td>` +
          `<td>${line.asset_needed != null ? `${capAmount(line.asset_needed)} ${esc(asset)}` : "–"}</td><td>${covered}</td></tr>`;
      }).join("");
      const table = rows
        ? `<details><summary>what it owes (${report.owed.length}), with a ${report.buffer_percent}% buffer</summary>` +
          `<table class="capacity-owed"><tr><th>what</th><th>to</th><th>amount</th><th>needs</th><th>covered</th></tr>${rows}</table></details>`
        : "";
      return `<p class="capacity-line"><strong>${nodeTitle(n.name)}</strong>: <span class="verdict ${verdict.cls}">${esc(verdict.text)}</span></p>${table}`;
    }).join("");
  }
  const note = $("#settle-capacity-note");
  if (note) {
    const report = CAPACITY[$("#send-node")?.value];
    const rail = report?.rails?.[0];
    note.hidden = !(rail && rail.can_settle === false);
    if (!note.hidden) note.textContent = `⚠️ This node's settlement account may not hold enough: short by about ${capAmount(rail.shortfall)} ${rail.asset || ""} for everything it owes. A settlement it cannot pay ends in ERROR.`;
  }
}

async function refresh() {
  // Node identity and OBP hosts, used by the headings below (cached per node).
  await Promise.all(NODES.map((n) => fetchStatus(n.name)));
  // A node that has just answered can bring a new OBP host: redraw the tabs, and the forms if the selection moved.
  if (renderHostTabs()) await refillForms();
  // Each node's banks, so the tables can show a BIC next to each bank_id (cached per node).
  await Promise.all(NODES.map((n) => fetchBanks(n.name)));
  // New banks or onward routes appear in the pickers without a reload, for example once a node that was down answers.
  await fillSendBanks(true);
  await fillSettleBanks();
  if ($("#tr-tables") || $("#position-view")) {
    await fetchTrs();
    renderTrTables();
    renderPosition();
  }
  if ($("#settlement-tables") || $("#latest-settlement")) {
    await fetchSettlements();
    renderLatestSettlement();
  }
  if ($("#capacity-view") || $("#settle-capacity-note") || $("#wallets-view") || $("#wallet-page")) {
    await fetchCapacity();
    renderCapacity();
    renderWallets();
  }
  if ($("#wallet-page")) {
    await fetchWalletHistory(NODES.map((n) => n.name));
    renderWalletPage();
  }
  if ($("#network-view")) {
    await fetchNetwork();
    renderNetworkView();
    renderNetworkHosts();
  }
  await Promise.all([renderHealth(), renderSettlements(), renderEvidence(), renderIntroductions()]);
}

// Restore each section's collapsed/open state from localStorage and persist toggles.
function initSectionFolds() {
  for (const d of document.querySelectorAll("main section > details")) {
    const key = `fold:${d.id}`;
    const saved = localStorage.getItem(key);
    if (saved !== null) d.open = saved === "open";
    d.addEventListener("toggle", () => localStorage.setItem(key, d.open ? "open" : "closed"));
  }
}

// ---- settlement wallets: each node's wallet, and where its ADA went ----------

// A wallet address as a Cardanoscan link, shortened unless `full`.
function walletLink(address, full = false) {
  if (!address) return "";
  const text = full ? address : `${address.slice(0, 16)}…${address.slice(-6)}`;
  return `<a class="wallet-address" href="${CARDANOSCAN_ADDRESS}${esc(address)}" target="_blank" rel="noopener" title="${esc(address)}: open on Cardanoscan">${esc(text)}</a>`;
}

// A node's bank name, from the node's own bank list on its first OBP host, or the node's name when that is not known yet.
function nodeBankName(name) {
  const entry = nodeHosts(name)[0];
  const bank = entry ? (BANKS[banksKey(name, entry.host)] || []).find((b) => b.bank_id === entry.bank_id) : null;
  return bank?.full_name || nodeName(name);
}

// Who a wallet belongs to, as far as this app knows: one of its nodes' banks, or the wallet itself.
function walletOwner(address) {
  const node = nodeByWallet(address);
  return node ? `${nodeBankName(node.name)} (${nodeName(node.name)})` : "";
}

// A node's settlement balance as text, from its capacity report.
function walletBalance(name) {
  const rail = CAPACITY[name]?.rails?.[0];
  if (!rail) return "";
  return rail.available != null
    ? `${capAmount(rail.available)} ${rail.asset || ""} at ${capTime(rail.available_as_of)}`
    : "balance not read yet";
}

// The wallet line at the top of the overview: one per node on the selected OBP host.
function renderWallets() {
  const el = $("#wallets-view");
  if (!el) return;
  el.innerHTML = visibleNodes().map((n) => {
    const address = nodeWallet(n.name);
    if (!address) return `<p class="wallet-line"><strong>${nodeTitle(n.name)}</strong>: <span class="dim">no wallet reported</span></p>`;
    const balance = walletBalance(n.name);
    return `<p class="wallet-line"><strong>${esc(nodeBankName(n.name))}</strong> <span class="dim">(${esc(nodeName(n.name))})</span>: ` +
      `${walletLink(address, true)} ${copyTextButton(address, "Copy the wallet address")}` +
      `${balance ? ` · ${esc(balance)}` : ""} · <a href="/wallet?node=${encodeURIComponent(n.name)}">where its ADA went →</a></p>`;
  }).join("");
}

// Each node's settlements on every OBP host it is on, not only the selected one: name -> { out, in }.
let WALLET_HISTORY = {};

async function fetchWalletHistory(names) {
  const list = (x) => (x.ok && Array.isArray(x.body) ? x.body : []);
  const entries = await Promise.all(names.map(async (name) => {
    const perHost = await Promise.all(nodeHosts(name).map(async (entry) => {
      const base = `hosts/${encodeURIComponent(entry.host)}/banks/${encodeURIComponent(entry.bank_id)}/`;
      // The node's banks there too, so recipients and payers can be named.
      await fetchBanksOn(name, entry.host);
      const [out, inc] = await Promise.all([getJson(nodeUrl(name, base + "settlements")), getJson(nodeUrl(name, base + "incoming-settlements"))]);
      return { out: list(out), in: list(inc) };
    }));
    return [name, { out: perHost.flatMap((h) => h.out), in: perHost.flatMap((h) => h.in) }];
  }));
  WALLET_HISTORY = Object.fromEntries(entries);
}

// Lovelace (as a string or number) to ADA, as a number.
const toAda = (lovelace) => Number(lovelace || 0) / 1_000_000;

// ADA for reading: thousands separators and up to six decimal places.
const fmtAda = (ada) => `${ada.toLocaleString("en-GB", { maximumFractionDigits: 6 })} ADA`;

// A time for a table: date, hours and minutes, local.
function walletTime(iso) {
  const d = iso ? new Date(iso) : null;
  return d && !isNaN(d) ? d.toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" }) : "";
}

// What the wallet page was last drawn from, so a refresh only redraws when something changed.
let WALLET_SIGNATURE = "";

// The wallet page: for each node (or the one named by ?node=), its wallet, its balance, and every settlement it paid or received, grouped by who received the ADA.
function renderWalletPage() {
  const el = $("#wallet-page");
  if (!el) return;
  const only = new URLSearchParams(location.search).get("node");
  const names = NODES.map((n) => n.name).filter((name) => !only || name === only);
  const signature = JSON.stringify([names.map(nodeWallet), WALLET_HISTORY, names.map((name) => CAPACITY[name]?.rails?.[0]?.available)]);
  if (signature === WALLET_SIGNATURE) return;
  WALLET_SIGNATURE = signature;
  el.innerHTML = names.map((name) => {
    const address = nodeWallet(name);
    const history = WALLET_HISTORY[name] || { out: [], in: [] };
    // Settlements that reached the chain: they have a transaction.
    const paid = history.out.filter((s) => s.tx_id && s.asset === "ADA").sort((a, b) => (b.created_at || "").localeCompare(a.created_at || ""));
    const received = history.in.filter((s) => s.tx_id).sort((a, b) => (b.received_at || "").localeCompare(a.received_at || ""));
    const paidAda = paid.reduce((sum, s) => sum + toAda(s.asset_amount), 0);
    const receivedAda = received.reduce((sum, s) => sum + toAda(s.received_amount || s.asset_amount), 0);
    const notFinal = paid.filter((s) => s.status !== "FINAL").length;
    // Paid ADA grouped by the wallet that received it.
    const byRecipient = {};
    for (const s of paid) {
      const group = byRecipient[s.creditor_address] || (byRecipient[s.creditor_address] = { count: 0, ada: 0 });
      group.count += 1;
      group.ada += toAda(s.asset_amount);
    }
    const recipientRows = Object.entries(byRecipient).sort((a, b) => b[1].ada - a[1].ada).map(([to, g]) =>
      `<tr><td>${esc(walletOwner(to) || "a wallet outside this app")}</td><td>${walletLink(to)}</td>` +
      `<td class="num">${g.count}</td><td class="num">${esc(fmtAda(g.ada))}</td></tr>`).join("");
    const paidRows = paid.map((s) =>
      `<tr><td>${esc(walletTime(s.created_at))}</td><td class="id-full">${esc(short(s.settlement_id || s.idempotency_key, 13))}</td>` +
      `<td>${esc(walletOwner(s.creditor_address) || "")} ${walletLink(s.creditor_address)}</td>` +
      `<td class="num">${esc(fmtMinor(s.net_amount_minor))} ${esc(s.currency)}</td><td class="num">${esc(fmtAda(toAda(s.asset_amount)))}</td>` +
      `<td>${chip(settlementStatus(s))}</td><td>${txLink(s.tx_id)}</td></tr>`).join("");
    const receivedRows = received.map((s) =>
      `<tr><td>${esc(walletTime(s.received_at))}</td><td class="id-full">${esc(short(s.settlement_id, 13))}</td>` +
      `<td>${esc(bankLabel(s.debtor_bank_id, name))}</td>` +
      `<td class="num">${esc(s.net_amount || "")} ${esc(s.currency || "")}</td><td class="num">${esc(fmtAda(toAda(s.received_amount || s.asset_amount)))}</td>` +
      `<td>${chip(s.status)}</td><td>${txLink(s.tx_id)}</td></tr>`).join("");
    const balance = walletBalance(name);
    return `<section class="wallet-node">
      <h2>${esc(nodeBankName(name))} <span class="dim">(${esc(nodeName(name))})</span></h2>
      ${address
        ? `<p class="wallet-line">Wallet: ${walletLink(address, true)} ${copyTextButton(address, "Copy the wallet address")}${balance ? ` · holds ${esc(balance)}` : ""}</p>`
        : `<p class="empty">This node reports no wallet.</p>`}
      <p class="wallet-summary">Paid out in settlements: <strong>${esc(fmtAda(paidAda))}</strong> in ${paid.length} payment${paid.length === 1 ? "" : "s"}${notFinal ? ` (${notFinal} not final yet)` : ""} ·
        received in settlements: <strong>${esc(fmtAda(receivedAda))}</strong> in ${received.length}.</p>
      ${recipientRows
        ? `<h3>Where it went</h3><table><thead><tr><th>to</th><th>wallet</th><th>payments</th><th>ADA</th></tr></thead><tbody>${recipientRows}</tbody></table>`
        : ""}
      ${paidRows
        ? `<details><summary>each settlement it paid (${paid.length})</summary><table><thead><tr><th>when</th><th>settlement</th><th>to</th><th>net</th><th>ADA</th><th>status</th><th>tx</th></tr></thead><tbody>${paidRows}</tbody></table></details>`
        : `<p class="empty">No settlements paid from this wallet.</p>`}
      ${receivedRows
        ? `<details><summary>each settlement it received (${received.length})</summary><table><thead><tr><th>when</th><th>settlement</th><th>from bank</th><th>net</th><th>ADA</th><th>status</th><th>tx</th></tr></thead><tbody>${receivedRows}</tbody></table></details>`
        : ""}
    </section>`;
  }).join("") || `<p class="empty">No node called ${esc(only || "")} in this app.</p>`;
}

// ---- demo examples: realistic made-up payments for the Send form -------------

// Made-up people, places and accounts by country, for demos. Each scheme must be an active routing scheme on the OBP host (GET /obp/v7.0.0/routing-schemes), or the node refuses the payment. Rates are rough mid-market units per US dollar (December 2026).
const DEMO_COUNTRIES = {
  Nigeria: {
    currency: "NGN", perUsd: 1386.72, bankHints: ["globus", "nigeria"],
    scheme: "NG.NUBAN", digits: 10,
    people: ["Adaeze Okafor", "Chinedu Eze", "Funmilayo Adeyemi", "Ibrahim Musa", "Ngozi Nwosu", "Tunde Bakare", "Amina Bello", "Emeka Obi"],
    places: ["12 Awolowo Road, Ikoyi, Lagos", "7 Aminu Kano Crescent, Wuse 2, Abuja", "24 Aba Road, Port Harcourt", "3 Ring Road, Ibadan", "9 Bompai Road, Nassarawa, Kano"],
  },
  Kenya: {
    currency: "KES", perUsd: 130.313, bankHints: ["kenya", "savanna"],
    scheme: "KE.BANK_ACCOUNT", digits: 10,
    people: ["Wanjiru Kamau", "Daniel Otieno", "Achieng Odhiambo", "Kipchoge Ruto", "Njeri Mwangi", "Hassan Abdalla", "Mercy Wambui", "Brian Kiprotich"],
    places: ["Ngong Road, Kilimani, Nairobi", "Moi Avenue, Mombasa", "Oginga Odinga Street, Kisumu", "Kenyatta Avenue, Nakuru", "Uganda Road, Eldoret"],
  },
  Ghana: {
    currency: "GHS", perUsd: 11.9678, bankHints: ["ghana"],
    scheme: "GH.BANK_ACCOUNT", digits: 13,
    people: ["Kwame Mensah", "Akosua Boateng", "Kofi Asante", "Abena Owusu", "Yaw Darko"],
    places: ["Oxford Street, Osu, Accra", "Prempeh II Street, Kumasi", "Liberation Road, Takoradi"],
  },
  Uganda: {
    currency: "UGX", perUsd: 4143.59, bankHints: ["uganda"],
    scheme: "UG.BANK_ACCOUNT", digits: 12,
    people: ["Grace Namukasa", "Joseph Ssempala", "Sarah Nakato", "Moses Okello", "Ruth Atim"],
    places: ["Kampala Road, Kampala", "Main Street, Jinja", "Gulu Avenue, Gulu"],
  },
  Jamaica: {
    currency: "JMD", perUsd: 158.985, bankHints: ["jamaica"],
    scheme: "JM.BANK_ACCOUNT", digits: 9,
    people: ["Marcia Campbell", "Andre Williams", "Shanice Brown", "Devon Thompson", "Tamika Reid"],
    places: ["Hope Road, Kingston", "Gloucester Avenue, Montego Bay", "Main Street, Ocho Rios"],
  },
};

// Why people pay, with a believable range in US dollars.
const DEMO_PURPOSES = [
  ["School fees, Term 1", 250, 600], ["School fees, Term 2", 250, 600], ["University tuition, first semester", 800, 2500],
  ["Rent, December", 150, 700], ["Family support", 50, 300], ["Hospital bill", 100, 900],
  ["Invoice 0142, album mixing", 400, 1200], ["Supplier invoice 2231, textiles", 1500, 6000], ["Wedding contribution", 100, 400],
  ["Car spare parts, order 88", 300, 1500], ["Freight charges, container MSKU 4471", 900, 3000], ["Consulting fee, November", 600, 2000],
];

// OBP-API refuses a single payment above its transactionRequests_payment_limit prop (default 100000), counted in the
// payment's own currency. The examples stay below the default so they go through; a payment typed by hand is not limited here.
const DEMO_LARGEST_AMOUNT = 95000;

// The example shown in the panel, or null before the first one is made.
let DEMO_EXAMPLE = null;

// A random item of a list.
const demoPick = (list) => list[Math.floor(Math.random() * list.length)];

// A random account number with the given number of digits, never starting with 0 so it looks real.
const demoDigits = (n) => String(1 + Math.floor(Math.random() * 9)) + Array.from({ length: n - 1 }, () => Math.floor(Math.random() * 10)).join("");

// An amount rounded the way people round: to 1,000 for large sums, to 100 or 10 for smaller ones.
function demoRound(value) {
  const step = value >= 100000 ? 1000 : value >= 10000 ? 100 : 10;
  return Math.max(step, Math.round(value / step) * step);
}

// A number with thousands separators.
const demoMoney = (value) => Number(value).toLocaleString("en-GB");

// The currency to send in: the beneficiary's currency if the node has a corridor account for it, else USD, else the node's first.
async function demoSendCurrency(wanted) {
  const node = $("#send-node")?.value;
  if (node) await fetchStatus(node);
  const accounts = Object.keys((node && nodeHostEntry(node)?.corridor_accounts) || {});
  if (accounts.length === 0 || accounts.includes(wanted)) return wanted;
  return accounts.includes("USD") ? "USD" : accounts[0];
}

// The Choose Bank entry that best fits the beneficiary's country, or the one already picked.
function demoBankChoice(country) {
  const hints = DEMO_COUNTRIES[country].bankHints;
  const index = SEND_BANK_CHOICES.findIndex((choice) => hints.some((hint) => choice.label.toLowerCase().includes(hint)));
  if (index >= 0) return index;
  const picked = Number($("#send-other-bank")?.value);
  return Number.isInteger(picked) && SEND_BANK_CHOICES[picked] ? picked : (SEND_BANK_CHOICES.length ? 0 : -1);
}

// Make a new example from the From and To countries, and show it.
async function demoNew() {
  const from = DEMO_COUNTRIES[$("#demo-from").value];
  const to = DEMO_COUNTRIES[$("#demo-to").value];
  const [purpose, lowUsd, highUsd] = demoPick(DEMO_PURPOSES);
  const usd = lowUsd + Math.random() * (highUsd - lowUsd);
  const currency = await demoSendCurrency(to.currency);
  const sendRate = currency === "USD" ? 1 : (Object.values(DEMO_COUNTRIES).find((c) => c.currency === currency)?.perUsd || 1);
  const amount = Math.min(demoRound(usd * sendRate), demoRound(DEMO_LARGEST_AMOUNT * (0.6 + Math.random() * 0.4)));
  const originator = demoPick(from.people);
  const beneficiary = demoPick(to.people.filter((name) => name !== originator));
  const bankIndex = demoBankChoice($("#demo-to").value);
  DEMO_EXAMPLE = {
    story: `${originator} (${$("#demo-from").value}) pays ${beneficiary} (${$("#demo-to").value}): ${purpose}. ` +
      (from.currency === currency ? "" : `${originator}'s bank converts about ${from.currency} ${demoMoney(demoRound(amount / sendRate * from.perUsd))} at its own rate and sends ${currency} ${demoMoney(amount)}.`),
    fields: [
      { label: "Originator name", name: "originator_name", value: originator },
      { label: "Originator address", name: "originator_address", value: `${demoPick(from.places)}, ${$("#demo-from").value}` },
      { label: "Originator account", name: ["originator_account_scheme", "originator_account"], value: [from.scheme, demoDigits(from.digits)] },
      { label: "Choose Bank", bank: bankIndex, value: bankIndex >= 0 ? SEND_BANK_CHOICES[bankIndex].label : "no bank to pick" },
      { label: "Beneficiary name", name: "beneficiary_name", value: beneficiary },
      { label: "Beneficiary account", name: ["other_account_scheme", "other_account"], value: [to.scheme, demoDigits(to.digits)] },
      { label: "Currency", name: "currency", value: currency },
      { label: "Amount", name: "amount", value: amount.toFixed(2) },
      { label: "Description", name: "description", value: purpose },
    ],
  };
  $("#demo-story").textContent = DEMO_EXAMPLE.story;
  $("#demo-rows").innerHTML = DEMO_EXAMPLE.fields.map((field, index) =>
    `<tr><td>${esc(field.label)}</td><td class="value">${esc([].concat(field.value).join(" · "))}</td>` +
    `<td><button type="button" class="small demo-use" data-index="${index}">Populate</button></td></tr>`).join("");
}

// Put one field of the example into the Send form. The bank goes first in Populate all, because picking a bank resets the beneficiary name.
async function demoUse(field) {
  const send = $("#send-form").elements;
  if (field.bank !== undefined) {
    if (field.bank < 0) return;
    $("#send-other-bank").value = String(field.bank);
    await applySendChoice(SEND_BANK_CHOICES[field.bank]);
    return;
  }
  [].concat(field.name).forEach((name, i) => { send.namedItem(name).value = [].concat(field.value)[i]; });
  if ([].concat(field.name).includes("currency")) void renderSendNodeAccount();
}

// Put the whole example into the Send form.
async function demoUseAll() {
  if (!DEMO_EXAMPLE) return;
  const fields = DEMO_EXAMPLE.fields;
  for (const field of fields.filter((f) => f.bank !== undefined)) await demoUse(field);
  for (const field of fields.filter((f) => f.bank === undefined)) await demoUse(field);
}

// Read and write this browser's remembered demo settings; storage may be blocked, so failures are ignored.
function demoRemembered(key) {
  try { return localStorage.getItem(key); } catch { return null; }
}
function demoRemember(key, value) {
  try { localStorage.setItem(key, value); } catch { /* storage may be blocked */ }
}

// Show or hide the demo popup, and remember which.
function demoShow(open) {
  $("#demo").hidden = !open;
  demoRemember("demo-open", open ? "1" : "0");
}

// Keep the popup's top-left corner on screen, so its title bar can always be grabbed.
function demoPlace(left, top) {
  const panel = $("#demo");
  const maxLeft = Math.max(0, window.innerWidth - 80);
  const maxTop = Math.max(0, window.innerHeight - 40);
  panel.style.left = `${Math.min(Math.max(0, left), maxLeft)}px`;
  panel.style.top = `${Math.min(Math.max(0, top), maxTop)}px`;
  panel.style.right = "auto";
}

// Drag the popup by its title bar, with mouse, pen or touch, and remember where it was left.
function initDemoDrag() {
  const panel = $("#demo");
  const handle = $("#demo-title");
  const saved = (demoRemembered("demo-position") || "").split(",").map(Number);
  if (saved.length === 2 && saved.every(Number.isFinite)) demoPlace(saved[0], saved[1]);
  let start = null;
  handle.addEventListener("pointerdown", (e) => {
    if (e.target.closest("button")) return;
    const box = panel.getBoundingClientRect();
    start = { x: e.clientX - box.left, y: e.clientY - box.top };
    handle.setPointerCapture(e.pointerId);
  });
  handle.addEventListener("pointermove", (e) => {
    if (start) demoPlace(e.clientX - start.x, e.clientY - start.y);
  });
  const stop = () => {
    if (!start) return;
    start = null;
    demoRemember("demo-position", `${parseInt(panel.style.left, 10)},${parseInt(panel.style.top, 10)}`);
  };
  handle.addEventListener("pointerup", stop);
  handle.addEventListener("pointercancel", stop);
}

// Fill the country pickers (remembering the last choice) and make the first example.
async function initDemo() {
  if (!$("#demo")) return;
  // On the page itself, not in the Send section, so it stays visible when that section is folded.
  document.body.append($("#demo"));
  initDemoDrag();
  $("#demo-toggle").addEventListener("click", () => demoShow($("#demo").hidden));
  $("#demo-close").addEventListener("click", () => demoShow(false));
  demoShow(demoRemembered("demo-open") === "1");
  const countries = Object.keys(DEMO_COUNTRIES).map((name) => `<option>${name}</option>`).join("");
  for (const [id, fallback] of [["demo-from", "Nigeria"], ["demo-to", "Kenya"]]) {
    const select = $(`#${id}`);
    select.innerHTML = countries;
    const saved = demoRemembered(id);
    select.value = saved && DEMO_COUNTRIES[saved] ? saved : fallback;
    select.addEventListener("change", () => {
      demoRemember(id, select.value);
      void demoNew();
    });
  }
  $("#demo-new").addEventListener("click", demoNew);
  $("#demo-all").addEventListener("click", demoUseAll);
  $("#demo-rows").addEventListener("click", (e) => {
    const button = e.target.closest(".demo-use");
    if (button && DEMO_EXAMPLE) void demoUse(DEMO_EXAMPLE.fields[Number(button.dataset.index)]);
  });
  await demoNew();
}

async function boot() {
  initSectionFolds();
  const r = await getJson("/api/nodes");
  NODES = r.ok && Array.isArray(r.body) ? r.body : [];
  // Each node's OBP host, for the tabs, before anything is drawn.
  await Promise.all(NODES.map((n) => fetchStatus(n.name)));
  renderHostTabs();
  fillNodeSelects();
  await applyUiDefaults();
  initFieldHistory($("#send-form"));
  initFieldHistory($("#settle-form"));
  $("#send-form")?.addEventListener("submit", onSend);
  $("#introduce-form")?.addEventListener("submit", onIntroduce);
  $("#introduce-pick")?.addEventListener("change", onIntroducePick);
  $("#introduce-node")?.addEventListener("change", fillIntroduceForm);
  // The accept forms are redrawn with the tables, so their submit is caught on the document.
  document.addEventListener("submit", (e) => {
    const form = e.target.closest(".accept-form");
    if (!form) return;
    e.preventDefault();
    void onAccept(form);
  });
  $("#settle-form")?.addEventListener("submit", onSettle);
  $("#send-node")?.addEventListener("change", () => {
    // A new example once the bank list is redrawn, so it picks from this node's banks and corridor currencies.
    void fillSendBanks().then(() => { if ($("#demo")) void demoNew(); });
    void fillSettleBanks();
    void renderSendNodeAccount();
  });
  $("#send-other-bank")?.addEventListener("change", (e) => applySendChoice(SEND_BANK_CHOICES[Number(e.target.value)]));
  // OBP-API names the Counterparty it makes for a beneficiary after the beneficiary name, and a name
  // may be used only once per account. So a typed bank routing, such as a BIC, renames the default name too.
  $("#send-form")?.elements.namedItem("other_bank")?.addEventListener("input", (e) => {
    const name = $("#send-form").elements.namedItem("beneficiary_name");
    if (name.value.startsWith("Beneficiary at ")) name.value = `Beneficiary at ${e.target.value.trim()}`;
  });
  $("#send-form")?.elements.namedItem("currency")
    ?.addEventListener("input", renderSendNodeAccount);
  await fillSendBanks();
  await fillSettleBanks();
  await initDemo();
  document.addEventListener("click", (e) => {
    const copy = e.target.closest(".copy");
    if (copy) void copyFrom(copy);
    const btn = e.target.closest(".corridor-btn");
    if (btn) void showCorridor(btn.dataset.node, btn.dataset.key);
    const tab = e.target.closest(".host-tab");
    if (tab && tab.dataset.host !== CURRENT_HOST) void selectHost(tab.dataset.host);
  });
  await refresh();
  setInterval(() => { if (!document.hidden) void refresh(); }, POLL_MS);
}

void boot();
