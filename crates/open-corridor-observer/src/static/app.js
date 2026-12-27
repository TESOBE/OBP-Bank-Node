/*
 * Copyright (C) 2025-2026 TESOBE GmbH
 * SPDX-License-Identifier: AGPL-3.0-or-later
 * Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.
 */
// Open Corridor observer pages. Every page reads this observer's own JSON, which holds only what is on the public chain.

const LOGO = '<svg width="28" height="28" viewBox="0 439 127 127" fill="none" xmlns="http://www.w3.org/2000/svg" role="img" aria-label="Open Bank Project"><path d="M126.423 502.211C126.423 514.713 122.716 526.935 115.77 537.33C108.824 547.725 98.9518 555.827 87.4014 560.611C75.8511 565.396 63.1414 566.647 50.8795 564.208C38.6177 561.769 27.3545 555.749 18.5142 546.909C9.67395 538.068 3.65365 526.805 1.21462 514.543C-1.22441 502.282 0.027385 489.572 4.81171 478.021C9.59603 466.471 17.698 456.599 28.0931 449.653C38.4881 442.707 50.7094 439 63.2115 439C71.5129 438.999 79.7332 440.633 87.403 443.809C95.0727 446.985 102.042 451.641 107.912 457.511C113.782 463.381 118.438 470.35 121.614 478.02C124.79 485.69 126.424 493.91 126.423 502.211" fill="#51B265"/><path d="M89.3142 499.53C106.578 469.465 82.4636 462.82 82.4636 462.82C56.3139 454.991 39.1581 469.896 39.1581 469.896C26.6704 478.704 26.7976 500.235 26.7976 500.235C25.5939 527.852 42.1038 536.631 42.1038 536.631C42.1038 536.631 62.0684 550.489 87.9049 539.821C113.741 529.154 89.3534 499.51 89.3534 499.51L89.3142 499.53ZM77.2767 529.643C58.1342 531.953 49.8743 526.306 49.8743 526.306C49.8743 526.306 40.3227 520.591 40.0291 504.834C39.7355 489.078 43.5718 484.498 43.5718 484.498C45.9896 480.607 49.6165 477.616 53.8966 475.983C63.2917 472.372 73.8612 474.104 73.8612 474.104C73.8612 474.104 89.5197 475.249 79.4787 489.939C79.4787 489.939 59.8371 475.425 51.2445 490.996C51.2445 490.996 45.3725 503.171 53.6128 513.906C61.8531 524.642 80.7608 509.16 80.7608 509.16C80.7608 509.16 96.4682 527.343 77.3159 529.643H77.2767ZM71.4439 500.009L63.1547 504.903C60.6102 501.125 63.1058 496.222 63.1058 496.222L71.4439 500.009Z" fill="white"/></svg>';

const PAGES = [['/', 'Public Information'], ['/promises', 'Promises'], ['/settlements', 'Settlements'], ['/introductions', 'Introductions'], ['/records', 'Records'], ['/wallets', 'Wallets'], ['/verify', 'Check hashed details'], ['/help', 'Help']];

const KIND_NAMES = { promise: 'Promise', settlement_record: 'Settlement record', exception: 'Exception', ada_settlement: 'ADA settlement', introduction: 'Introduction', other: 'Other' };
const KINDS = Object.keys(KIND_NAMES);

let STATUS = null;

// Escape text for HTML.
function esc(value) {
  return String(value ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

async function getJson(path, options) {
  const response = await fetch(path, options);
  const body = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(body.error || `${path} answered ${response.status}`);
  return body;
}

function ada(lovelace) {
  if (lovelace === null || lovelace === undefined) return '';
  return (lovelace / 1e6).toLocaleString('en-GB', { maximumFractionDigits: 6 }) + ' ADA';
}

function count(n) { return Number(n || 0).toLocaleString('en-GB'); }

function short(text, keep = 10) {
  if (!text) return '';
  return text.length > keep * 2 + 1 ? `${text.slice(0, keep)}…${text.slice(-6)}` : text;
}

function when(iso) {
  if (!iso) return '';
  return iso.replace('T', ' ').replace('Z', ' UTC');
}

function kindTag(kind) { return `<span class="tag ${esc(kind)}">${esc(KIND_NAMES[kind] || kind)}</span>`; }

function copyButton(text) { return `<button class="copy" type="button" data-copy="${esc(text)}" title="Copy">copy</button>`; }

function walletLink(address) {
  if (!address) return '';
  return `<a class="mono" href="/records?wallet=${encodeURIComponent(address)}" title="${esc(address)}">${esc(short(address, 14))}</a>${copyButton(address)}`;
}

function txLink(txId) { return `<a class="mono" href="/record?tx=${encodeURIComponent(txId)}">${esc(short(txId))}</a>`; }

function explorerTx(txId) { return STATUS ? `${STATUS.explorer_url}/transaction/${encodeURIComponent(txId)}` : '#'; }

document.addEventListener('click', event => {
  const button = event.target.closest('button.copy');
  if (!button) return;
  void navigator.clipboard?.writeText(button.dataset.copy).then(() => { button.textContent = 'copied'; setTimeout(() => { button.textContent = 'copy'; }, 1200); });
});

// The header on every page, with how far the reader has got.
function header(title) {
  const here = location.pathname;
  const nav = PAGES.map(([path, name]) => `<a href="${path}"${path === here ? ' class="current"' : ''}>${name}</a>`).join(' · ');
  document.querySelector('header').innerHTML = `<a class="brand-logo" href="/" title="Open Corridor observer">${LOGO}</a><h1>${esc(title)}</h1><nav class="page-nav">${nav}</nav><div class="reading" id="reading"></div>`;
}

async function refreshStatus() {
  try {
    STATUS = await getJson('/api/status');
    const p = STATUS.progress;
    const behind = p.tip_height && p.read_height ? p.tip_height - p.read_height : null;
    const state = !p.connected ? 'not connected to Ogmios' + (p.last_error ? `: ${p.last_error}` : '') : behind > 5 ? `catching up, ${count(behind)} blocks behind` : 'up to date';
    const at = p.read_height ? `block ${count(p.read_height)} (${when(STATUS.read_time)})` : 'no block yet';
    document.getElementById('reading').innerHTML = `<span class="dot ${p.connected ? 'on' : 'off'}"></span>${esc(STATUS.network)}: read to ${at}, ${esc(state)}`;
  } catch (error) {
    document.getElementById('reading').innerHTML = `<span class="dot off"></span>${esc(error.message)}`;
  }
  return STATUS;
}

function startPage(title, render, everyMs = 15000) {
  header(title);
  const run = async () => { await refreshStatus(); try { await render(); } catch (error) { showError(error); } };
  void run();
  if (everyMs) setInterval(run, everyMs);
}

function showError(error) {
  const main = document.querySelector('main');
  let box = document.getElementById('page-error');
  if (!box) { box = document.createElement('section'); box.id = 'page-error'; box.className = 'result bad'; main.prepend(box); }
  box.textContent = error.message;
}

// ---- Public Information ----

async function renderOverview() {
  const { wallets } = await getJson('/api/wallets');
  const counts = STATUS.counts || {};
  const pageFor = kind => ({ promise: '/promises', ada_settlement: '/settlements', introduction: '/introductions' }[kind] || `/records?kind=${kind}`);
  document.getElementById('cards').innerHTML = KINDS.filter(kind => kind !== 'other' || counts.other).map(kind => `<a class="card" href="${pageFor(kind)}" style="text-decoration:none;color:inherit"><div class="number">${count(counts[kind])}</div><div class="label">${KIND_NAMES[kind]}s</div></a>`).join('') + `<a class="card" href="/wallets" style="text-decoration:none;color:inherit"><div class="number">${count(wallets.length)}</div><div class="label">Wallets</div></a>`;
}

// ---- Promises ----

// One colour per wallet, in a fixed order (wallets sorted by address), so a wallet keeps its colour when others appear. Validated categorical palette; past eight wallets, the rest share grey as Other.
const WALLET_COLOURS = ['#2a78d6', '#eb6834', '#1baf7a', '#eda100', '#e87ba4', '#008300', '#6250d6', '#e34948'];
const OTHER_COLOUR = '#9aa0a8';

function walletColours(addresses) {
  const colours = {};
  const fitsAll = addresses.length <= WALLET_COLOURS.length;
  addresses.forEach((address, index) => {
    colours[address] = fitsAll || index < WALLET_COLOURS.length - 1 ? WALLET_COLOURS[index] : OTHER_COLOUR;
  });
  return colours;
}

// Every day from first to last, so quiet days show as gaps.
function dayRange(first, last) {
  const days = [];
  for (let day = new Date(first + 'T00:00:00Z'); day <= new Date(last + 'T00:00:00Z'); day.setUTCDate(day.getUTCDate() + 1)) days.push(day.toISOString().slice(0, 10));
  return days;
}

// One kind of record per day, each bar split by the wallet that signed them, and a table per wallet.
async function renderDailyByWallet(kind, noun, chartBox, tableBox, extra = null) {
  const [{ wallets }, { days }] = await Promise.all([getJson('/api/wallets'), getJson(`/api/days/wallets?kind=${kind}`)]);
  if (!days.length) { chartBox.innerHTML = `<p class="hint">No ${noun} has been read yet.</p>`; tableBox.innerHTML = ''; return; }
  const active = wallets.map(w => w.address).filter(address => days.some(d => d.wallet === address));
  const colours = walletColours(wallets.map(w => w.address));
  const byDay = {};
  days.forEach(d => { (byDay[d.day] ||= {})[d.wallet] = d.count; });
  const dayList = dayRange(days[0].day, days[days.length - 1].day);
  const totalOn = day => Object.values(byDay[day] || {}).reduce((a, b) => a + b, 0);
  const most = Math.max(...dayList.map(totalOn));
  const left = 34, top = 8, height = 220, step = Math.max(4, Math.min(24, 960 / dayList.length)), barWidth = Math.max(2, step - 2), width = left + dayList.length * step + 8;
  const y = n => top + height - (n / most) * height;
  const ticks = [0, Math.round(most / 2), most].filter((tick, index, all) => all.indexOf(tick) === index);
  const grid = ticks.map(tick => `<line x1="${left}" x2="${width}" y1="${y(tick)}" y2="${y(tick)}" stroke="#e2e4e8" stroke-width="1"/><text x="${left - 6}" y="${y(tick) + 4}" text-anchor="end" fill="#6a7280">${tick}</text>`).join('');
  const plural = n => `${n} ${noun}${n === 1 ? '' : 's'}`;
  const bars = dayList.map((day, index) => {
    let base = top + height;
    const x = left + index * step;
    return active.map(address => {
      const n = (byDay[day] || {})[address] || 0;
      if (!n) return '';
      const h = (n / most) * height;
      base -= h;
      return `<rect x="${x}" y="${base + 1}" width="${barWidth}" height="${Math.max(1, h - 2)}" rx="1" fill="${colours[address]}"><title>${day}\n${short(address, 14)}: ${plural(n)}\n${plural(totalOn(day))} that day in all</title></rect>`;
    }).join('');
  }).join('');
  const labels = `<text x="${left}" y="${top + height + 16}" fill="#6a7280">${dayList[0]}</text><text x="${width - 8}" y="${top + height + 16}" text-anchor="end" fill="#6a7280">${dayList[dayList.length - 1]}</text>`;
  const totals = {};
  days.forEach(d => { totals[d.wallet] = (totals[d.wallet] || 0) + d.count; });
  const legend = active.map(address => `<span><i style="background:${colours[address]}"></i><span class="mono">${esc(short(address, 10))}</span> ${count(totals[address])}</span>`).join('');
  chartBox.innerHTML = `<svg viewBox="0 0 ${width} ${top + height + 24}" width="100%" style="max-width:${Math.max(width, 320)}px" role="img" aria-label="${noun}s per day, by wallet">${grid}${bars}${labels}</svg><div class="legend">${legend}</div>`;
  const byAddress = Object.fromEntries(wallets.map(w => [w.address, w]));
  const rows = active.map(address => {
    const mine = days.filter(d => d.wallet === address);
    const busiest = mine.reduce((best, d) => (d.count > best.count ? d : best), mine[0]);
    return `<tr><td><i class="swatch" style="background:${colours[address]}"></i>${walletLink(address)}</td><td class="num">${count(totals[address])}</td>${extra ? `<td class="num">${extra.cell(byAddress[address])}</td>` : ''}<td class="num">${count(mine.length)}</td><td>${mine[0].day}</td><td>${mine[mine.length - 1].day}</td><td>${busiest.day} (${count(busiest.count)})</td></tr>`;
  }).join('');
  const nounTitle = noun.charAt(0).toUpperCase() + noun.slice(1);
  tableBox.innerHTML = `<table><thead><tr><th>Wallet</th><th class="num">${nounTitle}s</th>${extra ? `<th class="num">${extra.title}</th>` : ''}<th class="num">Days with ${noun}s</th><th>First</th><th>Latest</th><th>Busiest day</th></tr></thead><tbody>${rows}</tbody></table>`;
}

async function renderPromises() {
  await renderDailyByWallet('promise', 'promise', document.getElementById('promises-chart'), document.getElementById('promises-table'));
}

// ---- Settlements ----

async function renderSettlements() {
  const [{ wallets }, { flows }] = await Promise.all([getJson('/api/wallets'), getJson('/api/flows')]);
  renderNetwork(wallets, flows);
  await renderDailyByWallet('ada_settlement', 'settlement', document.getElementById('settlements-chart'), document.getElementById('settlements-table'), { title: 'ADA paid', cell: wallet => ada(wallet?.lovelace_sent) });
}

// The wallets that paid or were paid in ADA settlements, in a circle, with an arrow for each payer and payee.
function renderNetwork(wallets, flows) {
  const box = document.getElementById('network-view');
  const colours = walletColours(wallets.map(w => w.address));
  const involved = wallets.filter(w => flows.some(f => f.from === w.address || f.to === w.address));
  if (!involved.length) { box.innerHTML = '<p class="hint">No ADA settlement has been read yet.</p>'; return; }
  const settlementsOf = address => flows.filter(f => f.from === address || f.to === address).reduce((a, f) => a + f.count, 0);
  const most = Math.max(1, ...involved.map(w => settlementsOf(w.address)));
  const size = 520, centre = size / 2, radius = involved.length === 1 ? 0 : 190;
  const place = {}, radiusOf = {};
  involved.forEach((wallet, index) => {
    const angle = (2 * Math.PI * index) / involved.length - Math.PI / 2;
    place[wallet.address] = [centre + radius * Math.cos(angle), centre + radius * Math.sin(angle)];
    radiusOf[wallet.address] = 14 + 22 * Math.sqrt(settlementsOf(wallet.address) / most);
  });
  // Move a point towards another by a distance, so an arrow starts and ends at a circle's edge.
  const towards = ([x, yy], [tx, ty], by) => { const d = Math.hypot(tx - x, ty - yy) || 1; return [x + (tx - x) * by / d, yy + (ty - yy) * by / d]; };
  const arrows = flows.filter(flow => place[flow.from] && place[flow.to]).map(flow => {
    const [cx1, cy1] = place[flow.from], [cx2, cy2] = place[flow.to];
    const mx = (cx1 + cx2) / 2 + (cy2 - cy1) * 0.15, my = (cy1 + cy2) / 2 - (cx2 - cx1) * 0.15;
    const [x1, y1] = towards([cx1, cy1], [mx, my], radiusOf[flow.from]);
    const [x2, y2] = towards([cx2, cy2], [mx, my], radiusOf[flow.to] + 3);
    return `<path class="net-flow" d="M${x1},${y1} Q${mx},${my} ${x2},${y2}" marker-end="url(#arrow)"><title>${count(flow.count)} settlements, ${ada(flow.lovelace)}</title></path><text x="${mx}" y="${my}" text-anchor="middle">${count(flow.count)} · ${ada(flow.lovelace)}</text>`;
  }).join('');
  const circles = involved.map(wallet => {
    const [x, y] = place[wallet.address];
    const r = radiusOf[wallet.address];
    return `<a href="/records?wallet=${encodeURIComponent(wallet.address)}"><circle class="net-wallet" cx="${x}" cy="${y}" r="${r}" style="stroke:${colours[wallet.address]};stroke-width:3"><title>${esc(wallet.address)}\n${settlementsOf(wallet.address)} settlements paid or received</title></circle></a><text x="${x}" y="${y + r + 14}" text-anchor="middle" class="mono">${esc(short(wallet.address, 8))}</text><text x="${x}" y="${y + 4}" text-anchor="middle">${count(settlementsOf(wallet.address))}</text>`;
  }).join('');
  box.innerHTML = `<svg viewBox="0 0 ${size} ${size}" width="100%" style="max-width:${size}px" role="img" aria-label="Wallets and the ADA settlements between them"><defs><marker id="arrow" viewBox="0 0 10 10" refX="10" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="#9a6700"/></marker></defs>${arrows}${circles}</svg>`;
}

// ---- Introductions ----

// How long between two slots, in words.
function took(seconds) {
  if (seconds < 3600) return `${Math.max(1, Math.round(seconds / 60))} min`;
  if (seconds < 172800) return `${Math.round(seconds / 3600)} h`;
  return `${Math.round(seconds / 86400)} days`;
}

// Introductions paired up by wallet: the first one between two wallets, and the first one back, which answers it.
function pairIntroductions(introductions) {
  const pairs = new Map();
  for (const intro of introductions) {
    const key = [intro.from, intro.to].sort((a, b) => a.localeCompare(b)).join('|');
    const pair = pairs.get(key);
    if (!pair) pairs.set(key, { first: intro, answer: null, more: 0 });
    else if (!pair.answer && intro.from === pair.first.to) pair.answer = intro;
    else pair.more += 1;
  }
  return [...pairs.values()];
}

async function renderIntroductions() {
  const [{ wallets }, { introductions }, { flows }] = await Promise.all([getJson('/api/wallets'), getJson('/api/introductions'), getJson('/api/flows')]);
  const colours = walletColours(wallets.map(w => w.address));
  const pairs = pairIntroductions(introductions);
  const graphBox = document.getElementById('introductions-graph'), tableBox = document.getElementById('introductions-table');
  if (!pairs.length) { graphBox.innerHTML = '<p class="hint">No introduction has been read yet.</p>'; tableBox.innerHTML = ''; return; }
  const settledBetween = (a, b) => flows.filter(f => (f.from === a && f.to === b) || (f.from === b && f.to === a)).reduce((n, f) => n + f.count, 0);
  const twoWay = pairs.filter(p => p.answer).length;
  document.getElementById('introductions-summary').textContent = `${count(pairs.length)} pairs of wallets introduced: ${count(twoWay)} answered both ways, ${count(pairs.length - twoWay)} one way so far.`;

  // The graph: wallets in a circle, a solid line for a pair introduced both ways, a dashed arrow for one way.
  const involved = wallets.map(w => w.address).filter(a => pairs.some(p => p.first.from === a || p.first.to === a));
  const size = 520, centre = size / 2, radius = involved.length === 1 ? 0 : 175, r = 22;
  const place = {};
  involved.forEach((address, index) => {
    const angle = (2 * Math.PI * index) / involved.length - Math.PI / 2;
    place[address] = [centre + radius * Math.cos(angle), centre + radius * Math.sin(angle)];
  });
  const towards = ([x, y], [tx, ty], by) => { const d = Math.hypot(tx - x, ty - y) || 1; return [x + (tx - x) * by / d, y + (ty - y) * by / d]; };
  const lines = pairs.filter(p => place[p.first.from] && place[p.first.to]).map(p => {
    const [x1, y1] = towards(place[p.first.from], place[p.first.to], r + 2), [x2, y2] = towards(place[p.first.to], place[p.first.from], r + 4);
    const title = p.answer ? `introduced both ways; answered after ${took(p.answer.slot - p.first.slot)}` : 'introduced one way, not answered yet';
    return `<line x1="${x1}" y1="${y1}" x2="${x2}" y2="${y2}" class="${p.answer ? 'intro-two-way' : 'intro-one-way'}" marker-end="url(#intro-arrow)"${p.answer ? ' marker-start="url(#intro-arrow-back)"' : ''}><title>${title}</title></line>`;
  }).join('');
  const circles = involved.map(address => {
    const [x, y] = place[address];
    // The label goes above a circle in the top half and below one in the bottom half, away from the lines in the middle.
    const labelY = y < centre - 1 ? y - r - 8 : y + r + 16;
    return `<a href="/records?wallet=${encodeURIComponent(address)}"><circle class="net-wallet" cx="${x}" cy="${y}" r="${r}" style="stroke:${colours[address] || OTHER_COLOUR};stroke-width:3"><title>${esc(address)}</title></circle></a><text x="${x}" y="${labelY}" text-anchor="middle" class="mono">${esc(short(address, 8))}</text>`;
  }).join('');
  graphBox.innerHTML = `<svg viewBox="0 0 ${size} ${size}" width="100%" style="max-width:${size}px" role="img" aria-label="Wallets and the introductions between them"><defs>
      <marker id="intro-arrow" viewBox="0 0 10 10" refX="10" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0,0 L10,5 L0,10 z" fill="#1d2229"/></marker>
      <marker id="intro-arrow-back" viewBox="0 0 10 10" refX="0" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M10,0 L0,5 L10,10 z" fill="#1d2229"/></marker>
    </defs>${lines}${circles}</svg>
    <div class="legend"><span><svg width="34" height="8"><line x1="0" y1="4" x2="34" y2="4" class="intro-two-way"/></svg> both ways</span><span><svg width="34" height="8"><line x1="0" y1="4" x2="34" y2="4" class="intro-one-way"/></svg> one way so far</span></div>`;

  // The table: one row per pair, newest first.
  const rows = pairs.slice().reverse().map(p => {
    const settled = settledBetween(p.first.from, p.first.to);
    return `<tr>
      <td><i class="swatch" style="background:${colours[p.first.from] || OTHER_COLOUR}"></i>${walletLink(p.first.from)}</td>
      <td><i class="swatch" style="background:${colours[p.first.to] || OTHER_COLOUR}"></i>${walletLink(p.first.to)}</td>
      <td>${esc(when(p.first.block_time))}<div>${txLink(p.first.tx_id)}</div></td>
      <td>${p.answer ? `${esc(when(p.answer.block_time))}<div>${txLink(p.answer.tx_id)}</div>` : ''}</td>
      <td class="num">${p.answer ? took(p.answer.slot - p.first.slot) : ''}</td>
      <td><span class="tag ${p.answer ? 'two-way' : 'one-way'}">${p.answer ? 'both ways' : 'one way'}</span>${p.more ? `<div class="hint">${p.more} more between them</div>` : ''}</td>
      <td class="num">${settled ? count(settled) : ''}</td>
    </tr>`;
  }).join('');
  tableBox.innerHTML = `<table><thead><tr><th>Introduced by</th><th>To</th><th>Introduced</th><th>Answered</th><th class="num">Took</th><th>Status</th><th class="num">ADA settlements between them</th></tr></thead><tbody>${rows}</tbody></table>`;
}

// ---- Records ----

let recordsShown = [];

async function renderRecords(append = false) {
  const params = new URLSearchParams(location.search);
  const query = new URLSearchParams();
  ['kind', 'wallet'].forEach(name => { if (params.get(name)) query.set(name, params.get(name)); });
  query.set('limit', '100');
  if (append && recordsShown.length) query.set('before_slot', recordsShown[recordsShown.length - 1].slot);
  const { records } = await getJson(`/api/records?${query}`);
  recordsShown = append ? recordsShown.concat(records) : records;
  const wallet = params.get('wallet');
  document.getElementById('records-table').innerHTML = recordsShown.length ? `<table><thead><tr><th>Block time</th><th>Kind</th><th>Sender</th><th>Recipient</th><th class="num">Paid</th><th class="num">Left with sender</th><th>Commitment or key</th><th>Transaction</th></tr></thead><tbody>${recordsShown.map(r => `<tr><td>${esc(when(r.block_time))}</td><td>${kindTag(r.kind)}</td><td>${r.sender === wallet ? '<b>this wallet</b>' : walletLink(r.sender)}</td><td>${r.recipient === wallet && wallet ? '<b>this wallet</b>' : walletLink(r.recipient)}</td><td class="num">${ada(r.lovelace_sent)}</td><td class="num">${ada(r.sender_left_lovelace)}</td><td class="mono">${esc(short(r.commitment || r.idempotency_key || '', 12))}</td><td>${txLink(r.tx_id)}</td></tr>`).join('')}</tbody></table>` : '<p class="hint">No record matches yet.</p>';
  document.getElementById('older').style.display = records.length === 100 ? '' : 'none';
}

function setUpRecordFilters() {
  const params = new URLSearchParams(location.search);
  const kind = document.getElementById('kind'), wallet = document.getElementById('wallet');
  kind.innerHTML = '<option value="">All kinds</option>' + KINDS.map(k => `<option value="${k}">${KIND_NAMES[k]}</option>`).join('');
  kind.value = params.get('kind') || '';
  wallet.value = params.get('wallet') || '';
  document.getElementById('filters').addEventListener('submit', event => {
    event.preventDefault();
    const next = new URLSearchParams();
    if (kind.value) next.set('kind', kind.value);
    if (wallet.value.trim()) next.set('wallet', wallet.value.trim());
    location.search = next.toString();
  });
  document.getElementById('older').addEventListener('click', () => renderRecords(true).catch(showError));
}

// ---- One record ----

async function renderRecord() {
  const txId = new URLSearchParams(location.search).get('tx');
  const box = document.getElementById('record');
  if (!txId) { box.innerHTML = '<p class="hint">Pick a record on the Records page.</p>'; return; }
  const r = await getJson(`/api/records/${encodeURIComponent(txId)}`);
  const rows = [
    ['Kind', kindTag(r.kind) + ` <span class="mono">${esc(r.schema)}</span>`],
    ['Transaction', `<span class="mono">${esc(r.tx_id)}</span>${copyButton(r.tx_id)} <a href="${explorerTx(r.tx_id)}" target="_blank" rel="noopener">on the block explorer</a>`],
    ['Block', `${count(r.height)}, slot ${count(r.slot)}, <span class="mono">${esc(short(r.block_id, 12))}</span>`],
    ['Block time', esc(when(r.block_time))],
    ['Node timestamp', r.node_timestamp ? `<span class="mono">${esc(r.node_timestamp)}</span>` : ''],
    ['Sender', walletLink(r.sender)],
    ['Signing key', r.signer_key ? `<span class="mono">${esc(r.signer_key)}</span>` : ''],
    ['Recipient', walletLink(r.recipient)],
    ['Paid', ada(r.lovelace_sent)],
    ['Left with sender', ada(r.sender_left_lovelace)],
    ['Fee', ada(r.fee_lovelace)],
    ['Commitment', r.commitment ? `<span class="mono">${esc(r.commitment)}</span>${copyButton(r.commitment)} <a href="/verify?tx=${encodeURIComponent(r.tx_id)}">check its hashed details</a>` : ''],
    ['Idempotency key', r.idempotency_key ? `<span class="mono">${esc(r.idempotency_key)}</span>` : ''],
  ].filter(([, value]) => value);
  const outputs = r.outputs.map(o => `<tr><td class="mono">${esc(o.address)}</td><td class="num">${ada(o.lovelace)}</td><td>${o.address === r.sender ? 'back to the sender' : 'to another wallet'}</td></tr>`).join('');
  box.innerHTML = `<table class="details"><tbody>${rows.map(([name, value]) => `<tr class="public"><th>${name}</th><td>${value}</td></tr>`).join('')}</tbody></table>
    <h3>Outputs</h3><table><thead><tr><th>Wallet</th><th class="num">ADA</th><th></th></tr></thead><tbody>${outputs}</tbody></table>
    <h3>Metadata exactly as on the chain (label 5198160)</h3><pre>${esc(JSON.stringify(r.metadata, null, 2))}</pre>
    <h3>Not on the chain</h3><ul class="plain hidden">${notOnChain(r.kind).map(item => `<li>${item}</li>`).join('')}</ul>`;
}

// What a record of this kind keeps off the chain.
function notOnChain(kind) {
  if (kind === 'ada_settlement') return ['The payments this settlement nets, and their amounts, currencies, names and accounts. Only the net figure, in ADA, is on the chain.', 'Which bank owns either wallet.'];
  if (kind === 'promise') return ['The amount and currency of the payment.', 'The names and accounts of the people paying and being paid.', 'Which bank the payment is to: a promise is a payment from the sending wallet back to itself.'];
  if (kind === 'settlement_record') return ['The net amount and currency settled, and which promises it covers.', 'Which bank it settled with.'];
  if (kind === 'introduction') return ['Which banks the two wallets belong to: only a fingerprint of the details is on the chain.', 'Whether the other bank checked it with the bank that sent it. Its reply, paid back to this wallet, shows it accepted.'];
  if (kind === 'exception') return ['Which payment could not be settled, and why.', 'Its amount and the people in it.'];
  return ['This record has a schema the observer does not know, so it cannot say.'];
}

// ---- Wallets ----

async function renderWallets() {
  const { wallets } = await getJson('/api/wallets');
  document.getElementById('wallets-table').innerHTML = wallets.length ? `<table><thead><tr><th>Wallet</th><th>First record</th><th>Latest record</th>${KINDS.map(k => `<th class="num">${KIND_NAMES[k]}s</th>`).join('')}<th class="num">ADA paid</th><th class="num">Settlements received</th><th class="num">ADA received</th><th class="num">Left after latest record</th></tr></thead><tbody>${wallets.map(w => `<tr><td>${walletLink(w.address)}</td><td>${esc(when(slotTime(w.first_slot)))}</td><td>${esc(when(slotTime(w.last_slot)))}</td>${KINDS.map(k => `<td class="num">${count(w.signed[k])}</td>`).join('')}<td class="num">${ada(w.lovelace_sent)}</td><td class="num">${count(w.settlements_received)}</td><td class="num">${ada(w.lovelace_received)}</td><td class="num">${ada(w.latest_left_lovelace)}</td></tr>`).join('')}</tbody></table>` : '<p class="hint">No wallet has been seen yet.</p>';
}

const SLOT_ZERO = { mainnet: 1591566291, preprod: 1655683200, preview: 1666656000 };
function slotTime(slot) {
  if (slot === null || slot === undefined || !STATUS || !(STATUS.network in SLOT_ZERO)) return '';
  return new Date((SLOT_ZERO[STATUS.network] + slot) * 1000).toISOString().replace(/\.\d+Z$/, 'Z');
}

// ---- Check hashed details ----

function setUpVerify() {
  const params = new URLSearchParams(location.search);
  document.getElementById('tx').value = params.get('tx') || '';
  document.getElementById('verify-form').addEventListener('submit', async event => {
    event.preventDefault();
    const out = document.getElementById('verify-result');
    try {
      const answer = await getJson('/api/verify', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ tx_id: document.getElementById('tx').value.trim() || null, commitment: document.getElementById('commitment').value.trim() || null, preimage: document.getElementById('preimage').value, salt: document.getElementById('salt').value }) });
      out.className = `result ${answer.matches ? 'ok' : 'bad'}`;
      out.innerHTML = answer.matches
        ? `<p><b>They match.</b> These details and this salt give exactly the fingerprint on the chain. So these are the details the bank wrote to the chain, and they have not been changed since.</p>`
        : `<p><b>They do not match.</b> The details or the salt are not exactly what the bank used.</p><p>Check that you pasted both in full, with nothing added or left out, not even a space or a line break. If they still do not match, these are not the details of this record.</p>`;
      out.innerHTML += `<table class="details" style="margin-top:.5rem"><tr><th>Fingerprint on the chain</th><td class="mono">${esc(answer.commitment)}</td></tr><tr><th>Fingerprint of what you pasted</th><td class="mono">${esc(answer.computed)}</td></tr></table>`;
    } catch (error) {
      out.className = 'result bad';
      out.textContent = error.message;
    }
  });
}
