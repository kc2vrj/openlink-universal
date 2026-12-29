// OpenLink Universal web UI. Plain JavaScript, no build step, no third-party code.
// Everything comes from the API (/api/v1); live updates arrive over /api/v1/events.
// DOM is built with h() and textContent only: nothing received is ever parsed as HTML.
'use strict';

// ---------- state ----------
const S = {
  me: null,            // {user, role, via, auth}; {guest: true} on the public dashboard
  systems: {},         // live status by name
  heard: [],           // last heard, newest first
  topology: null,      // {systems, bridges}
  warnings: [],
  host: null, hostPrev: null, cpuHist: [],
  logs: [], logSeq: 0,
  ws: null, wsUp: false, wsRetry: 1000,
  page: null,          // current page object {update?, onLog?, onAudit?}
};
const ROLE = { readonly: 0, operator: 1, admin: 2 };
const can = (r) => S.me && !S.me.guest && ROLE[S.me.role] >= ROLE[r] && (r === 'readonly' || S.me.auth);
const guest = () => !!(S.me && S.me.guest);

// ---------- helpers ----------
function h(tag, attrs, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k === 'class') e.className = v;
    else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else if (k === 'value') e.value = v;
    else if (k === 'checked') e.checked = !!v;
    else e.setAttribute(k, v === true ? '' : v);
  }
  add(e, kids);
  return e;
}
function add(e, ...kids) {
  for (const k of kids.flat(Infinity)) {
    if (k === null || k === undefined || k === false) continue;
    e.append(k instanceof Node ? k : document.createTextNode(String(k)));
  }
  return e;
}
const SVGNS = 'http://www.w3.org/2000/svg';
function sv(tag, attrs, ...kids) {
  const e = document.createElementNS(SVGNS, tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined) continue;
    if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v);
  }
  for (const k of kids.flat()) if (k !== null && k !== undefined) e.append(k instanceof Node ? k : document.createTextNode(String(k)));
  return e;
}
function clear(e) { while (e.firstChild) e.firstChild.remove(); return e; }
function replace(e, ...kids) { clear(e); return add(e, kids); }
const $ = (id) => document.getElementById(id);

class ApiError extends Error { constructor(status, msg) { super(msg); this.status = status; } }
async function api(method, path, body) {
  const opt = { method, headers: {}, credentials: 'same-origin' };
  if (method !== 'GET') opt.headers['X-OLU-CSRF'] = '1';
  if (body !== undefined) { opt.headers['Content-Type'] = 'application/json'; opt.body = JSON.stringify(body); }
  const r = await fetch(path, opt);
  const t = await r.text();
  let v = t;
  try { v = JSON.parse(t); } catch (_) { /* text */ }
  if (r.status === 401 && !path.startsWith('/api/v1/auth/')) sessionEnded();
  if (!r.ok) throw new ApiError(r.status, (v && v.error) || r.statusText || ('HTTP ' + r.status));
  return v;
}
// Logged in, and the server no longer knows the session (it ended, or the user was removed):
// say so and go to the login page, rather than quietly showing less.
let endingSession = false;
function sessionEnded() {
  if (endingSession || !S.me || S.me.guest || !S.me.auth || S.me.via !== 'session') return;
  endingSession = true;
  S.me = null;
  if (S.ws) S.ws.close();
  toast('Your login has ended. Please log in again.', 'bad');
  location.hash = '#/login';
  start().finally(() => { endingSession = false; });
}
// After the live connection comes back (e.g. olud restarted), check the login still holds.
async function checkSession() {
  if (!S.me || S.me.guest || !S.me.auth || S.me.via !== 'session') return;
  try { await get('/auth/me'); } catch (e) { if (e.status === 401) sessionEnded(); }
}
const get = (p) => api('GET', '/api/v1' + p);

let toastTimer = 0;
function toast(msg, kind) {
  const t = $('toast');
  t.className = 'toast ' + (kind || '');
  replace(t, msg);
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.add('hidden'), kind === 'bad' ? 9000 : 4000);
}
function fail(e) { toast(e.message || String(e), 'bad'); }

const pad2 = (n) => String(n).padStart(2, '0');
function clock(ms) { const d = new Date(ms); return pad2(d.getHours()) + ':' + pad2(d.getMinutes()) + ':' + pad2(d.getSeconds()); }
function dateTime(ms) { const d = new Date(ms); return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate()) + ' ' + clock(ms); }
function dur(ms) {
  if (ms === null || ms === undefined) return '';
  const s = Math.round(ms / 100) / 10;
  if (s < 60) return s.toFixed(1) + ' s';
  return Math.floor(s / 60) + ' m ' + Math.round(s % 60) + ' s';
}
/// How long since `ms`: "3 min", "2 h 5 min", "4 d 1 h".
function span(ms) {
  const s = Math.max(0, Math.floor((Date.now() - ms) / 1000)), m = Math.floor(s / 60), hh = Math.floor(m / 60);
  return s < 60 ? 'under a minute' : m < 60 ? `${m} min` : hh < 24 ? `${hh} h ${m % 60} min` : `${Math.floor(hh / 24)} d ${hh % 24} h`;
}
function ago(ms) {
  const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
  if (s < 60) return s + ' s ago';
  if (s < 3600) return Math.floor(s / 60) + ' min ago';
  if (s < 86400) return Math.floor(s / 3600) + ' h ago';
  return Math.floor(s / 86400) + ' d ago';
}
function bytes(n) {
  if (n === null || n === undefined) return '–';
  const u = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return (i ? n.toFixed(1) : n) + ' ' + u[i];
}
function uptime(s) {
  const d = Math.floor(s / 86400), hh = Math.floor(s % 86400 / 3600), m = Math.floor(s % 3600 / 60);
  return d ? `${d} d ${hh} h` : hh ? `${hh} h ${m} min` : `${m} min ${s % 60} s`;
}
const num = (n) => (n === null || n === undefined) ? '–' : Number(n).toLocaleString();

const DOWN = ['starting', 'connecting', 'linking', 'unlinked', 'rejected', 'disconnected', 'sent', 'unavailable', 'error', 'unreachable', 'no ambe'];
function isUp(state) { const s = (state || '').toLowerCase(); return !!s && !DOWN.some((d) => s.includes(d)); }
function stateBadge(state, enabled) {
  if (enabled === false) return h('span', { class: 'badge' }, 'disabled');
  return h('span', { class: 'badge ' + (isUp(state) ? 'ok' : (state || '').startsWith('unavailable') ? 'bad' : 'warn') }, state || 'unknown');
}
const KIND_LABEL = { loop: 'loop', codec: 'codec', member: 'bridge', security: 'security', state: 'state', restart: 'restart' };
function warnBadge(kind) { return h('span', { class: 'badge ' + (kind === 'security' || kind === 'loop' || kind === 'codec' ? 'bad' : 'warn') }, KIND_LABEL[kind] || kind); }

function protoBadge(p) { return h('span', { class: 'badge info' }, p === 'dstar' ? 'D-STAR' : p.toUpperCase()); }
function who(hd, side) {
  const cs = hd[side + '_callsign'];
  if (cs) return cs;
  const id = hd[side];
  return id ? String(id) : '';
}
function where(hd) {
  if (hd.protocol === 'dmr') return 'TS' + hd.slot;
  return hd.module ? 'module ' + hd.module : '';
}

// ---------- tables ----------
function table(cols, rows, empty) {
  const tb = h('tbody');
  if (!rows.length) tb.append(h('tr', {}, h('td', { class: 'empty', colspan: cols.length }, empty || 'Nothing yet.')));
  for (const r of rows) {
    // Column names on each cell, for tables that stack into cards on phones (.stack).
    [...r.children].forEach((td, i) => { if (cols[i] && td.tagName === 'TD') td.dataset.label = cols[i].replace(/#$/, ''); });
    tb.append(r);
  }
  return h('table', {}, h('thead', {}, h('tr', {}, cols.map((c) => h('th', { class: c.endsWith('#') ? 'num' : '' }, c.replace(/#$/, ''))))), tb);
}
/// How strongly the caller's repeater or hotspot received them, where it measures that.
function signal(hd) {
  return typeof hd.rssi_dbm === 'number' ? h('span', { class: 'rssi', title: 'Signal at the repeater or hotspot (closer to 0 is stronger)' }, `${hd.rssi_dbm} dBm`.replace('-', '−')) : null;
}
function heardRows(list, live) {
  return list.map((hd) => h('tr', {},
    h('td', { class: 'nowrap' }, clock(hd.time_unix_ms)),
    h('td', {}, protoBadge(hd.protocol)),
    h('td', {}, hd.system),
    h('td', { class: 'mono' }, who(hd, 'src')),
    h('td', { class: 'mono' }, who(hd, 'dst')),
    h('td', { class: 'nowrap' }, where(hd)),
    h('td', { class: 'num nowrap' }, signal(hd)),
    h('td', { class: 'num nowrap' + (hd.duration_ms === null ? ' live-call' : '') }, hd.duration_ms === null ? (live ? dur(Date.now() - hd.time_unix_ms) : 'on air') : dur(hd.duration_ms))));
}
const HEARD_COLS = ['Time', 'Mode', 'System', 'From', 'To', 'Where', 'Signal#', 'Length#'];
const activeCalls = () => S.heard.filter((x) => x.duration_ms === null && Date.now() - x.time_unix_ms < 600000);

// ---------- live data ----------
async function loadCore() {
  const [sys, heard] = await Promise.all([get('/systems'), get('/lastheard')]);
  S.systems = sys; S.heard = heard;
}
async function loadTopology() { S.topology = await get('/topology'); }
async function loadWarnings() { S.warnings = await get('/warnings'); }
async function loadHost() {
  const hst = await get('/host');
  S.hostPrev = S.host; S.host = hst;
  S.host._t = Date.now();
  if (hst.cpu_percent !== undefined) { S.cpuHist.push(hst.cpu_percent); if (S.cpuHist.length > 120) S.cpuHist.shift(); }
}

function connect() {
  if (S.ws) return;
  const url = (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/api/v1/events';
  const ws = new WebSocket(url);
  S.ws = ws; S.wsAt = Date.now();
  ws.onopen = () => { if (S.ws !== ws) return; S.wsAt = Date.now(); const back = S.wsRetry > 1000 || S.wsDropped; S.wsUp = true; S.wsRetry = 1000; S.wsDropped = false; $('conn').className = 'dot live'; $('conn').title = 'live updates on'; if (back) checkSession(); catchUp(); };
  ws.onclose = () => {
    if (S.ws !== ws) return;
    S.ws = null; S.wsUp = false; S.wsDropped = true;
    $('conn').className = 'dot down'; $('conn').title = 'live updates off: reconnecting';
    if (S.me) setTimeout(connect, S.wsRetry);
    S.wsRetry = Math.min(S.wsRetry * 2, 30000);
  };
  ws.onmessage = (m) => {
    if (S.ws !== ws) return;
    S.wsAt = Date.now();
    let e;
    try { e = JSON.parse(m.data); } catch (_) { return; }
    switch (e.kind) {
      case 'call_start': S.heard.unshift(e.data); if (S.heard.length > 200) S.heard.pop(); refresh(); break;
      case 'call_end': {
        const x = S.heard.find((c) => c.stream_id === e.data.stream_id && c.system === e.data.system && c.protocol === e.data.protocol);
        if (x) Object.assign(x, e.data); else S.heard.unshift(e.data);
        refresh(); break;
      }
      case 'call_signal': {
        const x = S.heard.find((c) => c.stream_id === e.data.stream_id && c.system === e.data.system && c.protocol === e.data.protocol);
        if (x) { x.rssi_dbm = e.data.rssi_dbm; refresh(); }
        break;
      }
      case 'systems': S.systems = e.data; refresh(); break;
      case 'log': S.logs.push(e.data); if (S.logs.length > 2000) S.logs.shift(); S.logSeq = e.data.seq; if (S.page && S.page.onLog) S.page.onLog(e.data); break;
      case 'config': Promise.all(guest() ? [loadTopology(), loadCore()] : [loadTopology(), loadWarnings(), loadCore()]).then(refresh).catch(() => {}); break;
      case 'audit': if (S.page && S.page.onAudit) S.page.onAudit(e.data); break;
      case 'lagged': loadCore().then(refresh).catch(() => {}); break;
      default: break;
    }
  };
}
/// The calls and states as they are now: whatever came while there was no connection.
function catchUp() { return loadCore().then(refresh).catch(() => {}); }
/// A connection can die without the browser saying so (a phone or laptop that slept, a changed
/// network). The server is seldom silent for long, so silence means starting over.
function reconnectIfSilent(ms) {
  if (!S.me || !S.ws || Date.now() - S.wsAt < ms) return;
  const old = S.ws;
  S.ws = null; S.wsUp = false; S.wsDropped = true; S.wsRetry = 1000;
  old.close();
  connect();
}
setInterval(() => {
  if (!S.me || document.hidden) return;
  reconnectIfSilent(30000);
  // Without live updates (reconnecting, or a network that blocks them), ask.
  if (!S.wsUp) catchUp();
}, 5000);
function awake() {
  if (!S.me || document.hidden) return;
  if (!S.ws) { S.wsRetry = 1000; connect(); }
  reconnectIfSilent(5000);
}
document.addEventListener('visibilitychange', awake);
window.addEventListener('pageshow', awake);
window.addEventListener('online', awake);
function refresh() { if (S.page && S.page.update) S.page.update(); }
// ----- MCP guide: for anyone, what the MCP server is and how to use it -----
function pageMcpGuide(main) {
  const url = location.origin + '/mcp';
  const copy = (text) => h('button', { class: 'small', onclick: () => navigator.clipboard && navigator.clipboard.writeText(text).then(() => toast('Copied', 'ok')) }, 'Copy');
  const code = (text) => h('div', { class: 'mcpcode' }, h('pre', {}, text), copy(text));
  const section = (title, ...kids) => h('section', { class: 'panel guide' }, h('h2', {}, title), kids);
  const p = (...k) => h('p', {}, k);
  // Asks the MCP server itself, as any app would.
  async function call(name, args) {
    const r = await fetch('/mcp', { method: 'POST', credentials: 'omit', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }) });
    const v = await r.json();
    if (!r.ok) throw new Error(r.status === 404 ? 'The MCP server is switched off just now.' : r.status === 401 ? 'Looking things up here needs an access token.' : v.error);
    if (v.error) throw new Error(v.error.message);
    if (v.result.isError) throw new Error(v.result.content[0].text);
    return v.result.structuredContent;
  }
  const state = h('p', { class: 'muted' });
  call('server_info', {}).then((i) => { state.textContent = `It is on now, with ${i.talkgroups} talkgroups and ${i.reflectors} reflectors to look up.`; }).catch((e) => { state.textContent = e.message; });
  const q = h('input', { placeholder: 'Talkgroup name or number', size: 26, 'aria-label': 'Talkgroup name or number' });
  const out = h('div');
  const tryIt = async (e) => {
    e.preventDefault();
    try {
      const r = await call('find_talkgroups', { query: q.value.trim(), limit: 8 });
      const rows = r.talkgroups.flatMap((t) => t.dmr.filter((l) => l.for_radios).map((l) => h('tr', {}, h('td', {}, h('strong', {}, t.name)), h('td', { class: 'num' }, l.tg), h('td', {}, l.system), h('td', {}, 'Slot ' + l.slot), h('td', {}, l.how))));
      replace(out, h('div', { class: 'scroll' }, table(['Name', 'Talkgroup#', 'System', 'Slot', 'How it works'], rows, 'No talkgroup matches.')), r.found > r.talkgroups.length ? h('p', { class: 'muted' }, `Showing ${r.talkgroups.length} of ${r.found}.`) : null);
    } catch (er) { replace(out, h('div', { class: 'msg bad' }, er.message)); }
  };
  add(main,
    section('What this is',
      p('This server has an MCP server: an address that apps can use to look things up here for you. MCP (Model Context Protocol) is a common way for apps to use outside services. Connect one that supports it, then ask in plain words, for example:'),
      h('ul', {}, h('li', {}, '“Which talkgroups link to TGIF, and how do I turn them on?”'), h('li', {}, '“What do I program in my radio for talkgroup 2021?”'), h('li', {}, '“Which reflectors are running, and what are they linked to?”'), h('li', {}, '“Who is connected right now?”')),
      p('Looking things up is free to use and changes nothing. Passwords and network addresses are never given out.'), state),
    section('Try it', p('This asks the MCP server the same way an app does.'), h('form', { class: 'row', onsubmit: tryIt }, q, h('button', { class: 'primary', type: 'submit' }, 'Look up')), out),
    section('Connect an app',
      h('ol', {}, h('li', {}, 'In the app, find where MCP servers, connectors or integrations are added.'), h('li', {}, 'Add a remote (HTTP) server with this address:', code(url)), h('li', {}, 'Leave sign-in empty. No account is needed to look things up.')),
      p('For an app set up with a file, this is the usual form (some name the parts a little differently):'),
      code(JSON.stringify({ mcpServers: { openlink: { type: 'http', url } } }, null, 2))),
    section('What it can look up',
      table(['Ask about', 'You get'], [
        ['Talkgroups', 'Name, number, system and slot, whether it is always on or keyed up, how to turn it off, and what it links to'],
        ['Radio programming', 'Contacts, receive group list and a channel for each talkgroup. Frequency and colour code come from your own repeater or hotspot'],
        ['Reflectors', 'M17, YSF, NXDN, P25 and D-STAR: modules or talkgroup, port, and stations connected'],
        ['Connected stations', 'Callsign and DMR ID of the repeaters and hotspots on the DMR masters, and the stations on the reflectors'],
        ['Systems and bridges', 'What is linked to what, and whether it is working'],
      ].map(([a, b]) => h('tr', {}, h('td', {}, h('strong', {}, a)), h('td', {}, b))))),
    section('Making changes',
      p('Changes need an access token from the administrator of this server. With one, an app can add talkgroups, bridges, reflectors, D-STAR links, AllStar and EchoLink nodes and other links, and change the ones marked editable. Everything else stays read-only.'),
      h('ul', {},
        h('li', {}, 'Send the token as a header: ', h('code', {}, 'Authorization: Bearer YOUR-TOKEN')),
        h('li', {}, 'If the app only takes an address, use ', h('code', {}, url + '/YOUR-TOKEN')),
        h('li', {}, 'Keep the token private, like a password. The administrator can cancel it at any time.'),
        h('li', {}, 'Changes take effect at once on the live server. Each is checked and logged, and the settings are backed up first.')),
      can('admin') ? p('You are an administrator: ', h('a', { href: '#/mcp' }, 'open the MCP settings'), ' to switch editing on, make tokens and choose what is editable.') : null));
  return {};
}

// ----- MCP server: who may look, who may change, and what -----
const MCP_KINDS = { bridge: 'Talkgroups', cross_bridge: 'Cross-mode bridges', m17_bridge: 'M17 bridges', ysf_bridge: 'YSF bridges', dstar_bridge: 'D-STAR bridges', nxdn_bridge: 'NXDN bridges', p25_bridge: 'P25 bridges', analog_bridge: 'Analog bridges', system: 'Reflectors, links and nodes' };
function pageMcp(main) {
  const top = h('div'), items = h('div'), tokens = h('div');
  const url = location.origin + '/mcp';
  let data = null, filter = '';
  add(main, h('section', { class: 'panel' }, h('h2', {}, 'MCP server', h('span', { class: 'muted' }, 'Lets apps that speak the Model Context Protocol look up talkgroups and radio settings, and make changes you allow.')), top),
    h('section', { class: 'panel' }, h('h2', {}, 'Access tokens', h('span', { class: 'muted' }, 'Needed to change anything. A token opens nothing but the MCP server.')), tokens),
    h('section', { class: 'panel' }, h('h2', {}, 'Editable', h('span', { class: 'muted' }, 'Anything not ticked is read-only. What is added through the MCP server is ticked for you.')), items));
  async function load(shown) {
    try { data = await get('/mcp'); } catch (e) { fail(e); return; }
    drawTop(); drawTokens(shown); drawItems();
  }
  async function send(body, done) {
    try { await api('PUT', '/api/v1/mcp', body); toast(done, 'ok'); } catch (e) { fail(e); }
    await load();
  }
  const sw = (label, key, about) => h('label', { class: 'mcpswitch' },
    h('input', { type: 'checkbox', checked: data[key] ? 'checked' : null, onchange: (e) => send({ [key]: e.target.checked }, `${label}: ${e.target.checked ? 'on' : 'off'}`) }),
    h('span', {}, h('strong', {}, label), h('span', { class: 'muted small' }, ' ' + about)));
  function drawTop() {
    replace(top,
      sw('MCP server', 'enabled', data.public ? 'Anyone may look up talkgroups, bridges, reflectors and radio settings; addresses and passwords are never shown.' : 'A token is needed to look, as the public dashboard is off.'),
      sw('Allow MCP editing', 'editing', 'Holders of an access token may add things, and change what is ticked below.'),
      h('div', { class: 'row' }, h('span', { class: 'muted' }, 'Address: '), h('code', {}, url), copy(url), h('a', { href: '#/mcp-guide' }, 'How to use it')));
  }
  const copy = (text) => h('button', { class: 'small', onclick: () => navigator.clipboard && navigator.clipboard.writeText(text).then(() => toast('Copied', 'ok')) }, 'Copy');
  function drawTokens(shown) {
    const name = h('input', { placeholder: 'who it is for', maxlength: 64, autocomplete: 'off' });
    const msg = h('div');
    replace(tokens,
      shown ? h('div', { class: 'msg warn' }, h('strong', {}, `Token for ${shown.name}. Copy it now, it is not shown again.`),
        h('div', { class: 'mcptoken' }, 'Token: ', h('code', {}, shown.token), ' ', copy(shown.token)),
        h('div', { class: 'mcptoken' }, 'For an app that only takes an address: ', h('code', {}, `${url}/${shown.token}`), ' ', copy(`${url}/${shown.token}`)),
        h('div', { class: 'small' }, 'Treat both like a password: whoever has one can make the changes you allow below.')) : null,
      table(['For', 'Created', ''], data.tokens.map((t) => h('tr', {}, h('td', {}, h('strong', {}, t.name)), h('td', {}, t.created_unix ? dateTime(t.created_unix * 1000) : ''),
        h('td', {}, h('button', { class: 'small danger', onclick: async () => { if (!confirm(`Cancel the token for ${t.name}? It stops working at once.`)) return; try { await api('DELETE', '/api/v1/tokens/' + encodeURIComponent(t.name)); } catch (e) { fail(e); } load(); } }, 'Cancel token')))), 'No tokens: nobody can make changes.'),
      h('form', { class: 'row', onsubmit: async (e) => { e.preventDefault(); try { load(await api('POST', '/api/v1/mcp/tokens', { name: name.value.trim() })); } catch (er) { replace(msg, h('div', { class: 'msg bad' }, er.message)); } } },
        name, h('button', { class: 'primary', type: 'submit' }, 'Create token')), msg);
  }
  function drawItems() {
    const list = h('div');
    const shown = () => data.items.filter((i) => !filter || i.name.toLowerCase().includes(filter) || (i.detail || '').toLowerCase().includes(filter));
    const all = (on) => {
      const change = shown().filter((i) => i.editable !== on);
      if (!change.length) return;
      if (on && !confirm(`Make ${change.length} item${change.length === 1 ? '' : 's'} editable through the MCP server?`)) return;
      send({ marks: Object.fromEntries(change.map((i) => [i.id, on])) }, `${change.length} ${on ? 'editable' : 'read-only'}`);
    };
    const box = (i) => h('label', {}, h('input', { type: 'checkbox', checked: i.editable ? 'checked' : null, onchange: async (e) => {
      const on = e.target.checked;
      e.target.disabled = true;
      try { await api('PUT', '/api/v1/mcp', { marks: { [i.id]: on } }); i.editable = on; } catch (er) { fail(er); e.target.checked = !on; }
      e.target.disabled = false;
    } }), ' ', i.name, i.detail ? h('span', { class: 'muted small' }, ` (${i.detail})`) : null);
    const draw = () => {
      const s = shown();
      replace(list, Object.keys(MCP_KINDS).map((k) => {
        const mine = s.filter((i) => i.kind === k).sort((a, b) => a.name.localeCompare(b.name));
        return mine.length ? [h('h3', {}, MCP_KINDS[k]), h('div', { class: 'checks mcpitems' }, mine.map(box))] : null;
      }), s.length ? null : h('p', { class: 'muted' }, 'No match.'));
    };
    replace(items, h('div', { class: 'row' }, h('input', { placeholder: 'Find by name or number', size: 26, value: filter, oninput: (e) => { filter = e.target.value.toLowerCase(); draw(); } }), h('span', { class: 'spacer' }),
      h('button', { class: 'small', onclick: () => all(true) }, 'Tick all shown'), h('button', { class: 'small', onclick: () => all(false) }, 'Untick all shown')), list,
      h('p', { class: 'muted small' }, 'A talkgroup includes the bridge that joins it to other modes. DMR masters, other network logins, users and server settings are only changed on this site.'));
    draw();
  }
  load();
  return {};
}

// ---------- pages ----------
// [path, label, role, page, shown on the public dashboard]
// Rename a system (and every bridge that names it); `act` runs it and reloads the page.
function renameButton(name, what, act) {
  if (!can('admin')) return null;
  return h('button', { class: 'ghost small', title: `Rename ${name}`, onclick: () => {
    const n = (prompt(`New name for ${what} ${name} (letters, digits, - and _).\nIt restarts under the new name: its links drop and reconnect.`, name) || '').trim();
    if (n && n !== name) act(() => api('POST', `/api/v1/systems/${encodeURIComponent(name)}/rename`, { name: n }), `${name} renamed to ${n}`);
  } }, 'Rename');
}

const PAGES = [
  ['', 'Dashboard', 'readonly', pageDashboard, true],
  ['systems', 'Systems', 'readonly', pageSystems, true],
  ['routing', 'Routing', 'readonly', pageRouting, true],
  ['weather', 'Weather', 'readonly', pageWeather, true],
  ['announcements', 'Announcements', 'readonly', pageAnnouncements],
  ['talkgroups', 'Talkgroups', 'readonly', pageTalkgroups],
  ['dstar', 'D-STAR', 'readonly', pageDstar],
  ['reflectors', 'Reflectors', 'readonly', pageReflectors, true],
  ['allstar', 'AllStar', 'readonly', pageAllstar],
  ['echolink', 'EchoLink', 'readonly', pageEcholink],
  ['openbridge', 'OpenBridge', 'readonly', pageOpenbridge],
  ['ipsc', 'IPSC', 'readonly', pageIpsc],
  ['codecs', 'Codecs', 'readonly', pageCodecs],
  ['host', 'Host', 'readonly', pageHost],
  ['logs', 'Logs', 'readonly', pageLogs],
  ['config', 'Config', 'admin', pageConfig],
  ['users', 'Users', 'readonly', pageUsers],
  ['mcp', 'MCP', 'admin', pageMcp],
  ['mcp-guide', 'MCP guide', 'readonly', pageMcpGuide, true],
  ['audit', 'Audit', 'admin', pageAudit],
  ['keys', 'Keys', 'admin', pageKeys],
];

// The top bar: a page by itself, or [menu, its pages]. A page in no menu is shown by itself at the end.
const MENU = [
  '', 'routing',
  ['Networks', ['systems', 'allstar', 'echolink', 'dstar', 'reflectors', 'openbridge', 'ipsc']],
  ['Services', ['talkgroups', 'announcements', 'weather']],
  ['Admin', ['host', 'codecs', 'logs', 'config', 'users', 'mcp', 'audit', 'keys']],
  'mcp-guide', // At the right end of the bar (app.css).
];

const canSee = (p) => (guest() ? !!p[4] : can(p[2]));

function nav() {
  const cur = location.hash.replace(/^#\/?/, '').split('?')[0];
  const pages = PAGES.filter(canSee);
  const link = ([path, label]) => h('a', { href: '#/' + path, class: cur === path ? 'on' : '', 'aria-current': cur === path ? 'page' : null, onclick: () => closeMenus() }, label);
  const placed = new Set(MENU.flatMap((m) => (Array.isArray(m) ? m[1] : [m])));
  replace($('nav'), [...MENU, ...pages.map((p) => p[0]).filter((p) => !placed.has(p))].map((m) => {
    if (!Array.isArray(m)) { const p = pages.find((x) => x[0] === m); return p ? link(p) : null; }
    const inside = m[1].map((path) => pages.find((x) => x[0] === path)).filter(Boolean);
    if (guest() || inside.length < 2) return inside.map(link);
    const here = inside.find((p) => p[0] === cur);
    const btn = h('button', { type: 'button', class: 'menu-btn' + (here ? ' on' : ''), 'aria-expanded': 'false', onclick: () => {
      const open = btn.getAttribute('aria-expanded') === 'true';
      closeMenus();
      if (!open) { btn.setAttribute('aria-expanded', 'true'); list.hidden = false; }
    } }, m[0], here ? h('span', { class: 'menu-here' }, here[1]) : null, h('span', { class: 'caret', 'aria-hidden': 'true' }));
    const list = h('div', { class: 'menu-list' }, inside.map(link));
    list.hidden = true;
    return h('div', { class: 'menu' }, btn, list);
  }));
}
/// Close the top bar's menus; returns the button of the one that was open.
function closeMenus() {
  const btn = $('nav').querySelector('.menu-btn[aria-expanded="true"]');
  if (btn) { btn.setAttribute('aria-expanded', 'false'); btn.nextElementSibling.hidden = true; }
  return btn;
}
document.addEventListener('click', (e) => { if (!e.target.closest('.menu')) closeMenus(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') { const b = closeMenus(); if (b) b.focus(); } });

function route() {
  if (!S.me) return;
  const cur = location.hash.replace(/^#\/?/, '').split('?')[0];
  if (cur === 'login' && guest()) {
    if (S.page && S.page.leave) S.page.leave();
    S.page = {};
    loginView();
    document.title = 'Log in · OpenLink Universal';
    return;
  }
  const p = PAGES.find((x) => x[0] === cur) || PAGES[0];
  nav();
  if (!canSee(p)) { location.hash = '#/'; return; }
  const main = clear($('main'));
  if (S.page && S.page.leave) S.page.leave();
  S.page = p[3](main) || {};
  document.title = p[1] + ' · OpenLink Universal';
}

function tile(k, v, s) { return h('div', { class: 'tile' }, h('div', { class: 'k' }, k), h('div', { class: 'v' }, v), s ? h('div', { class: 's' }, s) : null); }

// ---------- dashboard: friendly names and merged calls ----------
const MODE_LABEL = {
  master: 'DMR master', peer: 'DMR link', openbridge: 'DMR OpenBridge', 'ipsc-peer': 'DMR IPSC link', 'ipsc-master': 'DMR IPSC master', echo: 'Echo test', weather: 'Weather alerts',
  'dextra-client': 'D-STAR link', 'dcs-client': 'D-STAR link', 'dplus-client': 'D-STAR link',
  'm17-reflector': 'M17 reflector', 'm17-client': 'M17 link', 'ysf-reflector': 'YSF reflector', 'ysf-client': 'YSF link',
  'nxdn-reflector': 'NXDN reflector', 'nxdn-client': 'NXDN link', 'p25-reflector': 'P25 reflector', 'p25-client': 'P25 link',
  usrp: 'Analog (USRP)', iax2: 'AllStar / IAX2', transcoder: 'Mode bridge',
};
function modeLabel(m) { return MODE_LABEL[m] || (m || '').replace(/-/g, ' '); }

/// Talkgroup number -> bridge name, from the live bridge rules.
function tgNames() {
  const m = {};
  for (const b of S.bridges || []) for (const r of b.rules || []) if (!(r.tgid in m)) m[r.tgid] = b.name;
  return m;
}
function tgText(tg) {
  const n = tgNames()[tg];
  return n ? `TG ${tg} · ${n}` : `TG ${tg}`;
}
const isLeg = (x) => (x.system || '').startsWith('xc:');
/// What a cross bridge's transcoder (system "xc:NAME") links to, in words: "XRF020 D (D-STAR)".
function crossLabel(sys) {
  const name = (sys || '').replace(/^xc:/, '');
  const b = ((S.topology && S.topology.bridges) || []).find((x) => x.kind === 'cross_bridge' && x.name === name);
  if (!b) return name;
  const fam = (n) => { const t = ((S.topology && S.topology.systems) || []).find((x) => x.name === n); return t ? t.family : ''; };
  return b.members.filter((m) => !m.startsWith('bridge:')).map((m) => {
    const [n, room] = m.split(':');
    const f = fam(n);
    return `${n}${room ? ' ' + room : ''}${f ? ' (' + (f === 'dstar' ? 'D-STAR' : f.toUpperCase()) + ')' : ''}`;
  }).join(', ');
}
/// Calls without the transcoder's own legs; each original call learns where it was bridged to.
function mergedCalls(list) {
  const legs = list.filter(isLeg);
  return list.filter((x) => !isLeg(x)).map((x) => {
    const to = legs.filter((l) => Math.abs(l.time_unix_ms - x.time_unix_ms) < 2500 && l.protocol !== x.protocol)
      .map((l) => l.protocol === 'dmr' ? `DMR ${tgText(l.dst)}` : crossLabel(l.system));
    return Object.assign({}, x, { bridged: [...new Set(to)] });
  });
}
function callWhere(x) {
  if (x.protocol === 'dmr') return `${tgText(x.dst)} · TS${x.slot}`;
  if (x.protocol === 'dstar') return `${x.system}${x.module ? ' module ' + x.module : ''}`;
  return x.system;
}
function liveCalls() { return mergedCalls(activeCalls()); }

function pageDashboard(main) {
  const hero = h('section', { class: 'hero' });
  const net = h('div', { class: 'netgrid' });
  const tgs = h('div');
  const recent = h('div');
  const foot = h('div', { class: 'tiles small' });
  const warns = h('div');
  add(main,
    hero,
    h('h3', {}, 'Network'), net,
    h('div', { class: 'grid g2' },
      h('section', { class: 'panel' }, h('h2', {}, 'Recent activity'), recent),
      h('section', { class: 'panel' }, h('h2', {}, 'Talkgroups', h('a', { href: '#/routing' }, 'routing')), tgs)),
    warns,
    h('h3', {}, 'Server'), foot);

  function heroView() {
    const live = liveCalls();
    if (live.length) {
      return live.map((x) => h('div', { class: 'talker' },
        h('div', { class: 'onair' }, 'ON AIR'),
        h('div', { class: 'who-big' }, who(x, 'src') || 'unknown', x.src_name ? h('span', { class: 'fname' }, ' ' + x.src_name) : null),
        h('div', { class: 'what' }, protoBadge(x.protocol), ' ', callWhere(x), ' · via ', x.system, signal(x) ? [' · ', signal(x)] : null),
        x.bridged.length ? h('div', { class: 'what muted' }, '→ also on ', x.bridged.join(', ')) : null,
        h('div', { class: 'timer' }, dur(Date.now() - x.time_unix_ms))));
    }
    const last = mergedCalls(S.heard)[0];
    return [h('div', { class: 'talker idle' },
      h('div', { class: 'who-big quiet' }, 'Nobody is talking'),
      last ? h('div', { class: 'what muted' }, 'Last heard: ', h('strong', {}, who(last, 'src')), last.src_name ? ` (${last.src_name})` : '', ` on ${callWhere(last)}, ${ago(last.time_unix_ms)}`) : h('div', { class: 'what muted' }, 'Nobody heard since the server started.'))];
  }

  function netView() {
    const topo = (S.topology && S.topology.systems) || [];
    const names = topo.length ? topo.map((t) => t.name) : Object.keys(S.systems);
    return names.map((n) => {
      const s = S.systems[n] || {};
      const t = topo.find((x) => x.name === n) || {};
      const enabled = t.enabled !== false;
      const up = enabled && isUp(s.state || t.state);
      const peers = (s.peers || []).filter((p) => p.state === 'connected' || !p.state);
      let line = s.state || t.state || '';
      if ((s.mode || t.mode) === 'master') line = peers.length ? `${peers.length} hotspot${peers.length === 1 ? '' : 's'} connected` : 'waiting for hotspots';
      if ((s.mode || t.mode) === 'echo') line = 'key up TG 9999 to hear yourself';
      return h('div', { class: 'card ' + (enabled ? (up ? 'up' : 'down') : 'off') },
        h('div', { class: 'card-top' }, h('span', { class: 'dot ' + (up ? 'live' : enabled ? 'down' : '') }), h('strong', {}, n)),
        h('div', { class: 'muted small' }, modeLabel(s.mode || t.mode)),
        h('div', {}, enabled ? line : 'disabled'),
        peers.length ? h('div', { class: 'chips' }, peers.map((p) => h('span', { class: 'chip' }, p.callsign || p.peer_id))) : null);
    });
  }

  function tgView() {
    const bs = (S.bridges || []).filter((b) => (b.rules || []).length);
    if (!bs.length) return h('p', { class: 'muted' }, 'No talkgroup bridges.');
    const live = (b) => (b.rules || []).filter((r) => r.active).length;
    bs.sort((a, b) => live(b) - live(a) || a.name.localeCompare(b.name));
    return h('div', { class: 'scroll tglist' }, bs.map((b) => {
      const tg = b.rules[0].tgid;
      return h('div', { class: 'tgrow' },
        h('div', {}, h('strong', {}, b.name), ' ', h('span', { class: 'muted' }, 'TG ' + tg)),
        h('div', { class: 'chips' }, b.rules.map((r) => h('span', { class: 'chip ' + (r.active ? 'on' : 'off'), title: r.active ? 'carrying this talkgroup now' : `off until someone keys TG ${(r.on || []).join(', ') || tg}` },
          r.system.startsWith('xc:') ? `↔ ${crossLabel(r.system)}` : `${r.system} TS${r.ts}`))));
    }));
  }

  function recentView() {
    const list = mergedCalls(S.heard).slice(0, 40);
    if (!list.length) return h('p', { class: 'muted' }, 'No calls heard since the server started.');
    return h('div', { class: 'scroll' }, h('table', {}, h('tbody', {}, list.map((x) => h('tr', {},
      h('td', { class: 'nowrap muted', title: dateTime(x.time_unix_ms) }, ago(x.time_unix_ms)),
      h('td', {}, h('strong', { class: 'mono' }, who(x, 'src')), x.src_name ? h('span', { class: 'muted' }, ' ' + x.src_name) : null, h('div', { class: 'muted small' }, protoBadge(x.protocol), ' ', callWhere(x), signal(x) ? [' · ', signal(x)] : null, x.bridged.length ? h('span', { class: 'via' }, ' → ' + x.bridged.join(', ')) : '')),
      h('td', { class: 'num nowrap' }, x.duration_ms === null ? h('span', { class: 'badge ok' }, 'on air') : dur(x.duration_ms)))))));
  }

  function update() {
    replace(hero, heroView());
    replace(net, netView());
    replace(tgs, tgView());
    replace(recent, recentView());
    const hst = S.host || {};
    const names = Object.keys(S.systems);
    const up = names.filter((n) => isUp(S.systems[n].state)).length;
    const hour = mergedCalls(S.heard).filter((x) => Date.now() - x.time_unix_ms < 3600000).length;
    replace(foot,
      tile('Systems up', `${up} / ${names.length}`),
      tile('Calls, last hour', String(hour)),
      guest() ? null : tile('CPU', hst.cpu_percent !== undefined ? hst.cpu_percent.toFixed(1) + ' %' : '–'),
      guest() ? null : tile('Memory', bytes(hst.rss_bytes)),
      guest() ? null : tile('Running for', hst.uptime_secs !== undefined ? uptime(hst.uptime_secs) : '–'));
    replace(warns, S.warnings.length ? h('section', { class: 'panel warnpanel' }, h('h2', {}, `Needs attention (${S.warnings.length})`),
      h('ul', { class: 'plain' }, S.warnings.map((w) => h('li', {}, warnBadge(w.kind), ' ', w.message)))) : null);
  }
  const loadBridges = async () => { S.bridges = await get('/bridges'); };
  const poll = () => Promise.all(guest() ? [loadBridges(), loadTopology()] : [loadHost(), loadWarnings(), loadBridges(), loadTopology()]).then(update).catch(() => {});
  poll();
  const timer = setInterval(poll, 5000);
  const tick = setInterval(() => { replace(hero, heroView()); }, 1000);
  update();
  return { update, leave() { clearInterval(timer); clearInterval(tick); } };
}

// Blank for a guest (the server leaves addresses out), so not worth a column.
const HIDDEN = ['address', 'addr', 'peer', 'listen', 'remote_addr', 'local', 'remote_host'];
function clientsTable(c) {
  if (!Array.isArray(c) || !c.length) return h('p', { class: 'muted' }, 'No linked clients.');
  const keys = [...new Set(c.flatMap((x) => Object.keys(x)))].filter((k) => typeof c[0][k] !== 'object' || c[0][k] === null).filter((k) => !guest() || !HIDDEN.includes(k)).slice(0, 8);
  return table(keys.map((k) => (k === 'since_unix_ms' ? 'connected' : k)), c.map((x) => h('tr', {}, keys.map((k) => h('td', { class: 'mono' }, x[k] === undefined || x[k] === null ? '' : k === 'since_unix_ms' ? dateTime(x[k]) : String(x[k]))))));
}

function pageSystems(main) {
  const body = h('div');
  const open = new Set();
  add(main, h('section', { class: 'panel' }, h('h2', {}, 'Systems', can('operator') ? h('span', { class: 'muted' }, 'Enabling or disabling a system saves the configuration and starts or stops that system only.') : null), body));
  async function toggle(name, enabled) {
    if (!confirm(`${enabled ? 'Enable' : 'Disable'} ${name}? The configuration is saved; only what changes restarts.`)) return;
    try {
      const r = await api('PUT', `/api/v1/systems/${encodeURIComponent(name)}/enabled`, { enabled });
      toast(`${name} ${enabled ? 'enabled' : 'disabled'}` + (r.warnings && r.warnings.length ? ` (${r.warnings.length} warning(s))` : ''), 'ok');
      await Promise.all([loadCore(), loadTopology(), loadWarnings()]);
      update();
    } catch (e) { fail(e); }
  }
  function update() {
    const topo = (S.topology && S.topology.systems) || [];
    const names = [...new Set([...topo.map((s) => s.name), ...Object.keys(S.systems)])].sort();
    const rows = [];
    for (const n of names) {
      const s = S.systems[n];
      const t = topo.find((x) => x.name === n);
      const enabled = t ? t.enabled : true;
      const peers = s && s.mode !== 'weather' ? Math.max((s.peers || []).length, Array.isArray(s.clients) ? s.clients.length : 0) : 0;
      const listen = s?.listen || t?.listen;
      const tr = h('tr', { class: 'click' },
        h('td', {}, h('span', { class: 'namecell' }, h('button', { class: 'ghost small', title: 'details', onclick: () => { open.has(n) ? open.delete(n) : open.add(n); update(); } }, open.has(n) ? '▾' : '▸'), h('strong', {}, n))),
        h('td', {}, s ? s.mode : (t ? t.family : '')),
        h('td', {}, stateBadge(s ? s.state : (t && t.state), enabled)),
        h('td', { class: 'num' }, s ? String(peers) : ''),
        h('td', { class: 'num' }, s ? num(s.rx_packets) : ''),
        h('td', { class: 'num' }, s ? num(s.tx_packets) : ''),
        h('td', { class: 'num', title: s ? `denied ${s.dropped_denied || 0}, over the packet rate ${s.dropped_rate_limited || 0}, refused by talkgroup, subscriber or slot rules ${s.dropped_filtered || 0}` : '' }, s ? num((s.dropped_denied || 0) + (s.dropped_rate_limited || 0) + (s.dropped_filtered || 0)) : ''),
        h('td', { class: 'num' }, s ? num(s.dropped_malformed) : ''),
        h('td', { class: 'num' }, s ? num(s.dropped_queue_full) : ''),
        guest() ? null : h('td', { class: 'mono' }, listen ? listen + ' UDP' : ''),
        can('operator') ? h('td', {}, t ? h('button', { class: 'small' + (enabled ? ' danger' : ''), onclick: () => toggle(n, !enabled) }, enabled ? 'Disable' : 'Enable') : null) : null);
      rows.push(tr);
      if (open.has(n) && s) {
        let detail;
        if ((s.peers || []).length) {
          detail = table(['Peer ID', 'Callsign', ...(guest() ? [] : ['Address']), 'State', 'Pings#'], s.peers.map((p) => h('tr', {}, h('td', { class: 'mono' }, p.peer_id), h('td', {}, p.callsign), guest() ? null : h('td', { class: 'mono' }, p.address), h('td', {}, p.state), h('td', { class: 'num' }, num(p.pings_received)))));
        } else if (s.mode === 'weather' && Array.isArray(s.clients)) {
          detail = table(['Area', 'TG', 'TS', 'Alerts in effect'], s.clients.map((a) => h('tr', {},
            h('td', {}, a.area), h('td', { class: 'num' }, String(a.tg)), h('td', { class: 'num' }, String(a.ts)),
            h('td', {}, (a.alerts || []).length ? a.alerts.map((x) => `${x.event} (${x.severity}${x.until ? ', until ' + new Date(x.until).toLocaleString() : ''})`).join('; ') : 'none'))));
        } else if (s.mode === 'transcoder' && s.clients && typeof s.clients === 'object') {
          detail = table(Object.keys(s.clients), [h('tr', {}, Object.values(s.clients).map((v) => h('td', { class: 'mono' }, typeof v === 'object' ? JSON.stringify(v) : String(v))))]);
        } else detail = clientsTable(s.clients);
        rows.push(h('tr', { class: 'detail' }, h('td', { colspan: 10 }, detail)));
      }
    }
    replace(body, h('div', { class: 'scroll stack' }, table(['System', 'Mode', 'State', 'Peers#', 'Rx#', 'Tx#', 'Blocked#', 'Malformed#', 'Queue drops#', ...(guest() ? [] : ['Listen']), ...(can('operator') ? [''] : [])], rows, 'No systems configured.')));
  }
  loadTopology().then(update).catch(fail);
  update();
  return { update };
}

// ----- talkgroups -----
// Each talkgroup: the DMR systems carrying it (and on which slot), and any other modes joined
// to it (D-STAR modules, AllStar nodes, YSF, M17 ...). Behind it: a [[bridge]] and its cross bridge.
const FAMILY_NAMES = { dstar: 'D-STAR', analog: 'AllStar / analog', ysf: 'YSF', m17: 'M17', nxdn: 'NXDN', p25: 'P25' };
function pageTalkgroups(main) {
  const box = h('div');
  const form = h('div');
  add(main, form, box);
  let data = null;
  let filter = '';
  async function load() {
    try { data = await get('/talkgroups'); } catch (e) { fail(e); return; }
    draw();
  }
  const famOf = (m) => { const c = data.choices.find((x) => x.member === m); return c ? FAMILY_NAMES[c.family] || c.family : ''; };
  function draw() {
    const search = h('input', { placeholder: 'Find a talkgroup (name or number)', size: 30, value: filter, oninput: (e) => { filter = e.target.value.toLowerCase(); list(); } });
    const listBox = h('div', { class: 'tgcards' });
    function list() {
      const shown = data.talkgroups.filter((t) => !filter || t.name.toLowerCase().includes(filter) || String(t.tg).includes(filter));
      shown.sort((a, b) => (b.others.length - a.others.length) || a.name.localeCompare(b.name));
      replace(listBox, shown.length ? shown.map((t) => h('div', { class: 'card tgcard' },
        h('div', { class: 'card-top' }, h('strong', {}, t.name), h('span', { class: 'muted' }, 'TG ' + t.tg), h('span', { class: 'spacer' }),
          can('admin') ? h('button', { class: 'small', onclick: () => edit(t) }, 'Edit') : null),
        h('div', { class: 'chips' },
          t.dmr.map((r) => h('span', { class: 'chip ' + (r.active ? 'on' : 'off'), title: r.active ? 'carrying it now' : 'off until keyed' }, `DMR ${r.system} TS${r.ts}${r.tgid !== t.tg ? ' TG ' + r.tgid : ''}`)),
          t.others.map((m) => h('span', { class: 'chip on xchip' }, `${famOf(m)} ${m.replace(':', ' ')}`))))) : h('p', { class: 'muted' }, 'No match.'));
    }
    list();
    replace(box, h('section', { class: 'panel' },
      h('h2', {}, 'Talkgroups', h('span', { class: 'muted' }, 'Every mode on a talkgroup in one place. Other modes are transcoded to and from DMR.')),
      h('div', { class: 'row' }, search, h('span', { class: 'spacer' }), can('admin') ? h('button', { class: 'primary', onclick: () => edit(null) }, '+ New talkgroup') : null),
      listBox));
  }
  function edit(t) {
    const isNew = !t;
    const state = t ? { tg: t.tg, dmr: t.dmr.map((r) => ({ system: r.system, ts: r.ts, tgid: r.tgid === t.tg ? null : r.tgid })), others: t.others.slice() } : { tg: '', dmr: [{ system: data.dmr_systems[0], ts: 2, tgid: null }], others: [] };
    const msg = h('div');
    const name = h('input', { value: t ? t.name : '', size: 24, maxlength: 64, placeholder: 'e.g. Club net' });
    const tg = h('input', { type: 'number', min: 1, max: 16777215, value: state.tg, size: 9, placeholder: 'e.g. 31340' });
    const legs = h('div');
    function drawLegs() {
      replace(legs, state.dmr.map((l, i) => h('div', { class: 'row' },
        h('select', { onchange: (e) => { l.system = e.target.value; } }, data.dmr_systems.map((n) => h('option', { value: n, selected: n === l.system ? 'selected' : null }, n))),
        h('select', { onchange: (e) => { l.ts = Number(e.target.value); } }, [1, 2].map((v) => h('option', { value: v, selected: v === l.ts ? 'selected' : null }, 'TS' + v))),
        l.tgid ? h('span', { class: 'muted small' }, `as TG ${l.tgid}`) : null,
        h('button', { class: 'ghost small danger', title: 'remove', onclick: () => { state.dmr.splice(i, 1); drawLegs(); } }, '✕'))),
        h('button', { class: 'small', onclick: () => { state.dmr.push({ system: data.dmr_systems[0], ts: 2, tgid: null }); drawLegs(); } }, '+ DMR system'));
    }
    drawLegs();
    const mine = t && t.cross_bridge;
    const fams = [...new Set(data.choices.map((c) => c.family))];
    const others = h('div', {}, fams.length ? fams.map((f) => h('div', {}, h('div', { class: 'muted small' }, FAMILY_NAMES[f] || f),
      h('div', { class: 'checks' }, data.choices.filter((c) => c.family === f).map((c) => {
        const taken = c.used_by && c.used_by !== mine;
        return h('label', { title: taken ? `in ${c.used_by}; a member joins one bridge` : '' },
          h('input', { type: 'checkbox', value: c.member, checked: state.others.includes(c.member) ? 'checked' : null, disabled: taken ? 'disabled' : null,
            onchange: (e) => { state.others = state.others.filter((x) => x !== c.member); if (e.target.checked) state.others.push(c.member); } }),
          ' ', c.label, taken ? h('span', { class: 'muted small' }, ` (in ${c.used_by})`) : null);
      })))) : h('p', { class: 'muted' }, 'No other modes are set up. Add a D-STAR link on the D-STAR page, or an AllStar/YSF/M17 system on the Config page.'));
    async function save() {
      const n = name.value.trim();
      if (!n) { replace(msg, h('div', { class: 'msg bad' }, 'Give the talkgroup a name.')); return; }
      const body = { tg: Number(tg.value), dmr: state.dmr.map((l) => ({ system: l.system, ts: l.ts, tgid: l.tgid })), others: state.others };
      replace(msg, h('p', { class: 'muted' }, 'Saving…'));
      try {
        if (isNew) await api('POST', '/api/v1/talkgroups', { name: n, ...body });
        else await api('PUT', `/api/v1/talkgroups/${encodeURIComponent(t.name)}`, n === t.name ? body : { ...body, rename_to: n });
        clear(form);
        toast(isNew || n === t.name ? `${n}: saved and applied` : `${t.name} renamed to ${n}: saved and applied`, 'ok');
        await Promise.all([load(), loadTopology(), loadWarnings()]);
      } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); }
    }
    async function del() {
      if (!confirm(`Remove the talkgroup ${t.name} (TG ${t.tg})? Its DMR bridge${t.cross_bridge ? ' and cross bridge ' + t.cross_bridge : ''} are removed.`)) return;
      try { await api('DELETE', `/api/v1/talkgroups/${encodeURIComponent(t.name)}`); clear(form); toast(`${t.name}: removed`, 'ok'); await Promise.all([load(), loadTopology()]); } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); }
    }
    replace(form, h('section', { class: 'panel' },
      h('h2', {}, isNew ? 'New talkgroup' : `Edit ${t.name}`),
      h('div', { class: 'form' },
        h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Name ', name), h('label', { class: 'inline' }, 'Talkgroup ', tg)),
        h('div', {}, h('strong', {}, 'DMR'), h('p', { class: 'muted small' }, 'Masters and peers carrying it, and on which slot.'), legs),
        h('div', {}, h('strong', {}, 'Other modes'), h('p', { class: 'muted small' }, 'Tick any to join this talkgroup; they hear it and are heard on it.'), others)),
      h('div', { class: 'row' }, isNew ? null : h('button', { class: 'danger', onclick: del }, 'Remove talkgroup'), h('span', { class: 'spacer' }),
        h('button', { onclick: () => clear(form) }, 'Cancel'), h('button', { class: 'primary', onclick: save }, 'Save and apply')),
      h('p', { class: 'muted small' }, 'Saving writes the configuration (a backup is kept); only what changes restarts.'),
      msg));
    form.scrollIntoView({ behavior: 'smooth' });
  }
  load();
  return {};
}

// ----- built-in reflectors -----
// A client entry: the strings that say who it is.
function clientText(c) {
  if (c == null || typeof c !== 'object') return String(c);
  const pick = ['callsign', 'call', 'name', 'module', 'from', 'remote_node', 'node', 'address', 'addr', 'peer', 'state'];
  const out = pick.filter((k) => c[k] != null && c[k] !== '' && typeof c[k] !== 'object').map((k) => String(c[k]));
  return out.length ? [...new Set(out)].join(' · ') : JSON.stringify(c);
}
function clientList(v) {
  const list = Array.isArray(v) ? v : [];
  return list.length ? h('ul', { class: 'clients' }, list.map((c) => h('li', { class: 'mono small' }, clientText(c), c && c.since_unix_ms ? h('span', { class: 'muted' }, ' · for ' + span(c.since_unix_ms)) : null))) : h('span', { class: 'muted small' }, 'none connected');
}
const REFL_FIELDS = {
  callsign: ['Callsign', 'text', 'e.g. XLX020 (D-STAR) or M17-OLU (M17)'],
  modules: ['Modules', 'text', 'letters, e.g. ABCDE'],
  tg: ['Talkgroup', 'number', 'e.g. 31340'],
  reflector_name: ['Name radios show', 'text', 'up to 16 characters'],
  description: ['Description', 'text', 'up to 14 characters'],
  reflector_id: ['Listed ID', 'number', 'as registered, e.g. 12345'],
};
// The public view: who is on each reflector, by mode, from the live system states.
const REFL_MODES = [['D-STAR', ['dextra-reflector', 'dplus-reflector', 'dcs-reflector']], ['YSF', ['ysf-reflector']], ['P25', ['p25-reflector']], ['NXDN', ['nxdn-reflector']], ['M17', ['m17-reflector']]];
const baseCall = (c) => String(c || '').trim().toUpperCase().split(/[^A-Z0-9]/)[0];
function pageReflectorsPublic(main) {
  const box = h('div');
  add(main, box);
  let sort = 'callsign';
  function update() {
    const all = Object.entries(S.systems);
    const total = all.filter(([, s]) => REFL_MODES.some((m) => m[1].includes(s.mode))).reduce((n, [, s]) => n + (Array.isArray(s.clients) ? s.clients.length : 0), 0);
    const parts = REFL_MODES.map(([label, modes]) => {
      const refl = all.filter(([, s]) => modes.includes(s.mode)).sort((a, b) => a[0].localeCompare(b[0]));
      return refl.length ? h('section', { class: 'panel' }, h('h2', {}, label), refl.map(([name, s]) => one(name, s))) : null;
    });
    replace(box,
      h('section', { class: 'panel' }, h('h2', {}, 'Reflectors', h('span', { class: 'muted' }, 'Hotspots, gateways and apps linked to this network now')),
        h('div', { class: 'row' }, h('span', { class: 'badge ' + (total ? 'ok' : '') }, `${total} connected`), h('span', { class: 'spacer' }),
          h('label', { class: 'inline' }, 'Sort by ', h('select', { onchange: (e) => { sort = e.target.value; update(); } },
            [['callsign', 'callsign'], ['since', 'longest connected'], ['heard', 'last heard']].map(([v, t]) => h('option', { value: v, selected: sort === v ? 'selected' : null }, t)))))),
      parts.some(Boolean) ? parts : h('section', { class: 'panel muted' }, 'This network has no reflectors.'));
  }
  function one(name, s) {
    const calls = S.heard.filter((c) => c.system === name);
    const last = calls[0];
    const list = (Array.isArray(s.clients) ? s.clients : []).map((c) => {
      const hd = calls.find((x) => baseCall(x.src_callsign) && baseCall(x.src_callsign) === baseCall(c.callsign));
      return { call: String(c.callsign || '?').trim(), module: c.module, since: c.since_unix_ms || 0, heard: hd ? hd.time_unix_ms : 0 };
    });
    list.sort((a, b) => (sort === 'since' ? (a.since || Infinity) - (b.since || Infinity) : sort === 'heard' ? b.heard - a.heard : 0) || a.call.localeCompare(b.call));
    const mods = list.some((c) => c.module);
    const tg = /^TG (\d+)/.exec(s.state || '');
    return h('div', { class: 'refl' },
      h('div', { class: 'row' }, h('strong', {}, name), tg ? h('span', { class: 'muted' }, 'TG ' + tg[1]) : null, isUp(s.state) ? null : stateBadge(s.state), h('span', { class: 'spacer' }),
        h('span', { class: 'muted small' }, last ? `Last heard: ${last.src_callsign || last.src || 'unknown'}, ${last.duration_ms === null || last.duration_ms === undefined ? 'now' : ago(last.time_unix_ms)}` : 'Nothing heard lately')),
      h('div', { class: 'scroll stack' }, table(['Callsign', ...(mods ? ['Module'] : []), 'Connected for', 'Last heard'], list.map((c) => h('tr', {},
        h('td', {}, h('strong', { class: 'mono' }, c.call)), mods ? h('td', {}, c.module || '') : null,
        h('td', {}, c.since ? span(c.since) : ''), h('td', {}, c.heard ? ago(c.heard) : h('span', { class: 'muted' }, '–')))), 'Nobody connected.')));
  }
  update();
  const timer = setInterval(() => { if (!box.contains(document.activeElement)) update(); }, 10000);
  return { update() { if (!box.contains(document.activeElement)) update(); }, leave() { clearInterval(timer); } };
}
function pageReflectors(main) {
  if (guest()) return pageReflectorsPublic(main);
  const box = h('div');
  const form = h('div');
  add(main, form, box);
  let data = null;
  let host = location.hostname;
  async function load() {
    try { data = await get('/reflectors'); host = data.host || location.hostname; } catch (e) { fail(e); return; }
    draw();
  }
  const kindOf = (k) => data.kinds.find((x) => x.kind === k) || { label: k, fields: [] };
  async function act(fn, ok) {
    try { await fn(); toast(ok, 'ok'); clear(form); } catch (e) { fail(e); return false; }
    await Promise.all([load(), loadTopology(), loadWarnings()]);
    return true;
  }
  function howTo(r) {
    const port = r.port;
    switch (r.kind) {
      case 'm17': return `M17 hotspots/clients: reflector ${r.callsign}, host ${host}, port ${port}, module ${(r.modules || 'A')[0]}.`;
      case 'ysf': return `YSF hotspots (Pi-Star YSF Startup Host or WiresX list): host ${host}, port ${port}.`;
      case 'nxdn': return `NXDN hotspots: talkgroup ${r.tg} at host ${host}, port ${port}.`;
      case 'p25': return `P25 hotspots: talkgroup ${r.tg} at host ${host}, port ${port}.`;
      default: return `D-STAR hotspots: link ${r.callsign} by ${kindOf(r.kind).label.replace(/.*, /, '')} at host ${host}, port ${port}, any of modules ${r.modules}.`;
    }
  }
  function draw() {
    const cards = data.reflectors.map((r) => h('div', { class: 'card tgcard' },
      h('div', { class: 'card-top' }, h('strong', {}, r.name), h('span', { class: 'muted' }, kindOf(r.kind).label), h('span', { class: 'spacer' }), stateBadge(r.state, r.enabled)),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Port '), h('span', { class: 'mono' }, r.port + ' UDP'),
        r.callsign ? [h('span', { class: 'muted' }, ' · Callsign '), r.callsign] : null,
        r.modules ? [h('span', { class: 'muted' }, ' · Modules '), r.modules] : null,
        r.tg != null ? [h('span', { class: 'muted' }, ' · TG '), String(r.tg)] : null,
        r.reflector_name ? [h('span', { class: 'muted' }, ' · Name '), r.reflector_name] : null),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Talkgroups/bridges: '), r.bridges.length ? r.bridges.join(', ') : h('span', { class: 'muted' }, 'none yet (join it on the Talkgroups page)')),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Connected: '), clientList(r.clients)),
      h('p', { class: 'muted small' }, howTo(r)),
      h('div', { class: 'row' }, h('span', { class: 'spacer' }),
        can('operator') ? h('button', { class: 'small' + (r.enabled ? ' danger' : ''), onclick: () => act(() => api('PUT', `/api/v1/systems/${encodeURIComponent(r.name)}/enabled`, { enabled: !r.enabled }), `${r.name}: ${r.enabled ? 'stopped' : 'started'}`) }, r.enabled ? 'Stop' : 'Start') : null,
        can('admin') ? h('button', { class: 'small', onclick: () => edit(r) }, 'Edit') : null,
        can('admin') ? h('button', { class: 'ghost small danger', onclick: () => { if (confirm(`Remove the reflector ${r.name}? Connected stations are dropped and it leaves its talkgroups.`)) act(() => api('DELETE', `/api/v1/reflectors/${encodeURIComponent(r.name)}`), `${r.name}: removed`); } }, 'Remove') : null)));
    const have = new Set(data.reflectors.map((r) => r.kind));
    replace(box, h('section', { class: 'panel' },
      h('h2', {}, 'Built-in reflectors', h('span', { class: 'muted' }, 'Hotspots and radios connect in to these. Join one to a talkgroup to hear it on every other mode.')),
      cards.length ? h('div', { class: 'tgcards' }, cards) : h('p', { class: 'muted' }, 'No built-in reflectors yet.'),
      can('admin') ? h('div', { class: 'row' }, data.kinds.map((k) => h('button', { class: have.has(k.kind) ? 'small' : 'small primary', onclick: () => edit(null, k.kind) }, '+ ' + k.label))) : null,
      h('p', { class: 'muted small' }, `Hotspots on your network use ${host}. For stations outside it, forward the reflector's UDP port on your router to this server and give them your public address (the web address does not carry radio traffic).`)));
  }
  function edit(r, newKind) {
    const kind = r ? r.kind : newKind;
    const k = kindOf(kind);
    const msg = h('div');
    const inputs = {};
    const name = h('input', { value: r ? r.name : k.default_name, size: 22, disabled: r ? 'disabled' : null });
    const port = h('input', { type: 'number', min: 1, max: 65535, value: r ? r.port : k.port, size: 7 });
    const fields = k.fields.map((f) => {
      const [label, type, ph] = REFL_FIELDS[f];
      inputs[f] = h('input', { type, placeholder: ph, size: f === 'description' || f === 'reflector_name' ? 18 : 12, value: r && r[f] != null ? r[f] : (f === 'modules' ? 'ABCDE' : '') });
      return h('label', { class: 'inline' }, label + ' ', inputs[f]);
    });
    async function save() {
      const body = { port: Number(port.value) };
      for (const [f, el] of Object.entries(inputs)) if (el.value !== '') body[f] = f === 'tg' || f === 'reflector_id' ? Number(el.value) : el.value;
      replace(msg, h('p', { class: 'muted' }, 'Saving…'));
      const ok = r ? await act(() => api('PUT', `/api/v1/reflectors/${encodeURIComponent(r.name)}`, body), `${r.name}: saved`)
        : await act(() => api('POST', '/api/v1/reflectors', { kind, name: name.value.trim(), ...body }), `${name.value.trim()}: added and listening`);
      if (!ok) clear(msg);
    }
    replace(form, h('section', { class: 'panel' },
      h('h2', {}, r ? `Edit ${r.name}` : `New ${k.label}`),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Name ', name), h('label', { class: 'inline' }, 'UDP port ', port), fields),
      h('div', { class: 'row' }, h('span', { class: 'spacer' }), h('button', { onclick: () => clear(form) }, 'Cancel'), h('button', { class: 'primary', onclick: save }, r ? 'Save and apply' : 'Add reflector')),
      h('p', { class: 'muted small' }, 'Saving writes the configuration (a backup is kept); only what changes restarts.'),
      msg));
    form.scrollIntoView({ behavior: 'smooth' });
  }
  load();
  return {};
}

// ----- AllStar -----
function pageAllstar(main) {
  const box = h('div');
  const form = h('div');
  add(main, form, box);
  let data = null;
  async function load() {
    try { data = await get('/allstar'); } catch (e) { fail(e); return; }
    draw();
  }
  async function act(fn, ok) {
    try { await fn(); toast(ok, 'ok'); clear(form); } catch (e) { fail(e); return false; }
    await Promise.all([load(), loadTopology(), loadWarnings()]);
    return true;
  }
  function ago(ms) {
    const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
    return s < 60 ? `${s}s` : s < 3600 ? `${Math.floor(s / 60)}m` : `${Math.floor(s / 3600)}h${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}`;
  }
  // A hub: its registration, the nodes linked to it (● talking, ↘ linked in, ↗ we linked out),
  // and linking from here.
  function hubView(a) {
    const hub = a.hub;
    const reg = hub.registration;
    const regLine = !hub.register ? h('span', { class: 'muted' }, 'not registered (private hub)')
      : !reg ? h('span', { class: 'muted' }, 'registering…')
      : reg.registered ? h('span', { class: 'chip on' }, `registered as ${a.node}` + (reg.apparent ? ` at ${reg.apparent}` : ''))
      : h('span', { class: 'chip down' }, `not registered: ${reg.error || 'unknown error'}`);
    const nodes = Array.isArray(hub.nodes) ? hub.nodes : [];
    const base = `/api/v1/allstar/${encodeURIComponent(a.name)}`;
    const keptAs = (n) => hub.links.find((l) => l.split('@')[0] === n);
    const chips = nodes.map((n) => {
      const kept = keptAs(n.node);
      return h('span', { class: 'chip' + (n.linked ? ' on' : ''), title: n.links ? `linked to it: ${n.links}` : '' },
        `${n.keyed ? '● ' : ''}${kept ? '📌 ' : ''}${n.node} ${n.inbound ? '↘' : '↗'}${n.linked ? (n.since_unix_ms ? ' ' + ago(n.since_unix_ms) : '') : ' connecting'}`,
        can('operator') ? h('button', { class: 'ghost small', title: kept ? `Stop keeping ${n.node} linked (it stays linked for now)` : `Keep ${n.node} linked (reconnect after restarts and drops)`,
          onclick: () => kept ? act(() => api('DELETE', `${base}/keep/${encodeURIComponent(n.node)}`), `${a.name}: ${n.node} no longer kept linked`)
            : act(() => api('POST', `${base}/link`, { node: n.node, keep: true }), `${a.name}: ${n.node} kept linked`) }, kept ? 'unpin' : 'pin') : null,
        can('operator') ? h('button', { class: 'ghost small danger', title: `Disconnect ${n.node}`, onclick: () => { if (confirm(`Disconnect node ${n.node} from ${a.name}?` + (kept ? ' It will no longer be kept linked.' : ''))) act(() => api('DELETE', `${base}/link/${encodeURIComponent(n.node)}`), `${a.name}: ${n.node} disconnected`); } }, '✕') : null);
    });
    const box = h('input', { size: 16, placeholder: 'node number', class: 'hub-connect' });
    const keep = h('input', { type: 'checkbox', class: 'hub-connect-keep' });
    const connect = () => {
      const n = box.value.trim();
      if (n) act(() => api('POST', `${base}/link`, { node: n, keep: keep.checked }), `${a.name}: linking ${n}` + (keep.checked ? ' (kept linked)' : ''));
    };
    return h('div', {},
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Hub: '), regLine),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Linked nodes: '), chips.length ? chips : h('span', { class: 'muted' }, 'none'), hub.bridge_keyed ? h('span', { class: 'chip' }, '● bridge talking') : null),
      hub.links.length ? h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Kept linked: '), hub.links.map((l) => h('span', { class: 'chip' }, '📌 ' + l,
        can('operator') ? h('button', { class: 'ghost small', title: `Stop keeping ${l} linked`, onclick: () => act(() => api('DELETE', `${base}/keep/${encodeURIComponent(l.split('@')[0])}`), `${a.name}: ${l} no longer kept linked`) }, 'unpin') : null))) : null,
      can('operator') ? h('div', { class: 'row' }, box, h('label', { class: 'inline' }, keep, ' Keep linked'), h('button', { class: 'small', onclick: connect }, 'Connect node')) : null);
  }
  function draw() {
    const cards = data.systems.map((a) => h('div', { class: 'card tgcard' },
      h('div', { class: 'card-top' }, h('strong', {}, a.name), h('span', { class: 'muted' }, 'node ' + a.node), h('span', { class: 'spacer' }), stateBadge(a.state, a.enabled)),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Listening on '), h('span', { class: 'mono' }, a.listen)),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Links out: '), a.links.length ? a.links.map((l) => h('span', { class: 'chip on' }, `${l.node} @ ${l.to}`)) : h('span', { class: 'muted' }, 'none')),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Nodes allowed in: '), a.allow.length ? a.allow.map((n) => h('span', { class: 'chip' }, n === '*' ? 'any node' : n)) : h('span', { class: 'muted' }, 'none')),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Talkgroups/bridges: '), a.bridges.length ? a.bridges.join(', ') : h('span', { class: 'muted' }, 'none yet (join it on the Talkgroups page)')),
      a.hub ? hubView(a) : h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Calls: '), clientList(a.clients)),
      h('div', { class: 'row' }, h('span', { class: 'spacer' }),
        can('operator') ? h('button', { class: 'small' + (a.enabled ? ' danger' : ''), onclick: () => act(() => api('PUT', `/api/v1/systems/${encodeURIComponent(a.name)}/enabled`, { enabled: !a.enabled }), `${a.name}: ${a.enabled ? 'stopped' : 'started'}`) }, a.enabled ? 'Stop' : 'Start') : null,
        can('admin') ? h('button', { class: 'small', onclick: () => edit(a) }, 'Edit') : null,
        renameButton(a.name, 'the AllStar system', act),
        can('admin') ? h('button', { class: 'ghost small danger', onclick: () => { if (confirm(`Remove the AllStar system ${a.name} (node ${a.node})? Its links drop and it leaves its talkgroups.`)) act(() => api('DELETE', `/api/v1/allstar/${encodeURIComponent(a.name)}`), `${a.name}: removed`); } }, 'Remove') : null)));
    replace(box, h('section', { class: 'panel' },
      h('h2', {}, 'AllStar', h('span', { class: 'muted' }, 'This server as an AllStar node: links out to other nodes, and the nodes allowed to link in.')),
      cards.length ? h('div', { class: 'tgcards' }, cards) : h('p', { class: 'muted' }, 'No AllStar systems yet.'),
      can('admin') ? h('div', { class: 'row' }, h('button', { class: 'primary', onclick: () => edit(null) }, '+ New AllStar node')) : null,
      h('p', { class: 'muted small' }, 'The node number is the one other nodes dial. Linked nodes must list this server (IP and port) for that number in their rpt.conf/iax.conf, or reach it through AllStar registration.')));
  }
  function edit(a) {
    const msg = h('div');
    const st = a ? { links: a.links.map((l) => ({ ...l })), allow: a.allow.slice() } : { links: [], allow: [] };
    const name = h('input', { value: a ? a.name : 'ALLSTAR2', size: 18, maxlength: 64 });
    const node = h('input', { value: a ? a.node : '', size: 9, placeholder: 'e.g. 1999' });
    const port = h('input', { type: 'number', min: 1, max: 65535, value: a ? a.port : 4569, size: 7 });
    const links = h('div');
    function drawLinks() {
      replace(links, st.links.map((l, i) => h('div', { class: 'row' },
        h('label', { class: 'inline' }, 'Node ', h('input', { value: l.node, size: 9, placeholder: '41002', oninput: (e) => { l.node = e.target.value.trim(); } })),
        h('label', { class: 'inline' }, 'at ', h('input', { value: l.to, size: 24, placeholder: 'host or host:4569', oninput: (e) => { l.to = e.target.value.trim(); } })),
        h('button', { class: 'ghost small danger', onclick: () => { st.links.splice(i, 1); drawLinks(); } }, '✕'))),
        h('button', { class: 'small', onclick: () => { st.links.push({ node: '', to: '' }); drawLinks(); } }, '+ Link to a node'));
    }
    drawLinks();
    const allow = h('input', { value: st.allow.join(', '), size: 40, placeholder: 'node numbers, comma separated; * for any' });
    const hb = a && a.hub;
    const isHub = h('input', { type: 'checkbox', checked: hb ? 'checked' : null });
    const register = h('input', { type: 'checkbox', checked: !hb || hb.register ? 'checked' : null });
    const pw = h('input', { type: 'password', autocomplete: 'new-password', size: 24, placeholder: hb && hb.password_set ? 'set (leave empty to keep it)' : 'from your AllStar portal' });
    const verify = h('input', { type: 'checkbox', checked: !hb || hb.verify_ip ? 'checked' : null });
    const deny = h('input', { value: hb ? hb.deny.join(', ') : '', size: 30, placeholder: 'node numbers' });
    const hubLinks = h('input', { value: hb ? hb.links.join(', ') : '', size: 30, placeholder: 'node numbers, or NODE@host:port' });
    const split = (v) => v.split(/[\s,]+/).filter(Boolean);
    async function save() {
      const body = { node: node.value.trim(), port: Number(port.value), links: st.links.filter((l) => l.node || l.to), allow: allow.value.split(/[\s,]+/).filter(Boolean) };
      body.hub = isHub.checked ? { enabled: true, register: register.checked, password: pw.value || null, verify_ip: verify.checked, deny: split(deny.value), links: split(hubLinks.value) } : { enabled: false };
      // A hub lets any node in by itself (allow narrows it): do not narrow it to the links.
      if (!isHub.checked) for (const l of body.links) if (!body.allow.includes(l.node) && !body.allow.includes('*')) body.allow.push(l.node);
      replace(msg, h('p', { class: 'muted' }, 'Saving…'));
      const newName = name.value.trim();
      // A new name first (it renames the system in its bridges too), then the settings under it.
      if (a && newName !== a.name) {
        try { await api('POST', `/api/v1/systems/${encodeURIComponent(a.name)}/rename`, { name: newName }); } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); return; }
        toast(`${a.name} renamed to ${newName}`, 'ok');
      }
      const ok = a ? await act(() => api('PUT', `/api/v1/allstar/${encodeURIComponent(newName)}`, body), `${newName}: saved`)
        : await act(() => api('POST', '/api/v1/allstar', { name: name.value.trim(), ...body }), `${name.value.trim()}: added`);
      if (!ok) clear(msg);
    }
    replace(form, h('section', { class: 'panel' },
      h('h2', {}, a ? `Edit ${a.name}` : 'New AllStar node'),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Name ', name), h('label', { class: 'inline' }, 'Node number ', node), h('label', { class: 'inline' }, 'UDP port ', port)),
      h('div', {}, h('strong', {}, 'Links out'), h('p', { class: 'muted small' }, 'Nodes this server calls and keeps linked.'), links),
      h('div', {}, h('strong', {}, 'Nodes allowed to link in'), h('div', { class: 'row' }, allow), h('p', { class: 'muted small' }, 'Nodes you link out to are allowed in too. On a hub, leave empty to let any node in.')),
      h('div', {}, h('strong', {}, 'Hub'),
        h('div', { class: 'row' }, h('label', { class: 'inline' }, isHub, ' This node is a hub: every node linked to it hears the others and its bridge (one bridge only)')),
        h('div', { class: 'row' }, h('label', { class: 'inline' }, register, ' Register with the AllStar network'), h('label', { class: 'inline' }, 'Node password ', pw)),
        h('div', { class: 'row' }, h('label', { class: 'inline' }, verify, ' Refuse nodes calling from an address the network does not list for them')),
        h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Never allow ', deny), h('label', { class: 'inline' }, 'Keep linked ', hubLinks)),
        h('p', { class: 'muted small' }, 'Open the UDP port in the firewall. The node password is kept on the server in a file only it can read; it is never shown here. Changing it restarts the hub (linked nodes reconnect). Kept-linked nodes are relinked after restarts and drops; changing them does not restart the hub.')),
      h('div', { class: 'row' }, h('span', { class: 'spacer' }), h('button', { onclick: () => clear(form) }, 'Cancel'), h('button', { class: 'primary', onclick: save }, a ? 'Save and apply' : 'Add node')),
      h('p', { class: 'muted small' }, 'Saving writes the configuration (a backup is kept); only what changes restarts.'),
      msg));
    form.scrollIntoView({ behavior: 'smooth' });
  }
  load();
  // Live: who is linked and talking (not while the editor is open).
  // Not while someone is typing a node to connect.
  const typing = () => [...box.querySelectorAll('input.hub-connect, input.hub-connect-keep')].some((i) => (i.type === 'checkbox' ? i.checked : i.value) || i === document.activeElement);
  const timer = setInterval(() => { if (!form.firstChild && !typing()) load(); }, 3000);
  return { leave: () => clearInterval(timer) };
}

// ----- EchoLink -----
// The one EchoLink node: directory login, linked stations (connect, disconnect, pin), counters
// and every setting. Everything that changes is admin-only; the password is write-only.
const EL_PINNABLE = (c) => /-[LR]$/i.test(c) || /^\*.+\*$/.test(c);
function pageEcholink(main) {
  const box = h('div');
  const form = h('div');
  add(main, form, box);
  let data = null;
  async function load() {
    try { data = await get('/echolink'); } catch (e) { fail(e); return; }
    draw();
  }
  async function act(fn, ok) {
    try { await fn(); toast(ok, 'ok'); clear(form); } catch (e) { fail(e); return false; }
    await Promise.all([load(), loadTopology(), loadWarnings()]);
    return true;
  }
  const split = (v) => v.split(/[\s,]+/).filter(Boolean);
  function loginLine(sys, st) {
    const l = st && st.login;
    if (!sys.enabled) return h('span', { class: 'muted' }, 'stopped');
    if (!l) return h('span', { class: 'muted' }, 'starting…');
    const when = l.since_unix_ms ? `, ${ago(l.since_unix_ms)} (${clock(l.since_unix_ms)})` : '';
    return l.logged_in ? h('span', { class: 'chip on' }, `logged in to ${l.server}${when}`)
      : h('span', { class: 'chip down' }, `not logged in${l.error ? ': ' + l.error : ''}${when}`);
  }
  function stations(sys, st) {
    const base = `/api/v1/echolink/${encodeURIComponent(sys.name)}`;
    const list = st && Array.isArray(st.stations) ? st.stations : [];
    const rows = list.map((x) => {
      const pinnable = EL_PINNABLE(x.callsign);
      return h('tr', {},
        h('td', {}, h('strong', {}, x.callsign)),
        h('td', {}, x.name),
        h('td', {}, x.node || ''),
        h('td', {}, x.inbound ? '↘ in' : '↗ out'),
        h('td', { class: 'nowrap muted' }, x.since_unix_ms ? dur(Date.now() - x.since_unix_ms) : ''),
        h('td', {}, x.talking ? h('span', { class: 'chip on' }, '●') : ''),
        h('td', { class: 'actions' },
          can('admin') && pinnable ? h('button', { class: 'ghost small', title: x.pinned ? `Stop keeping ${x.callsign} linked (it stays linked for now)` : `Keep ${x.callsign} linked (reconnect after restarts and drops)`,
            onclick: () => x.pinned ? act(() => api('DELETE', `${base}/keep/${encodeURIComponent(x.callsign)}`), `${x.callsign} no longer kept linked`)
              : act(() => api('POST', `${base}/connect`, { target: x.callsign, keep: true }), `${x.callsign} kept linked`) }, x.pinned ? '📌 unpin' : '📌 pin') : (x.pinned ? '📌' : null), ' ',
          can('admin') ? h('button', { class: 'small danger', onclick: () => { if (confirm(`Disconnect ${x.callsign}?` + (x.pinned ? ' It will no longer be kept linked.' : ''))) act(() => api('DELETE', `${base}/station/${encodeURIComponent(x.callsign)}`), `${x.callsign} disconnected`); } }, 'Disconnect') : null));
    });
    return h('div', { class: 'scroll stack' }, table(['Callsign', 'Name', 'Node', 'Direction', 'Connected for', 'Talking', ''], rows, 'No stations connected.'));
  }
  function connectBox(sys) {
    const base = `/api/v1/echolink/${encodeURIComponent(sys.name)}`;
    const target = h('input', { size: 22, placeholder: 'search callsign, node or name', class: 'hub-connect', autocomplete: 'off', role: 'combobox', 'aria-expanded': 'false', 'aria-autocomplete': 'list' });
    const keep = h('input', { type: 'checkbox', class: 'hub-connect-keep' });
    const picked = h('span', { class: 'muted small combo-node' });
    const list = h('ul', { class: 'combo-list', role: 'listbox', hidden: true });
    const wrap = h('div', { class: 'combo' }, target, list);
    let items = [];
    let hi = -1;
    let timer = null;
    let seq = 0;
    let chosen = null;
    const close = () => { list.hidden = true; hi = -1; target.setAttribute('aria-expanded', 'false'); };
    const mark = () => { [...list.children].forEach((li, i) => li.classList.toggle('on', i === hi)); const li = list.children[hi]; if (li && li.scrollIntoView) li.scrollIntoView({ block: 'nearest' }); };
    const syncKeep = () => {
      const ok = EL_PINNABLE(target.value.trim());
      keep.disabled = !ok;
      if (!ok) keep.checked = false;
      keepLabel.title = ok ? 'Reconnect after restarts and drops' : 'Only a node (-L or -R) or a conference (*NAME*) can be kept linked';
    };
    const keepLabel = h('label', { class: 'inline' }, keep, ' Keep linked (nodes and conferences)');
    const pick = (x) => {
      chosen = x;
      target.value = x.callsign;
      picked.textContent = x.node ? 'node ' + x.node : '';
      close();
      syncKeep();
    };
    const dot = (x) => h('span', { class: 'dot ' + (x.busy ? 'busy' : x.online ? 'on' : 'unknown'), title: x.busy ? 'busy' : x.online ? 'online' : 'status unknown' });
    const show = (res, total) => {
      items = res;
      hi = -1;
      replace(list, ...(res.length ? res.map((x, i) => h('li', { class: 'combo-item', role: 'option',
        onmousedown: (e) => { e.preventDefault(); pick(x); } },
        dot(x), h('strong', {}, x.callsign), h('span', { class: 'muted' }, String(x.node)), h('span', { class: 'chip' }, x.kind),
        h('span', { class: 'muted combo-desc' }, x.description || ''))) : [h('li', { class: 'combo-empty muted' }, 'No matches')]));
      if (total > res.length) list.append(h('li', { class: 'combo-empty muted' }, `${total - res.length} more: keep typing to narrow it`));
      list.hidden = false;
      target.setAttribute('aria-expanded', 'true');
    };
    const search = async () => {
      const q = target.value.trim();
      const mine = ++seq;
      if (q.length < 2) { close(); return; }
      try {
        const r = await api('GET', `${base}/directory?q=${encodeURIComponent(q)}&limit=30`);
        if (mine === seq && document.activeElement === target) show(r.results || [], r.total || 0);
      } catch (e) {
        if (mine === seq) { replace(list, h('li', { class: 'combo-empty muted' }, e.message || 'directory unavailable')); list.hidden = false; }
      }
    };
    const go = () => {
      const t = target.value.trim();
      if (!t) return;
      if (keep.checked && !EL_PINNABLE(t)) { toast('Only a node (-L or -R) or a conference (*NAME*) can be kept linked.', 'bad'); return; }
      act(() => api('POST', `${base}/connect`, { target: t, keep: keep.checked }), `connecting to ${t}` + (keep.checked ? ' (kept linked)' : ''));
    };
    target.addEventListener('input', () => {
      chosen = null;
      picked.textContent = '';
      syncKeep();
      clearTimeout(timer);
      timer = setTimeout(search, 250);
    });
    target.addEventListener('keydown', (e) => {
      const open = !list.hidden && items.length;
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        if (!open) { if (target.value.trim().length >= 2) search(); return; }
        e.preventDefault();
        hi = (hi + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
        mark();
      } else if (e.key === 'Enter') {
        e.preventDefault();
        if (open && hi >= 0) pick(items[hi]); else { clearTimeout(timer); close(); go(); }
      } else if (e.key === 'Escape') {
        close();
      }
    });
    target.addEventListener('blur', close);
    syncKeep();
    return h('div', { class: 'row' }, wrap, picked, keepLabel, h('button', { class: 'small', onclick: go }, 'Connect…'));
  }
  function draw() {
    const sys = data.system;
    if (!sys) {
      replace(box, h('section', { class: 'panel' },
        h('h2', {}, 'EchoLink', h('span', { class: 'muted' }, 'This server as an EchoLink node: stations connect in, and it links out to other nodes and conferences.')),
        h('p', { class: 'muted' }, 'No EchoLink node yet.'),
        can('admin') ? h('div', { class: 'row' }, h('button', { class: 'primary', onclick: () => edit(null) }, '+ New EchoLink node')) : null));
      return;
    }
    const st = data.status;
    const talker = st && st.talker ? st.talker : null;
    replace(box, h('section', { class: 'panel' },
      h('h2', {}, 'EchoLink', h('span', { class: 'muted' }, 'Stations connect in with an EchoLink client; link out to a node or conference with Connect.')),
      h('div', { class: 'card tgcard' },
        h('div', { class: 'card-top' }, h('strong', {}, sys.name), h('span', { class: 'muted' }, sys.callsign), st && st.node ? h('span', { class: 'muted' }, 'node ' + st.node) : null, h('span', { class: 'spacer' }), stateBadge(sys.state, sys.enabled)),
        h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Directory: '), loginLine(sys, st)),
        h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Voice: '), `received ${num(st ? st.rx_voice : 0)}, sent ${num(st ? st.tx_voice : 0)} packets`,
          h('span', { class: 'muted' }, '  Talking now: '), talker ? h('strong', {}, '● ' + talker) : h('span', { class: 'muted' }, 'nobody'),
          h('span', { class: 'muted' }, '  Last heard: '), st && st.last_talker ? st.last_talker : h('span', { class: 'muted' }, 'nobody yet')),
        h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Bridge: '), sys.bridge ? sys.bridge : h('span', { class: 'muted' }, 'none yet (join it to an analog bridge in the configuration)')),
        h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Kept linked: '), sys.links.length ? sys.links.map((l) => h('span', { class: 'chip' }, '📌 ' + l)) : h('span', { class: 'muted' }, 'none')),
        h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Stations: ')),
        stations(sys, st),
        can('admin') ? connectBox(sys) : null,
        h('div', { class: 'row' }, h('span', { class: 'spacer' }),
          can('operator') ? h('button', { class: 'small' + (sys.enabled ? ' danger' : ''), onclick: () => act(() => api('PUT', `/api/v1/systems/${encodeURIComponent(sys.name)}/enabled`, { enabled: !sys.enabled }), `${sys.name}: ${sys.enabled ? 'stopped' : 'started'}`) }, sys.enabled ? 'Stop' : 'Start') : null,
          can('admin') ? h('button', { class: 'small', onclick: () => edit(sys) }, 'Edit') : null,
          renameButton(sys.name, 'the EchoLink node', act),
          can('admin') ? h('button', { class: 'ghost small danger', onclick: () => { if (confirm(`Remove the EchoLink node ${sys.name} (${sys.callsign})? Connected stations are dropped.`)) act(() => api('DELETE', `/api/v1/echolink/${encodeURIComponent(sys.name)}`), `${sys.name}: removed`); } }, 'Remove') : null))));
  }
  function edit(sys) {
    const msg = h('div');
    const v = sys || { name: 'ECHOLINK', callsign: '', sysop_name: '', location: '', email: '', max_stations: 20, allow: [], deny: [], links: [], welcome: '', servers: [], rtcp_timeout: 10 };
    const name = h('input', { value: v.name, size: 18, maxlength: 64, disabled: sys ? 'disabled' : null });
    const callsign = h('input', { value: v.callsign, size: 12, placeholder: 'N0CALL-L or *CONF*' });
    const sysop = h('input', { value: v.sysop_name, size: 18 });
    const location = h('input', { value: v.location, size: 24 });
    const email = h('input', { value: v.email, size: 24 });
    const max = h('input', { type: 'number', min: 1, value: v.max_stations, size: 5 });
    const rtcp = h('input', { type: 'number', min: 1, value: v.rtcp_timeout, size: 5 });
    const allow = h('input', { value: v.allow.join(', '), size: 40, placeholder: 'callsigns, comma separated; empty: anyone' });
    const deny = h('input', { value: v.deny.join(', '), size: 40, placeholder: 'callsigns, comma separated' });
    const links = h('input', { value: v.links.join(', '), size: 40, placeholder: 'node or conference callsign (-L, -R, *NAME*)' });
    const welcome = h('input', { value: v.welcome, size: 50, placeholder: 'sent to a station when it connects' });
    const servers = h('input', { value: v.servers.join(', '), size: 50, placeholder: 'host names; empty: the standard EchoLink servers' });
    const pw = h('input', { type: 'password', autocomplete: 'new-password', size: 24, placeholder: sys && sys.password_set ? 'set (leave empty to keep it)' : 'your EchoLink password' });
    async function save() {
      const body = { callsign: callsign.value.trim(), sysop_name: sysop.value.trim(), location: location.value.trim(), email: email.value.trim(),
        max_stations: Number(max.value), rtcp_timeout: Number(rtcp.value), allow: split(allow.value), deny: split(deny.value), links: split(links.value),
        welcome: welcome.value.trim(), servers: split(servers.value), password: pw.value || null };
      replace(msg, h('p', { class: 'muted' }, 'Saving…'));
      const ok = sys ? await act(() => api('PUT', `/api/v1/echolink/${encodeURIComponent(sys.name)}`, body), `${sys.name}: saved`)
        : await act(() => api('POST', '/api/v1/echolink', { name: name.value.trim(), ...body }), `${name.value.trim()}: added`);
      if (!ok) clear(msg);
    }
    replace(form, h('section', { class: 'panel' },
      h('h2', {}, sys ? `Edit ${sys.name}` : 'New EchoLink node'),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Name ', name), h('label', { class: 'inline' }, 'Callsign ', callsign), h('label', { class: 'inline' }, 'Password ', pw)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Sysop name ', sysop), h('label', { class: 'inline' }, 'Location ', location), h('label', { class: 'inline' }, 'Email ', email)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Most stations ', max), h('label', { class: 'inline' }, 'Drop after missed heartbeats ', rtcp)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Only allow ', allow)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Never allow ', deny)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Keep linked ', links)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Welcome text ', welcome)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Directory servers ', servers)),
      h('p', { class: 'muted small' }, 'The callsign is the node\'s registered EchoLink callsign (-L for a link, -R for a repeater, or *NAME* for a conference). Open UDP 5198 and 5199 in the firewall; the directory uses TCP 5200 outward. The password is kept on the server in a file only it can read; it is never shown here. Changing the settings restarts the node (stations reconnect); changing only "Keep linked" does not.'),
      h('div', { class: 'row' }, h('span', { class: 'spacer' }), h('button', { onclick: () => clear(form) }, 'Cancel'), h('button', { class: 'primary', onclick: save }, sys ? 'Save and apply' : 'Add node')),
      h('p', { class: 'muted small' }, 'Saving writes the configuration (a backup is kept); only what changes restarts.'),
      msg));
    form.scrollIntoView({ behavior: 'smooth' });
  }
  load();
  // Live: stations and who is talking (not while the editor is open or a target is being typed).
  const typing = () => [...box.querySelectorAll('input.hub-connect, input.hub-connect-keep')].some((i) => (i.type === 'checkbox' ? i.checked : i.value) || i === document.activeElement);
  const timer = setInterval(() => { if (!form.firstChild && !typing()) load(); }, 3000);
  return { leave: () => clearInterval(timer) };
}

// ----- OpenBridge -----
// DMR OpenBridge connections to other networks or servers (HBlink, FreeDMR, Brandmeister):
// the far end, the network ID, the passphrase. Talkgroups are joined on the Talkgroups page.
/// "PERMIT:3100,91" as ['PERMIT', '3100, 91']; an empty first part is any talkgroup.
function aclParts(text) {
  const m = /^\s*(PERMIT|DENY)\s*:(.*)$/i.exec(text || '');
  const list = m ? m[2].split(',').map((x) => x.trim()).filter(Boolean) : [];
  if (!m || (m[1].toUpperCase() === 'PERMIT' && list.some((x) => /^all$/i.test(x)))) return ['', ''];
  return [m[1].toUpperCase(), list.join(', ')];
}
const aclLabel = (text) => { const [k, list] = aclParts(text); return !k ? 'any' : (k === 'DENY' ? 'all except ' : '') + (list || 'none'); };
/// Which talkgroups a link accepts: any, only those listed, or all but those listed.
function aclField(text) {
  const [k, list] = aclParts(text);
  const tgs = h('input', { value: list, size: 44, placeholder: 'e.g. 3134, 3137, 31370-31378' });
  const show = () => tgs.classList.toggle('hidden', !kind.value);
  const kind = h('select', { onchange: show }, [['', 'any talkgroup'], ['PERMIT', 'only these'], ['DENY', 'all except these']].map(([v, t]) => h('option', { value: v, selected: v === k ? 'selected' : null }, t)));
  show();
  return { kind, tgs, text: () => (kind.value ? `${kind.value}:${tgs.value.split(/[\s,]+/).filter(Boolean).join(',')}` : '') };
}
function pageOpenbridge(main) {
  const box = h('div');
  const form = h('div');
  add(main, form, box);
  let data = null;
  async function load() {
    try { data = await get('/openbridge'); } catch (e) { fail(e); return; }
    draw();
  }
  async function act(fn, ok) {
    try { await fn(); toast(ok, 'ok'); clear(form); } catch (e) { fail(e); return false; }
    await Promise.all([load(), loadTopology(), loadWarnings()]);
    return true;
  }
  function draw() {
    const cards = data.systems.map((o) => h('div', { class: 'card tgcard' },
      h('div', { class: 'card-top' }, h('strong', {}, o.name), h('span', { class: 'muted' }, 'network ID ' + o.network_id), h('span', { class: 'spacer' }), stateBadge(o.state, o.enabled)),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Other side: '), h('span', { class: 'mono' }, o.target)),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Listening on '), h('span', { class: 'mono' }, o.listen), o.both_slots ? h('span', { class: 'chip' }, 'both slots') : null, o.passphrase_set ? null : h('span', { class: 'chip down' }, 'no passphrase')),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Packets: '), `received ${num(o.rx_packets || 0)}, sent ${num(o.tx_packets || 0)}`),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Talkgroups: '), o.talkgroups.length ? o.talkgroups.join(', ') : h('span', { class: 'muted' }, 'none yet (add it to talkgroups on the Talkgroups page)')),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Accepts: '), !o.both_slots || o.tg_ts1 === o.tg_ts2 ? aclLabel(o.tg_ts1) : `TS1 ${aclLabel(o.tg_ts1)}; TS2 ${aclLabel(o.tg_ts2)}`, o.refused ? h('span', { class: 'muted' }, ` (${num(o.refused)} packets refused)`) : null),
      h('div', { class: 'row' }, h('span', { class: 'spacer' }),
        can('operator') ? h('button', { class: 'small' + (o.enabled ? ' danger' : ''), onclick: () => act(() => api('PUT', `/api/v1/systems/${encodeURIComponent(o.name)}/enabled`, { enabled: !o.enabled }), `${o.name}: ${o.enabled ? 'stopped' : 'started'}`) }, o.enabled ? 'Stop' : 'Start') : null,
        can('admin') ? h('button', { class: 'small', onclick: () => edit(o) }, 'Edit') : null,
        can('admin') ? h('button', { class: 'ghost small danger', onclick: () => { if (confirm(`Remove the OpenBridge ${o.name}? It leaves its talkgroups.`)) act(() => api('DELETE', `/api/v1/openbridge/${encodeURIComponent(o.name)}`), `${o.name}: removed`); } }, 'Remove') : null)));
    replace(box, h('section', { class: 'panel' },
      h('h2', {}, 'OpenBridge', h('span', { class: 'muted' }, 'DMR links to other networks and servers (HBlink, FreeDMR, Brandmeister). Each side lists the other with the same network ID and passphrase.')),
      cards.length ? h('div', { class: 'tgcards' }, cards) : h('p', { class: 'muted' }, 'No OpenBridge connections yet.'),
      can('admin') ? h('div', { class: 'row' }, h('button', { class: 'primary', onclick: () => edit(null) }, '+ New OpenBridge')) : null));
  }
  function edit(o) {
    const msg = h('div');
    const name = h('input', { value: o ? o.name : 'OBP-1', size: 20, maxlength: 64 });
    const host = h('input', { value: o ? o.target.replace(/:\d+$/, '') : '', size: 28, placeholder: 'host name or IP address' });
    const tport = h('input', { type: 'number', min: 1, max: 65535, value: o ? (o.target.match(/:(\d+)$/) || [])[1] : 62040, size: 7 });
    const nid = h('input', { type: 'number', min: 1, value: o ? o.network_id : '', size: 12, placeholder: 'e.g. 123456740' });
    const port = h('input', { type: 'number', min: 1, max: 65535, value: o ? o.port : 62040, size: 7 });
    const pw = h('input', { type: 'password', autocomplete: 'new-password', size: 24, placeholder: o && o.passphrase_set ? 'set (leave empty to keep it)' : 'agreed with the other side' });
    const both = h('input', { type: 'checkbox', checked: o && o.both_slots ? 'checked' : null, onchange: () => slots() });
    const ts1 = aclField(o && o.tg_ts1), ts2 = aclField(o && o.tg_ts2);
    const slot1 = h('span', {}), slot2 = h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Accept on TS2 ', ts2.kind), ts2.tgs);
    const slots = () => { replace(slot1, both.checked ? 'Accept on TS1 ' : 'Accept from the other side '); slot2.classList.toggle('hidden', !both.checked); };
    slots();
    async function save() {
      const body = { tg_ts1: ts1.text(), tg_ts2: both.checked ? ts2.text() : null, port: Number(port.value), target: `${host.value.trim()}:${tport.value}`, network_id: Number(nid.value), both_slots: both.checked, passphrase: pw.value || null };
      const newName = name.value.trim();
      replace(msg, h('p', { class: 'muted' }, 'Saving…'));
      if (o && newName !== o.name) {
        try { await api('POST', `/api/v1/systems/${encodeURIComponent(o.name)}/rename`, { name: newName }); } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); return; }
        toast(`${o.name} renamed to ${newName}`, 'ok');
      }
      const ok = o ? await act(() => api('PUT', `/api/v1/openbridge/${encodeURIComponent(newName)}`, body), `${newName}: saved`)
        : await act(() => api('POST', '/api/v1/openbridge', { name: newName, ...body }), `${newName}: added`);
      if (!ok) clear(msg);
    }
    replace(form, h('section', { class: 'panel' },
      h('h2', {}, o ? `Edit ${o.name}` : 'New OpenBridge'),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Name ', name), h('label', { class: 'inline' }, 'Local UDP port ', port)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Other side ', host), h('label', { class: 'inline' }, 'port ', tport)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Network ID ', nid), h('label', { class: 'inline' }, 'Passphrase ', pw)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, both, ' Carry both timeslots (most OpenBridge links carry TS1 only)')),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, slot1, ts1.kind), ts1.tgs),
      slot2,
      h('p', { class: 'muted small' }, 'Talkgroup numbers or ranges, separated by commas. This limits calls received from the other side; to carry a talkgroup, also add the link to it on the Talkgroups page.'),
      h('p', { class: 'muted small' }, 'The other side must list this server (its address and the local port) with the same network ID and passphrase. Open the local UDP port in the firewall. The passphrase is kept on the server in a file only it can read; it is never shown here.'),
      h('div', { class: 'row' }, h('span', { class: 'spacer' }), h('button', { onclick: () => clear(form) }, 'Cancel'), h('button', { class: 'primary', onclick: save }, o ? 'Save and apply' : 'Add OpenBridge')),
      h('p', { class: 'muted small' }, 'Saving writes the configuration (a backup is kept); only what changes restarts.'),
      msg));
    form.scrollIntoView({ behavior: 'smooth' });
  }
  load();
  const timer = setInterval(() => { if (!form.firstChild) load(); }, 5000);
  return { leave: () => clearInterval(timer) };
}


// ----- IPSC -----
// IP Site Connect links: to a c-Bridge or Motorola repeater acting as master (peer role), or an
// IPSC network run here that they join (master role). Talkgroups are joined on the Talkgroups page.
function pageIpsc(main) {
  const box = h('div');
  const form = h('div');
  add(main, form, box);
  let data = null;
  async function load() {
    try { data = await get('/ipsc'); } catch (e) { fail(e); return; }
    draw();
  }
  async function act(fn, ok) {
    try { await fn(); toast(ok, 'ok'); clear(form); } catch (e) { fail(e); return false; }
    await Promise.all([load(), loadTopology(), loadWarnings()]);
    return true;
  }
  const slotsText = (s) => s === 'both' ? 'both slots' : `slot ${s} only`;
  function members(o) {
    if (!o.members.length) return h('div', { class: 'small muted' }, o.role === 'master' ? 'No peers have joined.' : 'No other members listed by the master.');
    return h('table', { class: 'small' },
      h('thead', {}, h('tr', {}, h('th', {}, 'Peer ID'), h('th', {}, 'Address'), h('th', {}, 'State'))),
      h('tbody', {}, o.members.map((m) => h('tr', {}, h('td', { class: 'mono' }, String(m.peer_id)), h('td', { class: 'mono' }, m.address), h('td', {}, m.state)))));
  }
  function draw() {
    const cards = data.systems.map((o) => h('div', { class: 'card tgcard' },
      h('div', { class: 'card-top' }, h('strong', {}, o.name), h('span', { class: 'muted' }, (o.role === 'master' ? 'master' : 'peer') + ', peer ID ' + o.peer_id), h('span', { class: 'spacer' }), stateBadge(o.state, o.enabled)),
      o.role === 'peer' ? h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Master: '), h('span', { class: 'mono' }, o.master)) : null,
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Listening on '), h('span', { class: 'mono' }, o.listen), h('span', { class: 'chip' }, slotsText(o.slots)), o.key_set ? h('span', { class: 'chip' }, 'authenticated') : h('span', { class: 'chip' }, 'no key'), o.role === 'master' ? h('span', { class: 'chip' }, `up to ${o.max_peers} peers`) : null),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Packets: '), `received ${num(o.rx_packets || 0)}, sent ${num(o.tx_packets || 0)}`),
      h('div', { class: 'small' }, h('span', { class: 'muted' }, 'Talkgroups: '), o.talkgroups.length ? o.talkgroups.join(', ') : h('span', { class: 'muted' }, 'none yet (add it to talkgroups on the Talkgroups page)')),
      members(o),
      h('div', { class: 'row' }, h('span', { class: 'spacer' }),
        can('operator') ? h('button', { class: 'small' + (o.enabled ? ' danger' : ''), onclick: () => act(() => api('PUT', `/api/v1/systems/${encodeURIComponent(o.name)}/enabled`, { enabled: !o.enabled }), `${o.name}: ${o.enabled ? 'stopped' : 'started'}`) }, o.enabled ? 'Stop' : 'Start') : null,
        can('admin') ? h('button', { class: 'small', onclick: () => edit(o) }, 'Edit') : null,
        can('admin') ? h('button', { class: 'ghost small danger', onclick: () => { if (confirm(`Remove the IPSC system ${o.name}? It leaves its talkgroups.`)) act(() => api('DELETE', `/api/v1/ipsc/${encodeURIComponent(o.name)}`), `${o.name}: removed`); } }, 'Remove') : null)));
    replace(box, h('section', { class: 'panel' },
      h('h2', {}, 'IPSC', h('span', { class: 'muted' }, 'IP Site Connect: links with c-Bridges and Motorola repeaters. Join their network as a peer, or run one here that they join.')),
      cards.length ? h('div', { class: 'tgcards' }, cards) : h('p', { class: 'muted' }, 'No IPSC systems yet.'),
      can('admin') ? h('div', { class: 'row' }, h('button', { class: 'primary', onclick: () => edit(null) }, '+ New IPSC system')) : null));
  }
  function edit(o) {
    const msg = h('div');
    const name = h('input', { value: o ? o.name : 'CBRIDGE-1', size: 20, maxlength: 64 });
    const role = h('select', { disabled: o ? 'disabled' : null },
      h('option', { value: 'peer', selected: !o || o.role === 'peer' ? 'selected' : null }, 'Peer: join a c-Bridge or repeater'),
      h('option', { value: 'master', selected: o && o.role === 'master' ? 'selected' : null }, 'Master: others join here'));
    const host = h('input', { value: o && o.master ? o.master.replace(/:\d+$/, '') : '', size: 28, placeholder: 'host name or IP address' });
    const mport = h('input', { type: 'number', min: 1, max: 65535, value: o && o.master ? (o.master.match(/:(\d+)$/) || [])[1] : 50000, size: 7 });
    const pid = h('input', { type: 'number', min: 1, value: o ? o.peer_id : '', size: 12, placeholder: 'as the operator assigned it' });
    const port = h('input', { type: 'number', min: 1, max: 65535, value: o ? o.port : 50001, size: 7 });
    const slots = h('select', {}, ['both', '1', '2'].map((v) => h('option', { value: v, selected: (o ? o.slots : 'both') === v ? 'selected' : null }, v === 'both' ? 'Both slots' : `Slot ${v} only`)));
    const key = h('input', { type: 'password', autocomplete: 'new-password', size: 24, placeholder: o && o.key_set ? 'set (leave empty to keep it)' : 'hex, as in the other equipment' });
    const nokey = h('input', { type: 'checkbox' });
    const maxp = h('input', { type: 'number', min: 1, value: o && o.max_peers ? o.max_peers : 15, size: 5 });
    const allowed = h('input', { value: o && o.allowed_peers ? o.allowed_peers.join(', ') : '', size: 30, placeholder: 'peer IDs, empty: any with the key' });
    const peerRow = h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Master ', host), h('label', { class: 'inline' }, 'port ', mport));
    const masterRow = h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Max peers ', maxp), h('label', { class: 'inline' }, 'Allowed peers ', allowed));
    function showRole() {
      const peer = role.value === 'peer';
      peerRow.style.display = peer ? '' : 'none';
      masterRow.style.display = peer ? 'none' : '';
      if (!o) port.value = peer ? 50001 : 50000;
    }
    role.onchange = showRole;
    async function save() {
      const body = { role: role.value, port: Number(port.value), peer_id: Number(pid.value), slots: slots.value, key: key.value || null, no_key: nokey.checked };
      if (role.value === 'peer') body.master = `${host.value.trim()}:${mport.value}`;
      else {
        body.max_peers = Number(maxp.value);
        body.allowed_peers = allowed.value.split(/[\s,]+/).filter(Boolean).map(Number);
      }
      const newName = name.value.trim();
      replace(msg, h('p', { class: 'muted' }, 'Saving…'));
      if (o && newName !== o.name) {
        try { await api('POST', `/api/v1/systems/${encodeURIComponent(o.name)}/rename`, { name: newName }); } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); return; }
        toast(`${o.name} renamed to ${newName}`, 'ok');
      }
      const ok = o ? await act(() => api('PUT', `/api/v1/ipsc/${encodeURIComponent(newName)}`, body), `${newName}: saved`)
        : await act(() => api('POST', '/api/v1/ipsc', { name: newName, ...body }), `${newName}: added`);
      if (!ok) clear(msg);
    }
    replace(form, h('section', { class: 'panel' },
      h('h2', {}, o ? `Edit ${o.name}` : 'New IPSC system'),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Name ', name), h('label', { class: 'inline' }, 'Role ', role)),
      peerRow,
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Peer ID ', pid), h('label', { class: 'inline' }, 'Local UDP port ', port), h('label', { class: 'inline' }, 'Slots ', slots)),
      h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Key ', key), o && o.key_set ? h('label', { class: 'inline' }, nokey, ' No key (unauthenticated)') : null),
      masterRow,
      h('p', { class: 'muted small' }, 'As a peer: the c-Bridge operator gives you the master\'s address, your peer ID and the key, if the network uses one. As a master: give each joining c-Bridge or repeater this server\'s address, the local port and the key. Open the local UDP port in the firewall. The key is kept on the server in a file only it can read; it is never shown here.'),
      h('div', { class: 'row' }, h('span', { class: 'spacer' }), h('button', { onclick: () => clear(form) }, 'Cancel'), h('button', { class: 'primary', onclick: save }, o ? 'Save and apply' : 'Add IPSC system')),
      h('p', { class: 'muted small' }, 'Saving writes the configuration (a backup is kept); only what changes restarts.'),
      msg));
    showRole();
    form.scrollIntoView({ behavior: 'smooth' });
  }
  load();
  const timer = setInterval(() => { if (!form.firstChild) load(); }, 5000);
  return { leave: () => clearInterval(timer) };
}
// ----- D-STAR links -----
// Reflector links (one per module), connected and disconnected here; admins add, move, remove.
const PROTO_NAMES = { dextra: 'DExtra (XRF/XLX)', dplus: 'DPlus (REF)', dcs: 'DCS' };
function pageDstar(main) {
  const box = h('div');
  const form = h('div');
  add(main, box, form);
  let data = null;
  async function load() {
    try { data = await get('/dstar/links'); } catch (e) { fail(e); return; }
    draw();
  }
  async function act(fn, ok) {
    try { const r = await fn(); toast(ok, 'ok'); if (r && r.bridges_removed && r.bridges_removed.length) toast(`${ok}; removed cross bridge ${r.bridges_removed.join(', ')} (no other members left)`, 'ok'); } catch (e) { fail(e); }
    await Promise.all([load(), loadTopology()]);
  }
  function draw() {
    const rows = data.links.map((l) => {
      const bridges = [...(l.dstar_bridges || []).map(name => name + ' (D-STAR)'), ...l.cross_bridges];
      const mod = h('select', {}, [...'ABCDEFGHIJKLMNOPQRSTUVWXYZ'].map((c) => h('option', { value: c, selected: c === l.module ? 'selected' : null }, c)));
      return h('tr', {},
        h('td', {}, h('strong', {}, l.name), ' ', renameButton(l.name, 'the link', act), h('div', { class: 'muted small' }, PROTO_NAMES[l.protocol] || l.protocol)),
        h('td', {}, (l.reflector_name ? l.reflector_name + ' ' : ''), h('span', { class: 'muted mono small' }, l.reflector)),
        h('td', {}, can('admin') ? h('span', { class: 'row' }, mod, h('button', { class: 'small', onclick: () => { if (mod.value !== l.module) act(() => api('PUT', `/api/v1/dstar/links/${encodeURIComponent(l.name)}`, { module: mod.value }), `${l.name}: moved to module ${mod.value}`); } }, 'Move')) : h('strong', {}, l.module)),
        h('td', {}, stateBadge(l.state, l.enabled), l.echo_playback ? h('div', { class: 'small' }, 'Echo playback') : null),
        h('td', {}, bridges.length ? bridges.join(', ') : h('span', { class: 'muted' }, l.enabled ? 'none (listening only)' : 'none')),
        h('td', { class: 'actions' },
          can('operator') ? h('button', { class: 'small' + (l.enabled ? ' danger' : ''), onclick: () => act(() => api('PUT', `/api/v1/systems/${encodeURIComponent(l.name)}/enabled`, { enabled: !l.enabled }), `${l.name}: ${l.enabled ? 'disconnected' : 'connecting'}`) }, l.enabled ? 'Disconnect' : 'Connect') : null, ' ',
          can('admin') ? h('button', { class: 'ghost small danger', title: 'remove this link', onclick: () => { if (confirm(`Remove the link ${l.name} (module ${l.module} of ${l.reflector_name || l.reflector})? It also leaves its cross bridges.`)) act(() => api('DELETE', `/api/v1/dstar/links/${encodeURIComponent(l.name)}`), `${l.name}: removed`); } }, '✕') : null));
    });
    replace(box, h('section', { class: 'panel' },
      h('h2', {}, 'D-STAR reflector links', h('span', { class: 'muted' }, 'One link per reflector module; link several modules at once if needed.')),
      h('div', { class: 'scroll stack' }, table(['Link', 'Reflector', 'Module', 'State', 'Bridges', ''], rows, 'No D-STAR links yet.')),
      h('p', { class: 'muted small' }, 'Connecting, disconnecting, moving or adding a link saves the configuration and restarts that link only.'),
      can('admin') ? h('div', { class: 'row' }, h('button', { class: 'primary', onclick: newLink }, '+ Link a reflector module')) : null));
  }
  function newLink() {
    const msg = h('div');
    const q = h('input', { placeholder: 'XRF020, REF001, DCS001…', size: 18 });
    const results = h('div', { class: 'chips' });
    const chosen = h('div', { class: 'muted' }, 'No reflector chosen.');
    let pick = null;
    const manual = h('details', {}, h('summary', {}, 'Not in the list? Give its address'),
      h('div', { class: 'row' },
        h('select', { id: 'dproto' }, Object.entries(PROTO_NAMES).map(([v, l]) => h('option', { value: v }, l))),
        h('input', { id: 'daddr', placeholder: 'host or host:port', size: 26 })));
    const mod = h('select', {}, [...'ABCDEFGHIJKLMNOPQRSTUVWXYZ'].map((c) => h('option', { value: c }, c)));
    const call = h('input', { placeholder: 'as other links', size: 12, maxlength: 7 });
    const xb = h('select', {}, h('option', { value: '' }, 'none: listen only'), data.cross_bridges.map((b) => h('option', { value: b }, b)));
    async function search() {
      if (q.value.trim().length < 2) return;
      replace(results, h('span', { class: 'muted' }, 'Searching…'));
      try {
        const r = await get('/dstar/reflectors?q=' + encodeURIComponent(q.value.trim()));
        replace(results, r.reflectors.length ? r.reflectors.map((x) => h('button', { class: 'chip', onclick: () => { pick = x; replace(chosen, h('strong', {}, x.name), ` · ${PROTO_NAMES[x.protocol]} · `, h('span', { class: 'mono' }, x.address)); } }, x.name)) : h('span', { class: 'muted' }, 'No match.'));
      } catch (e) { replace(results, h('div', { class: 'msg bad' }, e.message)); }
    }
    q.addEventListener('keydown', (e) => { if (e.key === 'Enter') search(); });
    async function save() {
      const addr = manual.querySelector('#daddr').value.trim();
      const body = { module: mod.value, callsign: call.value.trim() || null, cross_bridge: xb.value || null };
      if (addr) Object.assign(body, { reflector: q.value.trim() || addr, address: addr, protocol: manual.querySelector('#dproto').value });
      else if (pick) body.reflector = pick.name;
      else { replace(msg, h('div', { class: 'msg bad' }, 'Search for a reflector and pick one, or give its address.')); return; }
      replace(msg, h('p', { class: 'muted' }, 'Linking…'));
      try {
        const r = await api('POST', '/api/v1/dstar/links', body);
        clear(form);
        toast(`${r.name}: linking to module ${body.module}`, 'ok');
        await Promise.all([load(), loadTopology()]);
        setTimeout(load, 4000);
      } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); }
    }
    replace(form, h('section', { class: 'panel' },
      h('h2', {}, 'Link a reflector module'),
      h('div', { class: 'form' },
        h('div', {}, h('strong', {}, 'Reflector'), h('div', { class: 'row' }, q, h('button', { onclick: search }, 'Search')), results, chosen, manual),
        h('label', { class: 'inline' }, 'Module ', mod),
        h('label', { class: 'inline' }, 'Station callsign ', call),
        h('label', { class: 'inline' }, 'Join cross bridge ', xb),
        h('p', { class: 'muted small' }, 'Each module is its own link, with its own local port and module letter. REF (DPlus) reflectors only accept registered callsigns.')),
      h('div', { class: 'row' }, h('span', { class: 'spacer' }), h('button', { onclick: () => clear(form) }, 'Cancel'), h('button', { class: 'primary', onclick: save }, 'Link')),
      msg));
    q.focus();
  }
  load();
  const timer = setInterval(() => { if (!form.firstChild) load(); }, 10000);
  return { leave: () => clearInterval(timer) };
}

// ----- announcements -----
// Text read aloud into DMR bridges, now or on a schedule (server time). Operators edit them.
const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
function daysText(d) {
  const s = [...d].sort().join(',');
  if (s === '0,1,2,3,4,5,6') return 'every day';
  if (s === '1,2,3,4,5') return 'weekdays';
  if (s === '0,6') return 'weekends';
  return [...d].sort().map((x) => DAYS[x]).join(' ');
}
function scheduleText(sc) {
  switch (sc.kind) {
    case 'manual': return 'Play now only';
    case 'once': return 'Once, ' + sc.at.replace('T', ' ');
    case 'daily': return `${daysText(sc.days)} at ${sc.time}`;
    case 'interval': return `Every ${sc.every_mins} min, ${sc.from}–${sc.to}, ${daysText(sc.days)}`;
    default: return sc.kind;
  }
}

function pageAnnouncements(main) {
  const box = h('div');
  const form = h('div');
  add(main, box, form);
  let data = null;
  const canEdit = () => can('operator');
  async function load() {
    try { data = await get('/announcements'); } catch (e) { fail(e); return; }
    draw();
  }
  async function play(a) {
    try { await api('POST', `/api/v1/announcements/${a.id}/play`); toast(`${a.name}: queued; it plays once its bridges are quiet`, 'ok'); setTimeout(load, 1500); } catch (e) { fail(e); }
  }
  async function toggle(a) {
    try { await api('PUT', `/api/v1/announcements/${a.id}`, { ...a, enabled: !a.enabled }); load(); } catch (e) { fail(e); }
  }
  async function del(a) {
    if (!confirm(`Delete the announcement "${a.name}"?`)) return;
    try { await api('DELETE', `/api/v1/announcements/${a.id}`); load(); } catch (e) { fail(e); }
  }
  function draw() {
    const d = data;
    const head = h('h2', {}, 'Announcements',
      d.system ? h('span', { class: 'badge ok' }, d.system) : h('span', { class: 'badge warn' }, 'no announce system running'),
      h('span', { class: 'muted' }, `Times are the server's (${d.timezone}).`));
    if (!d.available) {
      replace(box, h('section', { class: 'panel' }, head, h('p', { class: 'muted' }, 'Announcements need global.data_dir (where they are kept) and a system with mode = "announce" (see configs/example.toml).')));
      return;
    }
    const rows = d.items.map((a) => h('tr', {},
      h('td', {}, h('strong', {}, a.name), h('div', { class: 'muted small', title: a.text }, a.text.length > 90 ? a.text.slice(0, 90) + '…' : a.text)),
      h('td', {}, scheduleText(a.schedule)),
      h('td', {}, a.bridges.join(', ')),
      h('td', {}, a.enabled ? (a.next_ms ? dateTime(a.next_ms) : '—') : h('span', { class: 'badge' }, 'off')),
      h('td', {}, a.last_run_ms ? h('span', { title: a.last_result || '' }, dateTime(a.last_run_ms), h('div', { class: 'muted small' }, a.last_result || '')) : 'never'),
      canEdit() ? h('td', { class: 'actions' },
        h('button', { class: 'small', disabled: d.system ? null : 'disabled', onclick: () => play(a) }, '▶ Play now'), ' ',
        h('button', { class: 'small', onclick: () => edit(a) }, 'Edit'), ' ',
        h('button', { class: 'small', onclick: () => toggle(a) }, a.enabled ? 'Turn off' : 'Turn on'), ' ',
        h('button', { class: 'ghost small danger', onclick: () => del(a) }, '✕')) : h('td')));
    replace(box, h('section', { class: 'panel' }, head,
      h('div', { class: 'scroll stack' }, table(['Announcement', 'Schedule', 'Bridges', 'Next', 'Last played', ''], rows, 'No announcements yet.')),
      canEdit() ? h('div', { class: 'row' }, h('button', { class: 'primary', onclick: () => edit(null) }, '+ New announcement')) : null));
  }
  function edit(orig) {
    const d = data;
    const a = orig ? JSON.parse(JSON.stringify(orig)) : { name: '', text: '', bridges: [], enabled: true, schedule: { kind: 'daily', time: '19:00', days: [0, 1, 2, 3, 4, 5, 6] } };
    const msg = h('div');
    const name = h('input', { value: a.name, size: 40, maxlength: 60, placeholder: 'e.g. Net reminder' });
    const count = h('span', { class: 'muted small' });
    const text = h('textarea', { rows: 4, maxlength: d.max_text, placeholder: 'What to say, e.g. "The Tuesday night net starts in five minutes on this talkgroup."', oninput: () => { count.textContent = `${text.value.length} / ${d.max_text}`; } });
    text.value = a.text;
    count.textContent = `${text.value.length} / ${d.max_text}`;
    const bridges = h('div', { class: 'checks' }, d.bridges.map((b) => h('label', {}, h('input', { type: 'checkbox', value: b, checked: a.bridges.includes(b) ? 'checked' : null }), ' ', b)));
    const schedBox = h('div');
    const kind = h('select', { onchange: () => { a.schedule = defaults(kind.value); drawSched(); } },
      [['manual', 'Play now only'], ['once', 'Once'], ['daily', 'Daily / on certain days'], ['interval', 'Repeating']].map(([v, l]) => h('option', { value: v, selected: a.schedule.kind === v ? 'selected' : null }, l)));
    const enabled = h('input', { type: 'checkbox', checked: a.enabled ? 'checked' : null });
    function defaults(k) {
      const all = [0, 1, 2, 3, 4, 5, 6];
      if (k === 'once') { const t = new Date(Date.now() + 3600e3); t.setMinutes(0, 0, 0); const p = (n) => String(n).padStart(2, '0'); return { kind: k, at: `${t.getFullYear()}-${p(t.getMonth() + 1)}-${p(t.getDate())}T${p(t.getHours())}:00` }; }
      if (k === 'daily') return { kind: k, time: '19:00', days: all };
      if (k === 'interval') return { kind: k, every_mins: 60, from: '08:00', to: '22:00', days: all };
      return { kind: 'manual' };
    }
    function dayPicker(sc) {
      return h('div', { class: 'checks' }, DAYS.map((n, i) => h('label', {}, h('input', { type: 'checkbox', checked: sc.days.includes(i) ? 'checked' : null, onchange: (e) => { sc.days = sc.days.filter((x) => x !== i); if (e.target.checked) sc.days.push(i); } }), ' ', n)));
    }
    function drawSched() {
      const sc = a.schedule;
      if (sc.kind === 'manual') replace(schedBox, h('p', { class: 'muted' }, 'Only when someone presses Play now.'));
      else if (sc.kind === 'once') replace(schedBox, h('label', {}, 'At ', h('input', { type: 'datetime-local', value: sc.at, onchange: (e) => { sc.at = e.target.value.slice(0, 16); } })), h('p', { class: 'muted' }, 'It turns itself off after playing.'));
      else if (sc.kind === 'daily') replace(schedBox, h('label', {}, 'At ', h('input', { type: 'time', value: sc.time, onchange: (e) => { sc.time = e.target.value; } })), dayPicker(sc));
      else replace(schedBox,
        h('div', { class: 'row' },
          h('label', {}, 'Every ', h('input', { type: 'number', min: d.min_every_mins, max: 1440, value: sc.every_mins, size: 5, onchange: (e) => { sc.every_mins = Number(e.target.value); } }), ' minutes'),
          h('label', {}, ' from ', h('input', { type: 'time', value: sc.from, onchange: (e) => { sc.from = e.target.value; } })),
          h('label', {}, ' to ', h('input', { type: 'time', value: sc.to, onchange: (e) => { sc.to = e.target.value; } }))),
        dayPicker(sc));
    }
    const player = h('audio', { controls: 'controls', class: 'hidden' });
    async function preview() {
      replace(msg, h('p', { class: 'muted' }, 'Making the preview…'));
      try {
        const r = await fetch('/api/v1/announcements/preview', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json', 'X-OLU-CSRF': '1' }, body: JSON.stringify({ text: text.value }) });
        if (!r.ok) { let m = r.statusText; try { m = (await r.json()).error || m; } catch (_) { /* text */ } throw new Error(m); }
        const blob = await r.blob();
        if (player.src) URL.revokeObjectURL(player.src);
        player.src = URL.createObjectURL(blob);
        player.classList.remove('hidden');
        clear(msg);
        player.play().catch(() => {});
      } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); }
    }
    async function save() {
      const body = { ...a, name: name.value, text: text.value, enabled: enabled.checked, bridges: [...bridges.querySelectorAll('input:checked')].map((x) => x.value) };
      delete body.next_ms;
      try {
        if (orig) await api('PUT', `/api/v1/announcements/${orig.id}`, body);
        else await api('POST', '/api/v1/announcements', body);
        clear(form);
        toast(`${body.name}: saved`, 'ok');
        load();
      } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); }
    }
    drawSched();
    replace(form, h('section', { class: 'panel' },
      h('h2', {}, orig ? 'Edit announcement' : 'New announcement'),
      h('div', { class: 'form' },
        h('label', {}, 'Name', name),
        h('label', {}, 'Text to read', text, count),
        h('div', {}, h('strong', {}, 'Bridges'), h('p', { class: 'muted small' }, 'Every active member of each bridge hears it, on its own talkgroup and slot; cross-mode members (D-STAR, AllStar) through their transcoder.'), bridges),
        h('div', {}, h('strong', {}, 'When '), kind, schedBox),
        h('label', { class: 'inline' }, enabled, ' Enabled')),
      h('div', { class: 'row' }, h('button', { onclick: preview }, 'Preview'), player, h('span', { class: 'spacer' }), h('button', { onclick: () => clear(form) }, 'Cancel'), h('button', { class: 'primary', onclick: save }, 'Save')),
      h('p', { class: 'muted' }, d.tone ? 'A short attention tone plays first. ' : '', 'It waits until its bridges have been quiet for a few seconds.'),
      msg));
    form.scrollIntoView({ behavior: 'smooth' });
  }
  load();
  const timer = setInterval(() => { if (!form.firstChild) load(); }, 15000);
  return { leave: () => clearInterval(timer) };
}

// ----- weather alerts -----
// Areas of each weather system: what is in effect, and (admins) the areas themselves, found by
// city and state, with the talkgroup each is read on and the DMR bridge that carries it.
// The map: our own, small. OpenStreetMap tiles, the NOAA radar mosaic over them, and the outline
// of each area, all fetched by the browser. Web Mercator, 256 px tiles.
const RADAR = 'https://opengeo.ncep.noaa.gov/geoserver/conus/conus_bref_qcd/ows';
const NWS = 'https://api.weather.gov';
const merc = (lon, lat) => { const r = Math.min(85, Math.max(-85, lat)) * Math.PI / 180; return [(lon + 180) / 360, (1 - Math.log(Math.tan(r) + 1 / Math.cos(r)) / Math.PI) / 2]; };
const zoneShapes = {};
/// The outline of an NWS zone as rings of map points; null when it cannot be had.
function zoneShape(id) {
  if (!zoneShapes[id]) {
    zoneShapes[id] = fetch(`${NWS}/zones/${id[2] === 'C' ? 'county' : 'forecast'}/${encodeURIComponent(id)}`).then((r) => (r.ok ? r.json() : Promise.reject(new Error(r.status)))).then((j) => {
      const polys = (g) => (!g ? [] : g.type === 'Polygon' ? [g.coordinates] : g.type === 'MultiPolygon' ? g.coordinates : (g.geometries || []).flatMap(polys));
      return polys(j.geometry).flatMap((p) => p.map((ring) => ring.map(([x, y]) => merc(x, y))));
    }).catch(() => { setTimeout(() => { delete zoneShapes[id]; }, 290000); return null; }); // asked again after a while, not at every update
  }
  return zoneShapes[id];
}
function radarMap() {
  const tiles = h('div', { class: 'map-tiles' }), radar = h('div', { class: 'map-radar' }), shapes = sv('svg', { class: 'map-shapes' });
  const view = h('div', { class: 'map', tabindex: 0, role: 'application', 'aria-label': 'Weather radar map. Arrow keys move it, plus and minus zoom.' }, tiles, radar, shapes,
    h('div', { class: 'map-zoom' }, h('button', { type: 'button', title: 'Zoom in', onclick: () => zoom(1) }, '+'), h('button', { type: 'button', title: 'Zoom out', onclick: () => zoom(-1) }, '−')),
    h('div', { class: 'map-credit' }, '© ', h('a', { href: 'https://www.openstreetmap.org/copyright', target: '_blank', rel: 'noopener' }, 'OpenStreetMap'), ' · Radar: NOAA/NWS'));
  const status = h('span', { class: 'muted small' });
  let c = merc(-96, 38), z = 4, areas = [], stations = [], timer = null, seq = 0;
  const size = () => 256 * 2 ** z;
  const origin = () => [c[0] * size() - view.clientWidth / 2, c[1] * size() - view.clientHeight / 2];
  function draw() {
    const W = view.clientWidth, H = view.clientHeight;
    if (!W) return;
    const [ox, oy] = origin(), n = 2 ** z, want = new Set();
    for (let x = Math.floor(ox / 256); x * 256 < ox + W; x++) {
      for (let y = Math.max(0, Math.floor(oy / 256)); y * 256 < oy + H && y < n; y++) {
        const key = `${z}/${x}/${y}`;
        want.add(key);
        let img = [...tiles.children].find((t) => t.dataset.key === key);
        if (!img) { img = h('img', { alt: '', draggable: 'false', 'data-key': key, referrerpolicy: 'origin', src: `https://tile.openstreetmap.org/${z}/${((x % n) + n) % n}/${y}.png` }); tiles.append(img); }
        img.style.transform = `translate(${Math.round(x * 256 - ox)}px, ${Math.round(y * 256 - oy)}px)`;
      }
    }
    for (const t of [...tiles.children]) if (!want.has(t.dataset.key)) t.remove();
    for (const r of radar.children) place(r, ox, oy);
    shapes.setAttribute('viewBox', `0 0 ${W} ${H}`);
    const at = ([x, y]) => [(x * size() - ox).toFixed(1), (y * size() - oy).toFixed(1)];
    replace(shapes, areas.map((a) => a.rings.map((ring) => sv('path', { class: a.alert ? 'hit' : '', d: 'M' + ring.map(([x, y]) => `${(x * size() - ox).toFixed(1)} ${(y * size() - oy).toFixed(1)}`).join('L') + 'Z' }))),
      stations.map((p) => { const [x, y] = at(p.at); return sv('g', { class: 'station' }, sv('circle', { cx: x, cy: y, r: 6 }), sv('text', { x: Number(x) + 10, y: Number(y) + 4 }, p.callsign)); }));
  }
  /// A radar picture stays where it belongs while the map moves under it.
  function place(img, ox, oy) {
    const k = size() / Number(img.dataset.size);
    img.style.transform = `translate(${Number(img.dataset.x) * k - ox}px, ${Number(img.dataset.y) * k - oy}px) scale(${k})`;
  }
  function loadRadar() {
    const W = view.clientWidth, H = view.clientHeight;
    if (!W) return;
    const [ox, oy] = origin(), mine = ++seq, E = 20037508.342789244;
    const m = (p) => (p / size() * 2 - 1) * E;
    const q = new URLSearchParams({ service: 'WMS', version: '1.1.1', request: 'GetMap', layers: 'conus_bref_qcd', styles: '', format: 'image/png', transparent: 'true', srs: 'EPSG:3857', width: W, height: H, bbox: [m(ox), -m(oy + H), m(ox + W), -m(oy)].join(','), _: Math.floor(Date.now() / 120000) });
    const img = h('img', { alt: '', draggable: 'false', 'data-x': ox, 'data-y': oy, 'data-size': size(), width: W, height: H });
    img.onload = () => { if (mine !== seq) return; replace(radar, img); place(img, ...origin()); status.textContent = `Radar loaded ${clock(Date.now())}, refreshed every 5 minutes`; };
    img.onerror = () => { if (mine === seq) status.textContent = 'The radar picture could not be loaded; trying again in 5 minutes'; };
    img.src = `${RADAR}?${q}`;
  }
  const settle = () => { clearTimeout(timer); timer = setTimeout(loadRadar, 350); };
  function move(dx, dy) { c = [(c[0] - dx / size() + 1) % 1, Math.min(1, Math.max(0, c[1] - dy / size()))]; draw(); settle(); }
  function zoom(d) { const to = Math.min(12, Math.max(3, z + d)); if (to !== z) { z = to; draw(); settle(); } }
  function fit(rings) {
    const p = rings.flat();
    if (!p.length || !view.clientWidth) return;
    let x0 = 1, x1 = 0, y0 = 1, y1 = 0;
    for (const [x, y] of p) { x0 = Math.min(x0, x); x1 = Math.max(x1, x); y0 = Math.min(y0, y); y1 = Math.max(y1, y); }
    c = [(x0 + x1) / 2, (y0 + y1) / 2];
    // Room around it, to see weather coming.
    z = Math.min(8, Math.max(3, Math.floor(Math.log2(Math.min(view.clientWidth / (x1 - x0), view.clientHeight / (y1 - y0)) / 256 / 1.6))));
    draw(); settle();
  }
  let drag = null;
  view.addEventListener('pointerdown', (e) => { if (e.button || e.target.closest('button, a')) return; drag = [e.clientX, e.clientY]; view.setPointerCapture(e.pointerId); });
  view.addEventListener('pointermove', (e) => { if (!drag) return; move(e.clientX - drag[0], e.clientY - drag[1]); drag = [e.clientX, e.clientY]; });
  for (const t of ['pointerup', 'pointercancel']) view.addEventListener(t, () => { drag = null; });
  view.addEventListener('dblclick', (e) => { if (!e.target.closest('button, a')) zoom(1); });
  view.addEventListener('keydown', (e) => {
    const k = { ArrowLeft: [80, 0], ArrowRight: [-80, 0], ArrowUp: [0, 80], ArrowDown: [0, -80] }[e.key];
    if (k) { e.preventDefault(); move(...k); } else if (e.key === '+' || e.key === '=') zoom(1); else if (e.key === '-') zoom(-1);
  });
  const resized = new ResizeObserver(() => { draw(); settle(); });
  resized.observe(view);
  const every = setInterval(loadRadar, 300000);
  return { view, status, fit, setAreas(a) { areas = a; draw(); }, setStations(a) { stations = a; draw(); }, leave() { resized.disconnect(); clearInterval(every); clearTimeout(timer); } };
}

function pageWeather(main) {
  const box = h('div');
  const mapBox = h('section', { class: 'panel map-panel' });
  mapBox.hidden = true;
  add(main, box, mapBox);
  const map = radarMap();
  const jump = h('div', { class: 'row' }), heard = h('div', { class: 'row' });
  add(mapBox, h('h2', {}, 'Radar', map.status), jump, heard, map.view,
    h('div', { class: 'row small muted map-key' }, 'Lighter rain', h('span', { class: 'rain' }), 'Heavier rain'));
  // Areas on the map: outlines are fetched once, colours follow the alerts.
  let mapKey = '', shown = '', again = null, watched = 0, stations = [];
  const showMap = () => { mapBox.hidden = !watched && !stations.length; };
  // Stations that sent a position (D-PRS sources with show_on_map): logged-in users, and guests with public_map.
  async function updateStations() {
    if (guest() ? !S.me.positions : !S.me.auth) return;
    let list;
    try { list = await get('/positions'); } catch (_) { return; }
    const first = !stations.length && !watched;
    stations = list.map((p) => ({ ...p, at: merc(p.longitude, p.latitude) })).sort((a, b) => b.time_unix_ms - a.time_unix_ms);
    showMap();
    map.setStations(stations);
    replace(heard, stations.length ? h('span', { class: 'muted small' }, 'Stations:') : null,
      stations.map((p) => h('button', { type: 'button', class: 'chip', title: 'Show on the map', onclick: () => { shown = ''; map.fit([[p.at]]); } }, `${p.callsign} · ${p.mode} · ${clock(p.time_unix_ms)}`)));
    if (first && stations.length) map.fit([stations.map((p) => p.at)]);
  }
  updateStations();
  const stationTimer = setInterval(updateStations, 30000);
  async function updateMap() {
    const areas = wxNames().flatMap((n) => (S.systems[n] && Array.isArray(S.systems[n].clients) ? S.systems[n].clients : [])).filter((a) => Array.isArray(a.zones) && a.zones.length);
    const key = JSON.stringify(areas.map((a) => [a.area, a.zones, !!(a.alerts || []).length]));
    if (key === mapKey) return;
    mapKey = key;
    watched = areas.length;
    showMap();
    const got = await Promise.all(areas.map(async (a) => {
      const county = a.zones.filter((zone) => zone[2] === 'C');
      const outline = async (zones) => (await Promise.all(zones.map(zoneShape))).filter(Boolean).flat();
      // The county's outline; the forecast zones' when the service has none to give.
      let rings = await outline(county.length ? county : a.zones);
      if (!rings.length && county.length) rings = await outline(a.zones.filter((zone) => !county.includes(zone)));
      return { name: a.area, rings, alert: !!(a.alerts || []).length };
    }));
    if (key !== mapKey) return;
    map.setAreas(got);
    const known = got.filter((a) => a.rings.length);
    const go = (a) => { shown = a.name; map.fit(a.rings); marks(); };
    const all = { name: 'All areas', rings: known.flatMap((a) => a.rings) };
    const marks = () => replace(jump, [...known, ...(known.length > 1 ? [all] : [])].map((a) => h('button', { type: 'button', class: 'chip' + (a.name === shown ? ' sel' : ''), onclick: () => go(a) }, a.name)));
    marks();
    if (known.length && !known.some((a) => a.name === shown) && shown !== all.name) go(known.find((a) => a.alert) || known[0]);
    clearTimeout(again);
    if (known.length < got.length) again = setTimeout(() => { mapKey = ''; updateMap().catch(() => {}); }, 300000);
  }
  // The full text of an alert, fetched from the weather service when asked for.
  const texts = {};
  function alertView(a) {
    const key = a.id || a.event;
    const t = texts[key];
    return h('div', { class: 'wx-alert ' + (a.severity || 'unknown') },
      h('div', { class: 'row' }, h('strong', {}, a.event), h('span', { class: 'badge ' + (['severe', 'extreme'].includes(a.severity) ? 'bad' : 'warn') }, a.severity || 'unknown'),
        a.until ? h('span', { class: 'muted small' }, 'until ' + new Date(a.until).toLocaleString([], { weekday: 'short', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' })) : null),
      a.headline ? h('p', {}, a.headline) : null,
      t ? h('div', { class: 'wx-text' }, t) : null,
      a.id ? h('button', { type: 'button', class: 'small', onclick: async () => {
        if (t) { delete texts[key]; update(true); return; }
        texts[key] = 'Loading…'; update(true);
        try {
          const r = await fetch(`${NWS}/alerts/${encodeURIComponent(a.id)}`);
          if (!r.ok) throw new Error();
          const p = (await r.json()).properties || {};
          texts[key] = [p.description, p.instruction].filter(Boolean).join('\n\n') || 'The weather service gives no further text.';
        } catch (_) { texts[key] = 'The weather service did not answer. Try again in a moment.'; }
        update(true);
      } }, t ? 'Hide full alert' : 'Read full alert') : null);
  }
  const wxNames = () => {
    const topo = ((S.topology && S.topology.systems) || []).filter((x) => x.mode === 'weather').map((x) => x.name);
    return [...new Set([...topo, ...Object.keys(S.systems).filter((n) => S.systems[n].mode === 'weather')])].sort();
  };
  const editing = {};
  function liveCards(name) {
    const st = S.systems[name];
    const areas = st && Array.isArray(st.clients) ? st.clients : [];
    if (!areas.length) return h('p', { class: 'muted' }, isUp(st && st.state) ? 'Waiting for the first answer from the weather service.' : 'No areas.');
    // With the service unreachable an empty list is no all-clear.
    const sure = st && !/unreachable/.test(st.state || '');
    return h('div', { class: 'tgcards' }, areas.map((a, i) => {
      const n = (a.alerts || []).length;
      return h('div', { class: 'card' },
        h('div', { class: 'card-top' }, h('strong', {}, a.area), h('span', { class: 'spacer' }), h('span', { class: 'badge ' + (n ? 'bad' : sure ? 'ok' : 'warn') }, n ? `${n} alert${n === 1 ? '' : 's'}` : sure ? 'No alerts' : 'Unknown')),
        h('div', { class: 'muted small' }, `Read out on DMR talkgroup ${a.tg}, slot ${a.ts}`),
        Array.isArray(a.calls) && a.calls.length ? h('div', { class: 'small wx-calls' }, a.calls.map((c, j) => h('div', { class: 'row' },
          h('span', {}, `Calls ${c.exten} (${c.kind === 'page' ? 'page group' : 'phone'})`),
          h('span', { class: 'muted' }, c.last ? `last: ${c.last.result}, ${ago(c.last.at_unix_ms)}` : 'not called yet'),
          can('admin') ? h('button', { type: 'button', class: 'small', onclick: (e) => testCall(name, i, j, e.target) }, 'Test call') : null))) : null,
        (a.alerts || []).map(alertView));
    }));
  }
  async function testCall(name, area, call, btn) {
    if (!confirm('Call this number now with a short test message?')) return;
    btn.disabled = true;
    btn.textContent = 'Calling…';
    try {
      const r = await api('POST', `/api/v1/weather/${encodeURIComponent(name)}/test-call`, { area, call });
      toast(`Test call: ${r.result}`, r.result === 'answered' ? 'ok' : 'bad');
    } catch (e) { fail(e); }
    btn.disabled = false;
    btn.textContent = 'Test call';
  }
  let drawn = '';
  function update(force) {
    const names = wxNames();
    updateMap().catch(() => {});
    const key = JSON.stringify([names, Object.keys(editing), names.map((n) => S.systems[n] && [S.systems[n].state, S.systems[n].clients])]);
    if (force !== true && key === drawn && !Object.keys(editing).length) return;
    drawn = key;
    if (!names.length) {
      replace(box, h('section', { class: 'panel' }, h('h2', {}, 'Weather alerts'),
        h('p', { class: 'muted' }, guest() ? 'This network does not watch any weather alerts.' : 'No weather system is configured. Add a system with mode = "weather" (see configs/example.toml), then edit its areas here.')));
      return;
    }
    replace(box, names.map((n) => {
      const st = S.systems[n];
      return h('section', { class: 'panel' },
        h('h2', {}, n, stateBadge(st ? st.state : '')),
        editing[n] ? editing[n].el : liveCards(n),
        can('admin') && !editing[n] ? h('div', { class: 'row' }, h('button', { onclick: () => edit(n) }, 'Edit areas')) : null);
    }));
  }
  async function edit(name) {
    let item, trunks;
    try {
      [item, trunks] = await Promise.all([get(`/config/items/system/${encodeURIComponent(name)}`), get('/weather/pbx/trunks')]);
    } catch (e) { fail(e); return; }
    const areas = (item.area || []).map((a) => ({ name: a.name, zones: (a.zones || []).join(', '), tg: a.tg, ts: a.ts || 1, also: null, calls: (a.call || []).map((c) => ({ ...c })) }));
    const trunkKey = (c) => `${c.system}/${c.trunk}`;
    function callsCell(a) {
      if (!trunks.length) return h('span', { class: 'muted small', title: 'Add a [[system.trunk]] to a plain iax2 system to call a PBX' }, 'no PBX trunk');
      return h('div', {},
        a.calls.map((c, j) => h('div', { class: 'row' },
          trunks.length > 1 ? h('select', { onchange: (e) => { const t = trunks.find((x) => trunkKey(x) === e.target.value); c.system = t.system; c.trunk = t.trunk; } }, trunks.map((t) => h('option', { value: trunkKey(t), selected: trunkKey(t) === trunkKey(c) ? 'selected' : null }, trunkKey(t)))) : null,
          h('input', { value: c.exten || '', size: 7, placeholder: 'number', title: 'page group or extension to dial', onchange: (e) => { c.exten = e.target.value.trim(); } }),
          h('select', { onchange: (e) => { c.kind = e.target.value; } }, [['page', 'page group'], ['phone', 'phone (rings)']].map(([v, t]) => h('option', { value: v, selected: c.kind === v ? 'selected' : null }, t))),
          h('button', { class: 'ghost small danger', title: 'stop calling this number', onclick: () => { a.calls.splice(j, 1); draw(); } }, '✕'))),
        h('button', { class: 'small', onclick: () => { a.calls.push({ system: trunks[0].system, trunk: trunks[0].trunk, exten: '', kind: 'page' }); draw(); } }, 'Add a number'));
    }
    const el = h('div');
    const rows = h('tbody');
    const msg = h('div');
    const found = h('div');
    const q = h('input', { placeholder: 'City, ST or ZIP code', size: 28, onkeydown: (e) => { if (e.key === 'Enter') search(); } });
    const dmr = () => ((S.topology && S.topology.systems) || []).filter((x) => x.family === 'dmr' && x.name !== name && !['weather', 'echo'].includes(x.mode));
    // The slot choice for a new bridge that means both.
    const BOTH = 0;
    // The DMR bridges with a member on this talkgroup.
    const carriers = (tg) => ((S.topology && S.topology.bridges) || []).filter((b) => b.kind === 'bridge' && b.members.some((m) => Number(m.split(':')[2]) === Number(tg)));
    function carriedBy(a) {
      const bs = carriers(a.tg);
      if (bs.length) return h('span', {}, bs.map((b) => b.name).join(', '), h('div', { class: 'muted small' }, bs[0].members.filter((m) => memberSystem(m) !== name).join(', ')));
      if (!a.tg) return h('span', { class: 'muted' }, 'set a talkgroup');
      if (!a.also) a.also = dmr().filter((x) => x.mode === 'master').map((x) => ({ system: x.name, ts: BOTH }));
      return h('div', {}, h('span', { class: 'muted' }, 'New bridge, heard on:'),
        dmr().map((x) => {
          const cur = a.also.find((y) => y.system === x.name);
          return h('div', { class: 'row' },
            h('label', {}, h('input', { type: 'checkbox', checked: !!cur, onchange: (e) => { a.also = a.also.filter((y) => y.system !== x.name); if (e.target.checked) a.also.push({ system: x.name, ts: x.mode === 'master' ? BOTH : Number(a.ts) || 1 }); draw(); } }), ' ', x.name),
            cur ? h('select', { onchange: (e) => { cur.ts = Number(e.target.value); } }, [BOTH, 1, 2].map((t) => h('option', { value: t, selected: cur.ts === t ? 'selected' : null }, t === BOTH ? 'TS1 + TS2' : 'TS' + t))) : null);
        }));
    }
    function draw() {
      clear(rows);
      areas.forEach((a, i) => rows.append(h('tr', {},
        h('td', {}, h('input', { value: a.name, size: 24, title: 'spoken before each alert', onchange: (e) => { a.name = e.target.value; } })),
        h('td', {}, h('input', { value: a.zones, size: 22, class: 'mono', title: 'NWS county (XXC000) and forecast (XXZ000) zones', onchange: (e) => { a.zones = e.target.value; } })),
        h('td', {}, h('input', { type: 'number', min: 1, value: a.tg || '', size: 7, onchange: (e) => { a.tg = Number(e.target.value); a.also = null; draw(); } })),
        h('td', {}, h('select', { onchange: (e) => { a.ts = Number(e.target.value); draw(); } }, [1, 2].map((t) => h('option', { value: t, selected: a.ts === t ? 'selected' : null }, 'TS' + t)))),
        h('td', {}, carriedBy(a)),
        h('td', {}, callsCell(a)),
        h('td', {}, h('button', { class: 'ghost small danger', title: 'remove this area', onclick: () => { areas.splice(i, 1); draw(); } }, '✕')))));
    }
    async function search() {
      const text = q.value.trim();
      if (text.length < 2) return;
      replace(found, h('p', { class: 'muted' }, 'Searching…'));
      try {
        const r = await get(`/weather/lookup?system=${encodeURIComponent(name)}&q=${encodeURIComponent(text)}`);
        if (!r.places.length) { replace(found, h('p', { class: 'muted' }, 'Nothing found. Try "City, ST" or a ZIP code.')); return; }
        replace(found, table(['Place', 'County', 'Zones', ''], r.places.map((p) => h('tr', {},
          h('td', {}, p.place),
          h('td', {}, p.county ? `${p.county}, ${p.state}` : p.state),
          h('td', { class: 'mono' }, `${p.county_zone} ${p.forecast_zone}`),
          h('td', {}, h('button', { class: 'small', onclick: () => {
            const used = new Set(areas.map((a) => Number(a.tg)));
            areas.push({ name: p.county ? `${p.county} County` : p.city, zones: `${p.county_zone}, ${p.forecast_zone}`, tg: 0, ts: 1, also: null, calls: [] });
            replace(found, h('p', { class: 'muted' }, `Added ${p.county || p.city}: set its talkgroup${used.size ? ' (in use: ' + [...used].filter(Boolean).join(', ') + ')' : ''}, then save.`));
            draw();
          } }, 'Add'))))));
      } catch (e) { replace(found, h('div', { class: 'msg bad' }, e.message)); }
    }
    async function save() {
      const body = { areas: areas.map((a) => ({ name: a.name.trim(), zones: String(a.zones).split(/[\s,]+/).filter(Boolean), tg: Number(a.tg), ts: Number(a.ts), also: carriers(a.tg).length ? [] : (a.also || []).flatMap((x) => (x.ts === BOTH ? [1, 2] : [x.ts]).map((ts) => ({ system: x.system, ts }))), calls: a.calls })) };
      if (body.areas.some((a) => !a.tg)) { replace(msg, h('div', { class: 'msg bad' }, 'Every area needs a talkgroup.')); return; }
      if (body.areas.some((a) => a.calls.some((c) => !c.exten))) { replace(msg, h('div', { class: 'msg bad' }, 'Every number to call needs a number.')); return; }
      if (!confirm(`Save the areas of ${name}? The configuration is saved; only what changes restarts.`)) return;
      try {
        const r = await api('PUT', `/api/v1/weather/${encodeURIComponent(name)}`, body);
        await Promise.all([loadCore(), loadTopology(), loadWarnings()]);
        delete editing[name];
        update();
        toast(`${name}: areas saved`, 'ok');
        if ((r.warnings && r.warnings.length) || (r.restart_required && r.restart_required.length)) add(box, report(r, 'Saved.'));
      } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); }
    }
    draw();
    replace(el,
      h('div', { class: 'scroll' }, h('table', { class: 'edit' }, h('thead', {}, h('tr', {}, ['Area (spoken)', 'NWS zones', 'Talkgroup', 'Slot', 'Carried by', 'Also call', ''].map((c) => h('th', {}, c)))), rows)),
      h('h3', {}, 'Add an area'),
      h('div', { class: 'row' }, q, h('button', { onclick: search }, 'Find zones')),
      found,
      h('div', { class: 'row' }, h('span', { class: 'spacer' }), h('button', { onclick: () => { delete editing[name]; update(); } }, 'Cancel'), h('button', { class: 'primary', onclick: save }, 'Save and apply')),
      h('p', { class: 'muted' }, 'A talkgroup no bridge carries gets a new DMR bridge with the systems ticked. Removing an area takes the weather system off its bridge. Saving writes the configuration file (a backup is kept); only what changes restarts.'),
      msg);
    editing[name] = { el };
    update();
  }
  loadTopology().then(update).catch(fail);
  update();
  return { update: () => { if (!Object.keys(editing).length) update(); }, leave() { clearTimeout(again); clearInterval(stationTimer); map.leave(); } };
}

// ----- routing -----
const PASS_KINDS = { dmr: 'bridge', m17: 'm17_bridge', ysf: 'ysf_bridge', dstar: 'dstar_bridge', nxdn: 'nxdn_bridge', p25: 'p25_bridge', analog: 'analog_bridge' };
const KIND_NAMES = { bridge: 'DMR bridge', m17_bridge: 'M17 bridge', ysf_bridge: 'YSF bridge', dstar_bridge: 'D-STAR bridge', nxdn_bridge: 'NXDN bridge', p25_bridge: 'P25 bridge', analog_bridge: 'Analog bridge', cross_bridge: 'Cross-mode bridge' };
// "MASTER:2:31340" -> "MASTER TS2 TG 31340"; "bridge:CLUBNET:31340" -> "CLUBNET TG 31340"; "XRF020:D" -> "XRF020 D".
function memberLabel(m) {
  const p = m.split(':');
  if (p[0] === 'bridge' && p.length === 3) return `${p[1]} TG ${p[2]}`;
  if (p.length === 3 && /^[12]$/.test(p[1])) return `${p[0]} TS${p[1]} TG ${p[2]}`;
  return p.join(' ');
}

// A bridge's name with its local talkgroup: "NC TAC TG 31370". Local is the number used on this server's
// own masters; the other side of a link may use another one.
function bridgeTitle(b) {
  const tgs = b.members.map((m) => m.split(':')).filter((p) => p.length === 3 && (p[0] === 'bridge' || /^[12]$/.test(p[1])) && /^\d+$/.test(p[2]));
  const own = tgs.find((p) => p[0] === 'bridge' || ((S.topology.systems.find((s) => s.name === p[0]) || {}).mode === 'master')) || tgs[0];
  return own ? `${b.name} TG ${own[2]}` : b.name;
}

const NARROW = window.matchMedia('(max-width: 720px)');
const narrow = () => NARROW.matches;

function memberSystem(m) { return m.split(':')[0]; }
function memberRoom(m) { const i = m.indexOf(':'); return i < 0 ? '' : m.slice(i + 1); }

function pageRouting(main) {
  const graphBox = h('div', { class: 'graph' });
  const side = h('div');
  const test = h('div');
  let sel = null; // {kind, name} or {system}
  add(main,
    h('section', { class: 'panel' }, h('h2', {}, 'Routing', h('span', { class: 'muted' }, narrow() ? 'Tap a system or a bridge to see its links.' : 'Systems on the left, bridges on the right. Select one to see its links.')), graphBox,
      h('div', { class: 'legend' },
        h('span', {}, h('span', { class: 'sw up' }), 'system up'), h('span', {}, h('span', { class: 'sw down' }), 'not up'), h('span', {}, h('span', { class: 'sw off' }), 'disabled'),
        h('span', {}, h('span', { class: 'sw br' }), 'same-mode bridge'), h('span', {}, h('span', { class: 'sw xc' }), 'cross-mode (transcoded)'))),
    h('div', { class: 'grid g2' }, h('section', { class: 'panel' }, side), guest() ? null : h('section', { class: 'panel' }, h('h2', {}, 'Route test'), test)));

  // Phones: a list of bridges with their members instead of the graph.
  function drawList(systems, bridges) {
    const pick = (fn) => { fn(); side.scrollIntoView({ behavior: 'smooth', block: 'start' }); };
    const sysState = Object.fromEntries(systems.map((s) => [s.name, !s.enabled ? 'off' : s.up ? 'on' : 'down']));
    replace(graphBox, h('div', { class: 'mlist' },
      h('h3', {}, 'Systems'),
      h('div', { class: 'chips' }, systems.map((s) => h('button', { class: 'chip sysbtn ' + sysState[s.name] + (sel && sel.system === s.name ? ' sel' : ''), onclick: () => pick(() => { sel = { system: s.name }; draw(); showSystem(s); }) }, s.name))),
      h('h3', {}, 'Bridges'),
      bridges.map((b) => h('button', { class: 'mrow' + (b.kind === 'cross_bridge' ? ' xc' : '') + (sel && sel.kind === b.kind && sel.name === b.name ? ' sel' : ''), onclick: () => pick(() => { sel = { kind: b.kind, name: b.name }; draw(); showBridge(b); }) },
        h('div', {}, h('strong', {}, bridgeTitle(b)), ' ', h('span', { class: 'muted small' }, KIND_NAMES[b.kind] || b.kind)),
        h('div', { class: 'chips' }, b.members.map((m) => h('span', { class: 'chip ' + (sysState[memberSystem(m)] || '') }, memberLabel(m))))))));
  }

  function draw() {
    const topo = S.topology;
    if (!topo) return;
    const systems = [...topo.systems].sort((a, b) => (a.family + a.name).localeCompare(b.family + b.name));
    const bridges = topo.bridges;
    if (narrow()) { drawList(systems, bridges); return; }
    const rowH = 46, top = 16;
    const H = Math.max(systems.length, bridges.length, 1) * rowH + top * 2;
    const W = 900, sx = 20, sw = 230, bx = 560, bw = 300;
    const ys = {}, yb = {};
    const sStep = Math.max(rowH, (H - top * 2) / Math.max(systems.length, 1));
    const bStep = Math.max(rowH, (H - top * 2) / Math.max(bridges.length, 1));
    systems.forEach((s, i) => { ys[s.name] = top + i * sStep + sStep / 2; });
    bridges.forEach((b, i) => { yb[b.kind + '/' + b.name] = top + i * bStep + bStep / 2; });
    const svgEl = sv('svg', { width: W, height: H, viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': 'Routing graph' });
    const edges = sv('g'), nodes = sv('g');
    for (const b of bridges) {
      const key = b.kind + '/' + b.name;
      // One edge per system and bridge, labelled with the system's rooms in it.
      const bySys = new Map();
      for (const m of b.members) {
        const sys = memberSystem(m);
        if (!bySys.has(sys)) bySys.set(sys, []);
        if (memberRoom(m)) bySys.get(sys).push(memberRoom(m));
      }
      for (const [sys, rooms] of bySys) {
        if (ys[sys] === undefined) continue;
        const y1 = ys[sys], y2 = yb[key];
        const hl = sel && ((sel.kind === b.kind && sel.name === b.name) || sel.system === sys);
        edges.append(sv('path', { d: `M${sx + sw},${y1} C${sx + sw + 140},${y1} ${bx - 140},${y2} ${bx},${y2}`, class: hl ? 'hl' : '' }, sv('title', {}, `${sys}${rooms.length ? ' ' + rooms.join(', ') : ''} — ${b.name}`)));
        if (rooms.length && hl) edges.append(sv('text', { x: bx - 8, y: y2 + (y1 < y2 ? -6 : 14), 'text-anchor': 'end', class: 'sub' }, rooms.join(', ')));
      }
    }
    for (const s of systems) {
      const cls = 'sys ' + (!s.enabled ? 'off' : s.up ? 'up' : 'down') + (sel && sel.system === s.name ? ' sel' : '');
      nodes.append(sv('g', { class: cls, onclick: () => { sel = { system: s.name }; draw(); showSystem(s); } },
        sv('rect', { x: sx, y: ys[s.name] - 17, width: sw, height: 34, rx: 6 }),
        sv('text', { x: sx + 10, y: ys[s.name] - 2 }, s.name),
        sv('text', { x: sx + 10, y: ys[s.name] + 12, class: 'sub' }, (s.mode || s.family) + (s.enabled ? '' : ' · disabled'))));
    }
    for (const b of bridges) {
      const key = b.kind + '/' + b.name;
      const cls = 'br' + (b.kind === 'cross_bridge' ? ' xc' : '') + (sel && sel.kind === b.kind && sel.name === b.name ? ' sel' : '');
      nodes.append(sv('g', { class: cls, onclick: () => { sel = { kind: b.kind, name: b.name }; draw(); showBridge(b); } },
        sv('rect', { x: bx, y: yb[key] - 17, width: bw, height: 34, rx: 17 }),
        sv('text', { x: bx + 14, y: yb[key] - 2 }, bridgeTitle(b)),
        sv('text', { x: bx + 14, y: yb[key] + 12, class: 'sub' }, `${KIND_NAMES[b.kind] || b.kind} · ${b.members.length} members`)));
    }
    svgEl.append(edges, nodes);
    replace(graphBox, bridges.length || systems.length ? svgEl : h('p', { class: 'muted' }, 'No systems configured.'));
  }

  function showSystem(s) {
    const bs = S.topology.bridges.filter((b) => b.members.some((m) => memberSystem(m) === s.name));
    replace(side, h('h2', {}, s.name, stateBadge(s.state, s.enabled)),
      h('p', { class: 'muted' }, `${s.mode || s.family} · listens on ${s.listen}`),
      h('h3', {}, 'Bridges'),
      bs.length ? h('ul', { class: 'plain' }, bs.map((b) => h('li', {}, h('a', { href: '#/routing', onclick: (ev) => { ev.preventDefault(); sel = { kind: b.kind, name: b.name }; draw(); showBridge(b); } }, bridgeTitle(b)), ' ', h('span', { class: 'muted' }, KIND_NAMES[b.kind]), ' — ', b.members.filter((m) => memberSystem(m) === s.name).join(', ')))) : h('p', { class: 'muted' }, 'In no bridge.'));
  }

  async function showBridge(b) {
    const warn = S.warnings.filter((w) => w.message.includes(b.name));
    const head = [h('h2', {}, bridgeTitle(b), h('span', { class: 'badge info' }, KIND_NAMES[b.kind] || b.kind)), warn.map((w) => h('div', { class: 'msg ' + (w.kind === 'loop' || w.kind === 'codec' ? 'bad' : 'warn') }, w.message))];
    if (!can('admin')) {
      replace(side, head, h('h3', {}, 'Members'), h('ul', { class: 'plain' }, b.members.map((m) => h('li', { class: 'mono' }, m))), h('p', { class: 'muted' }, 'Admins can edit bridges.'));
      return;
    }
    let item;
    try { item = await get(`/config/items/${b.kind}/${encodeURIComponent(b.name)}`); } catch (e) { fail(e); return; }
    editBridge(b.kind, b.name, item, head, true);
  }

  function systemOptions(kind, selected) {
    const fam = Object.entries(PASS_KINDS).find(([, k]) => k === kind);
    const list = S.topology.systems.filter((s) => kind === 'cross_bridge' || (fam && s.family === fam[0]));
    const opts = list.map((s) => h('option', { value: s.name, selected: s.name === selected ? 'selected' : null }, s.name + (s.enabled ? '' : ' (disabled)')));
    if (kind !== 'cross_bridge') return opts;
    // A cross bridge can join a whole DMR bridge: every system in it hears the other modes.
    const dmr = S.topology.bridges.filter((b) => b.kind === 'bridge');
    return [h('optgroup', { label: 'DMR bridges (all their systems)' }, dmr.map((b) => h('option', { value: 'bridge:' + b.name, selected: 'bridge:' + b.name === selected ? 'selected' : null }, 'bridge: ' + b.name))),
      h('optgroup', { label: 'Systems' }, opts)];
  }
  // Cross bridge members: "bridge:NAME:TG" or "SYSTEM[:ROOM]".
  function xcSys(m) { const p = m.split(':'); return p[0] === 'bridge' ? 'bridge:' + (p[1] || '') : p[0]; }
  function xcRoom(m) { const s = xcSys(m); return m.length > s.length ? m.slice(s.length + 1) : ''; }
  function xcHint(sys) {
    if (sys.startsWith('bridge:')) return 'TG, e.g. 31340';
    const s = S.topology.systems.find((x) => x.name === sys) || {};
    if (s.family === 'dmr') return 'TS:TG, e.g. 2:31340';
    if (s.family === 'dstar') return 'module, e.g. D';
    if (s.family === 'analog') return 'node, e.g. 1999';
    return 'room / TG';
  }
  // Plain-language problems with cross bridge members, before the server sees them.
  function xcProblems(members) {
    const out = [];
    const joined = members.filter((m) => m.startsWith('bridge:')).map((m) => xcSys(m).slice(7));
    for (const m of members) {
      const sys = xcSys(m), room = xcRoom(m);
      if (sys.startsWith('bridge:')) {
        const b = S.topology.bridges.find((x) => x.kind === 'bridge' && x.name === sys.slice(7));
        if (!b) out.push(`There is no DMR bridge called "${sys.slice(7)}".`);
        else if (!/^\d+$/.test(room)) out.push(`${sys}: give the talkgroup number, e.g. ${b.members[0] ? b.members[0].split(':')[2] : '31340'}.`);
        continue;
      }
      const s = S.topology.systems.find((x) => x.name === sys);
      if (!s) { out.push(`"${sys}" is not a system.`); continue; }
      if (s.family === 'dmr') {
        if (!/^[12]:\d+$/.test(room)) { out.push(`${sys}: give slot and talkgroup as TS:TG, e.g. 2:31340 (got "${room}").`); continue; }
        const via = S.topology.bridges.find((b) => b.kind === 'bridge' && b.members.includes(`${sys}:${room}`));
        if (via && joined.includes(via.name)) out.push(`${sys} TS${room.replace(':', ' TG ')} is already in this cross bridge through bridge:${via.name}; remove that row.`);
        else if (via) out.push(`${sys} TS${room.replace(':', ' TG ')} is in the DMR bridge "${via.name}": add bridge:${via.name} instead, so all of its systems join.`);
      }
    }
    return out;
  }

  function editBridge(kind, name, item, head, exists) {
    const isDmr = kind === 'bridge';
    const nameIn = h('input', { value: name, size: 28, maxlength: 64 });
    const rows = h('tbody');
    const msg = h('div');
    const state = isDmr ? (item.rule || []).map((r) => ({ ...r })) : (item.members || []).slice();
    function draw2() {
      clear(rows);
      state.forEach((m, i) => {
        if (isDmr) {
          rows.append(h('tr', {},
            h('td', {}, h('select', { onchange: (e) => { m.system = e.target.value; } }, systemOptions(kind, m.system))),
            h('td', {}, h('select', { onchange: (e) => { m.ts = Number(e.target.value); } }, [1, 2].map((t) => h('option', { value: t, selected: m.ts === t ? 'selected' : null }, 'TS' + t)))),
            h('td', {}, h('input', { type: 'number', min: 1, value: m.tgid, size: 8, onchange: (e) => { m.tgid = Number(e.target.value); } })),
            h('td', {}, h('input', { type: 'checkbox', checked: m.active, onchange: (e) => { m.active = e.target.checked; } })),
            h('td', {}, h('select', { onchange: (e) => { m.timer_type = e.target.value; } }, ['NONE', 'ON', 'OFF'].map((t) => h('option', { value: t, selected: (m.timer_type || 'NONE') === t ? 'selected' : null }, t)))),
            h('td', {}, h('input', { type: 'number', min: 0, value: m.timeout_secs || 0, size: 6, onchange: (e) => { m.timeout_secs = Number(e.target.value); } })),
            h('td', {}, h('button', { class: 'ghost small danger', title: 'remove', onclick: () => { state.splice(i, 1); draw2(); } }, '✕'))));
        } else {
          rows.append(h('tr', {},
            h('td', {}, h('select', { onchange: (e) => { state[i] = e.target.value; draw2(); } }, systemOptions(kind, kind === 'cross_bridge' ? xcSys(m) : memberSystem(m)))),
            h('td', {}, h('input', { value: kind === 'cross_bridge' ? xcRoom(m) : memberRoom(m), size: 12, placeholder: kind === 'cross_bridge' ? xcHint(xcSys(m)) : 'module/room', onchange: (e) => { const r = e.target.value.trim(); state[i] = (kind === 'cross_bridge' ? xcSys(state[i]) : memberSystem(state[i])) + (r ? ':' + r : ''); } })),
            h('td', {}, h('button', { class: 'ghost small danger', title: 'remove', onclick: () => { state.splice(i, 1); draw2(); } }, '✕'))));
        }
      });
    }
    function addRow() {
      // The first system that can be a member (a cross bridge lists DMR bridges in a group first).
      const first = kind === 'cross_bridge' ? S.topology.systems[0] : systemOptions(kind)[0];
      const sys = first ? (first.value || first.name) : '';
      if (isDmr) state.push({ system: sys, ts: 1, tgid: 9, active: true, timeout_secs: 0, timer_type: 'NONE' });
      else state.push(sys);
      draw2();
    }
    async function save() {
      const body = { ...item };
      delete body.name;
      const n = exists ? nameIn.value.trim() : name;
      if (!n) { replace(msg, h('div', { class: 'msg bad' }, 'Give the bridge a name.')); return; }
      if (n !== name) body.rename_to = n;
      if (isDmr) body.rule = state; else body.members = state;
      if (kind === 'cross_bridge') {
        const p = xcProblems(state);
        if (p.length) { replace(msg, h('div', { class: 'msg bad' }, p.map((x) => h('div', {}, x)))); return; }
      }
      try {
        const r = await api('PUT', `/api/v1/config/items/${kind}/${encodeURIComponent(name)}`, body);
        replace(msg, report(r, 'Saved and applied.'));
        await Promise.all([loadTopology(), loadWarnings()]);
        sel = { kind, name: n }; draw();
        // Shown again under its new name, so that a second save finds it.
        const b = n !== name && S.topology.bridges.find((x) => x.kind === kind && x.name === n);
        if (b) { await showBridge(b); add(side, report(r, `${name} renamed to ${n}.`)); }
      } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); }
    }
    async function del() {
      if (!confirm(`Delete ${KIND_NAMES[kind]} ${name}? The configuration is saved; only what changes restarts.`)) return;
      try {
        const r = await api('DELETE', `/api/v1/config/items/${kind}/${encodeURIComponent(name)}`);
        await Promise.all([loadTopology(), loadWarnings()]);
        sel = null; draw();
        replace(side, h('h2', {}, 'Deleted ' + name), report(r, 'Applied.'));
      } catch (e) { replace(msg, h('div', { class: 'msg bad' }, e.message)); }
    }
    draw2();
    const cols = isDmr ? ['System', 'Slot', 'Talkgroup', 'Active', 'Timer', 'Timeout (s)', ''] : ['System', kind === 'cross_bridge' ? 'Module / TS:TG' : 'Module / room', ''];
    replace(side, head,
      exists ? h('div', { class: 'row' }, h('label', { class: 'inline' }, 'Name ', nameIn)) : null,
      h('div', { class: 'scroll' }, h('table', { class: 'edit' }, h('thead', {}, h('tr', {}, cols.map((c) => h('th', {}, c)))), rows)),
      h('div', { class: 'row' }, h('button', { onclick: addRow }, '+ Member'), h('span', { class: 'spacer' }), h('button', { class: 'danger', onclick: del }, 'Delete bridge'), h('button', { class: 'primary', onclick: save }, 'Save and apply')),
      h('p', { class: 'muted' }, 'Saving writes the configuration file (a backup is kept); only what changes restarts.'),
      msg);
  }

  function newBridge() {
    if (!can('admin')) return;
    const kindSel = h('select', {}, Object.entries(KIND_NAMES).map(([k, l]) => h('option', { value: k }, l)));
    const nameIn = h('input', { placeholder: 'name', required: true });
    replace(side, h('h2', {}, 'New bridge'),
      h('div', { class: 'row' }, kindSel, nameIn, h('button', { class: 'primary', onclick: () => {
        const n = nameIn.value.trim();
        if (!n) return;
        const k = kindSel.value;
        editBridge(k, n, k === 'bridge' ? { rule: [] } : { members: [] }, [h('h2', {}, n, h('span', { class: 'badge info' }, KIND_NAMES[k]))]);
      } }, 'Next')));
  }

  function routeTest() {
    const sysSel = h('select', {});
    const tg = h('input', { type: 'number', min: 1, placeholder: 'talkgroup', size: 8 });
    const slot = h('select', {}, h('option', { value: 1 }, 'TS1'), h('option', { value: 2 }, 'TS2'));
    const room = h('input', { placeholder: 'module / room', size: 10 });
    const out = h('div');
    const fields = h('span', { class: 'row' });
    function sync() {
      const s = S.topology.systems.find((x) => x.name === sysSel.value);
      replace(fields, s && s.family === 'dmr' ? [slot, tg] : [room]);
    }
    async function run(ev) {
      ev.preventDefault();
      const s = S.topology.systems.find((x) => x.name === sysSel.value);
      if (!s) return;
      const q = { system: s.name };
      if (s.family === 'dmr') { q.tg = Number(tg.value); q.slot = Number(slot.value); } else q.room = room.value;
      try {
        const r = await api('POST', '/api/v1/routes/test', q);
        replace(out, h('p', {}, h('strong', {}, r.source), ' reaches:'),
          table(['System', 'Target', 'Bridge', 'How'], r.destinations.map((d) => h('tr', {}, h('td', {}, d.system), h('td', { class: 'mono' }, d.target), h('td', {}, d.bridge), h('td', {}, h('span', { class: 'badge ' + (d.how === 'transcoded' ? 'warn' : 'info') }, d.how)))), 'Nowhere.'),
          r.notes.length ? h('ul', { class: 'muted' }, r.notes.map((n) => h('li', {}, n))) : null);
      } catch (e) { replace(out, h('div', { class: 'msg bad' }, e.message)); }
    }
    replace(sysSel, S.topology.systems.map((s) => h('option', { value: s.name }, s.name)));
    sysSel.addEventListener('change', sync);
    sync();
    replace(test, h('form', { class: 'row', onsubmit: run }, sysSel, fields, h('button', { class: 'primary', type: 'submit' }, 'Test')), h('p', { class: 'muted' }, 'Nothing is sent. DMR uses the live rules; other modes their bridges.'), out);
  }

  function idle() {
    replace(side, h('h2', {}, 'Bridges'), h('p', { class: 'muted' }, 'Select a system or a bridge in the graph.'),
      can('admin') ? h('button', { class: 'primary', onclick: newBridge }, '+ New bridge') : null,
      S.warnings.filter((w) => w.kind === 'loop' || w.kind === 'codec' || w.kind === 'member').map((w) => h('div', { class: 'msg ' + (w.kind === 'member' ? 'warn' : 'bad') }, w.message)));
  }

  Promise.all(guest() ? [loadTopology()] : [loadTopology(), loadWarnings()]).then(() => { draw(); idle(); if (!guest()) routeTest(); }).catch(fail);
  // Turning a phone or resizing a window switches between the graph and the list.
  const resized = () => draw();
  NARROW.addEventListener('change', resized);
  return {
    update() { /* states change colours */ if (S.topology) { S.topology.systems.forEach((s) => { const l = S.systems[s.name]; if (l) { s.state = l.state; s.up = isUp(l.state); } }); draw(); } },
    leave() { NARROW.removeEventListener('change', resized); },
  };
}

function report(r, okText) {
  return h('div', {},
    h('div', { class: 'msg ok' }, okText + (r.backup ? ` Backup: ${r.backup}.` : '')),
    r.live ? h('div', { class: 'msg info' }, r.restarted && r.restarted.length ? 'Restarted: ' + r.restarted.join(', ') + '. Everything else ran on.' : 'Nothing restarted.') : (r.applied ? h('div', { class: 'msg info' }, 'Every system restarted (global or codec settings changed).') : null),
    r.changes && r.changes.length ? h('div', { class: 'msg info' }, 'Changes:', h('ul', {}, r.changes.map((c) => h('li', {}, c)))) : null,
    r.warnings && r.warnings.length ? h('div', { class: 'msg warn' }, 'Warnings:', h('ul', {}, r.warnings.map((c) => h('li', {}, c)))) : null,
    r.restart_required && r.restart_required.length ? h('div', { class: 'msg warn' }, 'Saved, but needs a restart of olud: ' + r.restart_required.join(', ')) : null);
}

function pageCodecs(main) {
  const prov = h('div'), xc = h('div');
  add(main, h('section', { class: 'panel' }, h('h2', {}, 'Codec providers'), prov), h('section', { class: 'panel' }, h('h2', {}, 'Transcoders (cross-mode bridges)'), xc));
  async function load() {
    try {
      const c = await get('/codecs');
      replace(prov, table(['Provider', 'Profiles', 'Channels', 'Device'], c.providers.map((p) => h('tr', {},
        h('td', {}, h('strong', {}, p.name)),
        h('td', {}, p.capabilities.map((cap) => h('span', { class: 'badge ' + (cap.encode && cap.decode ? 'ok' : 'warn'), title: cap.encode && cap.decode ? 'encode and decode' : cap.encode ? 'encode only' : 'decode only' }, cap.profile)).reduce((a, b) => a.concat([b, ' ']), [])),
        h('td', { class: 'num' }, p.channels === null ? 'host' : String(p.channels)),
        h('td', {}, p.device ? h('div', {}, h('span', { class: 'badge ' + (p.device.open ? 'ok' : 'bad') }, p.device.open ? 'open' : 'not open'), ' ', `${p.device.product || ''} ${p.device.version || ''}`, h('div', { class: 'muted' }, `${num(p.device.frames)} frames · ${num(p.device.errors)} errors · max ${num(p.device.max_us)} µs`), p.device.last_error ? h('div', { class: 'muted' }, 'last error: ' + p.device.last_error) : null) : h('span', { class: 'muted' }, 'software'))))));
      const keys = ['streams', 'frames_in', 'frames_out', 'passed', 'codec_errors', 'refused', 'over_capacity', 'busy_us', 'max_us'];
      replace(xc, table(['Bridge', 'State', ...keys.map((k) => k.replace(/_/g, ' ') + '#')], c.transcoders.map((t) => h('tr', {}, h('td', {}, h('strong', {}, t.bridge)), h('td', {}, stateBadge(t.state)), keys.map((k) => h('td', { class: 'num' }, t.load && t.load[k] !== undefined ? num(t.load[k]) : '–')))), 'No cross-mode bridges.'));
    } catch (e) { fail(e); }
  }
  load();
  const timer = setInterval(load, 5000);
  return { leave() { clearInterval(timer); } };
}

function spark(values, max) {
  const W = 300, H = 44;
  if (values.length < 2) return sv('svg', { class: 'spark', viewBox: `0 0 ${W} ${H}`, preserveAspectRatio: 'none' });
  const m = Math.max(max || 0, ...values, 1);
  const d = values.map((v, i) => `${i ? 'L' : 'M'}${(i / (values.length - 1) * W).toFixed(1)},${(H - 2 - v / m * (H - 4)).toFixed(1)}`).join(' ');
  return sv('svg', { class: 'spark', viewBox: `0 0 ${W} ${H}`, preserveAspectRatio: 'none' }, sv('path', { d }));
}

function pageHost(main) {
  const tiles = h('div', { class: 'tiles' }), cpu = h('div'), ifs = h('div');
  add(main, tiles, h('section', { class: 'panel' }, h('h2', {}, 'CPU used by olud (last 10 minutes)'), cpu), h('section', { class: 'panel' }, h('h2', {}, 'Network interfaces'), ifs));
  function update() {
    const x = S.host;
    if (!x) return;
    const memUsed = x.mem_total_bytes && x.mem_available_bytes ? 1 - x.mem_available_bytes / x.mem_total_bytes : null;
    replace(tiles,
      tile('olud CPU', x.cpu_percent !== undefined ? x.cpu_percent.toFixed(1) + ' %' : '–', '100 % = one core'),
      tile('olud memory', bytes(x.rss_bytes), 'resident'),
      tile('Threads', num(x.threads), `${num(x.open_fds)} open files`),
      tile('Load', x.load_avg ? x.load_avg.map((v) => v.toFixed(2)).join(' ') : '–', `${x.cpus} cores`),
      h('div', { class: 'tile' }, h('div', { class: 'k' }, 'Host memory used'), h('div', { class: 'v' }, memUsed === null ? '–' : (memUsed * 100).toFixed(0) + ' %'), h('div', { class: 's' }, bytes(x.mem_available_bytes) + ' free of ' + bytes(x.mem_total_bytes)), memUsed === null ? null : barEl(memUsed)),
      tile('Uptime', uptime(x.uptime_secs)));
    replace(cpu, spark(S.cpuHist, 100));
    const prev = S.hostPrev;
    const dt = prev ? (x._t - prev._t) / 1000 : 0;
    const rate = (n, k) => { const p = prev && prev.interfaces.find((i) => i.name === n.name); return p && dt > 0 ? bytes(Math.max(0, (n[k] - p[k]) / dt)) + '/s' : '–'; };
    replace(ifs, table(['Interface', 'Rx rate#', 'Tx rate#', 'Rx total#', 'Tx total#', 'Rx dropped#', 'Tx dropped#'], (x.interfaces || []).map((i) => h('tr', {}, h('td', { class: 'mono' }, i.name), h('td', { class: 'num' }, rate(i, 'rx_bytes')), h('td', { class: 'num' }, rate(i, 'tx_bytes')), h('td', { class: 'num' }, bytes(i.rx_bytes)), h('td', { class: 'num' }, bytes(i.tx_bytes)), h('td', { class: 'num' }, num(i.rx_dropped)), h('td', { class: 'num' }, num(i.tx_dropped)))), 'Not available on this platform.'));
  }
  function barEl(f) { const s = h('span'); s.style.width = Math.round(f * 100) + '%'; return h('div', { class: 'bar' }, s); }
  const poll = () => loadHost().then(update).catch(fail);
  poll();
  const timer = setInterval(poll, 5000);
  return { leave() { clearInterval(timer); } };
}

function pageLogs(main) {
  const box = h('div', { class: 'log scroll' });
  box.style.maxHeight = '70vh';
  const level = h('select', {}, ['info', 'warn', 'error'].map((l) => h('option', { value: l }, l)));
  const search = h('input', { placeholder: 'filter', type: 'search' });
  const pause = h('input', { type: 'checkbox' });
  const rank = { error: 0, warn: 1, info: 2 };
  add(main, h('section', { class: 'panel' }, h('h2', {}, 'Logs', h('span', { class: 'row' }, level, search, h('label', {}, pause, ' pause'))), box));
  const show = (l) => rank[l.level] <= rank[level.value] && (!search.value || (l.target + ' ' + l.message).toLowerCase().includes(search.value.toLowerCase()));
  const line = (l) => h('div', { class: 'l ' + l.level }, h('span', { class: 't' }, clock(l.time_unix_ms)), l.level === 'info' ? null : h('span', { class: l.level }, l.level.toUpperCase() + ' '), h('span', { class: 'muted' }, l.target + ' '), l.message);
  function redraw() {
    replace(box, S.logs.filter(show).slice(-1000).map(line));
    box.scrollTop = box.scrollHeight;
  }
  level.addEventListener('change', redraw);
  search.addEventListener('input', redraw);
  get('/logs?limit=2000').then((l) => { S.logs = l; if (l.length) S.logSeq = l[l.length - 1].seq; redraw(); }).catch(fail);
  return {
    onLog(l) {
      if (pause.checked || !show(l)) return;
      const atEnd = box.scrollTop + box.clientHeight >= box.scrollHeight - 30;
      box.append(line(l));
      while (box.childNodes.length > 1000) box.firstChild.remove();
      if (atEnd) box.scrollTop = box.scrollHeight;
    },
  };
}

function pageConfig(main) {
  const ta = h('textarea', { class: 'code', spellcheck: 'false', 'aria-label': 'configuration' });
  const info = h('p', { class: 'muted' });
  const out = h('div');
  const bk = h('div');
  let loaded = '';
  const dirty = () => ta.value !== loaded;
  const status = h('span', { class: 'muted' });
  ta.addEventListener('input', () => { status.textContent = dirty() ? 'unsaved changes' : ''; });
  async function load() {
    try {
      const c = await get('/config');
      loaded = c.text; ta.value = c.text; status.textContent = '';
      replace(info, c.path ? `File: ${c.path}` : 'Started without a file: changes apply but are not saved.', c.restart_required.length ? ` · waiting for a restart: ${c.restart_required.join(', ')}` : '', ` · applied ${dateTime(c.applied_unix_ms)}`);
    } catch (e) { fail(e); }
  }
  async function loadBackups() {
    try {
      const list = await get('/config/backups');
      replace(bk, table(['Backup', 'Saved', 'Size#', ''], list.map((b) => h('tr', {},
        h('td', { class: 'mono' }, b.name), h('td', {}, dateTime(b.modified_unix * 1000)), h('td', { class: 'num' }, bytes(b.bytes)),
        h('td', { class: 'nowrap' },
          h('button', { class: 'small', onclick: async () => { try { const t = await get('/config/backups/' + encodeURIComponent(b.name)); ta.value = t.text; status.textContent = `showing ${b.name} (not applied)`; window.scrollTo(0, 0); } catch (e) { fail(e); } } }, 'View'), ' ',
          h('button', { class: 'small danger', onclick: async () => {
            if (!confirm(`Restore ${b.name}? The current file is backed up first; only what changes restarts.`)) return;
            try { const r = await api('POST', '/api/v1/config/rollback', { name: b.name }); replace(out, report(r, 'Restored and applied.')); await load(); await loadBackups(); } catch (e) { replace(out, h('div', { class: 'msg bad' }, e.message)); }
          } }, 'Restore')))), 'No backups yet: one is made before each change.'));
    } catch (e) { fail(e); }
  }
  async function check() {
    try { const r = await api('POST', '/api/v1/config/check', { text: ta.value }); replace(out, report(r, 'Valid.' + (r.changes.length ? '' : ' No changes.'))); } catch (e) { replace(out, h('div', { class: 'msg bad' }, e.message)); }
  }
  async function apply() {
    if (!confirm('Apply this configuration? It is checked, the file is backed up and replaced, and only the systems it changes restart ([global] and [codecs] changes restart everything). If it fails to start, the previous one is restored.')) return;
    try { const r = await api('PUT', '/api/v1/config', { text: ta.value }); replace(out, report(r, 'Applied.')); await load(); await loadBackups(); } catch (e) { replace(out, h('div', { class: 'msg bad' }, e.message)); }
  }
  async function reload() {
    if (!confirm('Re-read the file from disk and apply it?')) return;
    try { const r = await api('POST', '/api/v1/config/reload'); replace(out, report(r, 'Reloaded.')); await load(); } catch (e) { replace(out, h('div', { class: 'msg bad' }, e.message)); }
  }
  add(main,
    h('section', { class: 'panel' }, h('h2', {}, 'Configuration', status), info, ta,
      h('div', { class: 'row' }, h('button', { onclick: check }, 'Check'), h('button', { class: 'primary', onclick: apply }, 'Apply'), h('span', { class: 'spacer' }), h('button', { onclick: () => { ta.value = loaded; status.textContent = ''; } }, 'Discard edits'), h('button', { onclick: reload }, 'Reload from disk')), out),
    h('section', { class: 'panel' }, h('h2', {}, 'Backups'), bk));
  load(); loadBackups();
  return {};
}

function pageUsers(main) {
  const own = h('div'), users = h('div'), tokens = h('div');
  if (S.me.via === 'session') {
    const old = h('input', { type: 'password', autocomplete: 'current-password', placeholder: 'current password' });
    const nw = h('input', { type: 'password', autocomplete: 'new-password', placeholder: 'new password (10+ characters)', minlength: 10 });
    const msg = h('div');
    add(own, h('form', { class: 'row', onsubmit: async (e) => {
      e.preventDefault();
      try { await api('POST', '/api/v1/auth/password', { old: old.value, new: nw.value }); replace(msg, h('div', { class: 'msg ok' }, 'Password changed: log in again.')); setTimeout(logout, 1500); } catch (er) { replace(msg, h('div', { class: 'msg bad' }, er.message)); }
    } }, old, nw, h('button', { class: 'primary', type: 'submit' }, 'Change password')), msg);
  } else {
    add(own, h('p', { class: 'muted' }, S.me.auth ? 'Signed in with an API token.' : 'No users are configured: the API is read-only. Set api.users_file and run `olud user add NAME --role admin`.'));
  }
  add(main, h('section', { class: 'panel' }, h('h2', {}, `You: ${S.me.user} (${S.me.role})`), own));
  if (!can('admin')) return {};
  add(main, h('div', { class: 'grid g2' }, h('section', { class: 'panel' }, h('h2', {}, 'Users'), users), h('section', { class: 'panel' }, h('h2', {}, 'API tokens'), tokens)));
  const roleSel = (cur, on) => h('select', { onchange: on }, ['readonly', 'operator', 'admin'].map((r) => h('option', { value: r, selected: r === cur ? 'selected' : null }, r)));
  async function loadUsers() {
    try {
      const list = await get('/users');
      const name = h('input', { placeholder: 'name', autocomplete: 'off' });
      const pw = h('input', { type: 'password', placeholder: 'password (10+)', autocomplete: 'new-password' });
      const role = roleSel('readonly');
      const msg = h('div');
      replace(users, table(['User', 'Role', 'Since', ''], list.map((u) => {
        const reset = h('span');
        return h('tr', {}, h('td', {}, h('strong', {}, u.name)),
          h('td', {}, roleSel(u.role, async (e) => { try { await api('PATCH', '/api/v1/users/' + encodeURIComponent(u.name), { role: e.target.value }); toast(`${u.name} is now ${e.target.value}`, 'ok'); } catch (er) { fail(er); loadUsers(); } })),
          h('td', {}, u.created_unix ? dateTime(u.created_unix * 1000) : ''),
          h('td', { class: 'nowrap' }, reset,
            h('button', { class: 'small', onclick: () => {
              const p = h('input', { type: 'password', placeholder: 'new password', autocomplete: 'new-password' });
              replace(reset, p, h('button', { class: 'small primary', onclick: async () => { try { await api('PATCH', '/api/v1/users/' + encodeURIComponent(u.name), { password: p.value }); toast('Password set; their sessions ended', 'ok'); clear(reset); } catch (er) { fail(er); } } }, 'Set'), ' ');
            } }, 'Password'), ' ',
            h('button', { class: 'small danger', onclick: async () => { if (!confirm(`Delete ${u.name}?`)) return; try { await api('DELETE', '/api/v1/users/' + encodeURIComponent(u.name)); loadUsers(); } catch (er) { fail(er); } } }, 'Delete')));
      })),
      h('h3', {}, 'Add user'),
      h('form', { class: 'row', onsubmit: async (e) => { e.preventDefault(); try { await api('POST', '/api/v1/users', { name: name.value.trim(), role: role.value, password: pw.value }); loadUsers(); } catch (er) { replace(msg, h('div', { class: 'msg bad' }, er.message)); } } }, name, pw, role, h('button', { class: 'primary', type: 'submit' }, 'Add')), msg);
    } catch (e) { fail(e); }
  }
  async function loadTokens(shown) {
    try {
      const list = await get('/tokens');
      const name = h('input', { placeholder: 'name, e.g. prometheus' });
      const role = roleSel('readonly');
      const msg = h('div');
      replace(tokens,
        shown ? h('div', { class: 'msg warn' }, `Token ${shown.name} — copy it now, it is not shown again:`, h('div', {}, h('code', {}, shown.token), ' ', h('button', { class: 'small', onclick: () => navigator.clipboard && navigator.clipboard.writeText(shown.token).then(() => toast('Copied', 'ok')) }, 'Copy'))) : null,
        table(['Token', 'Role', 'Created', ''], list.map((t) => h('tr', {}, h('td', {}, h('strong', {}, t.name)), h('td', {}, t.mcp ? 'MCP only' : t.role), h('td', {}, t.created_unix ? dateTime(t.created_unix * 1000) : ''),
          h('td', {}, h('button', { class: 'small danger', onclick: async () => { if (!confirm(`Revoke ${t.name}?`)) return; try { await api('DELETE', '/api/v1/tokens/' + encodeURIComponent(t.name)); loadTokens(); } catch (er) { fail(er); } } }, 'Revoke')))), 'No tokens.'),
        h('h3', {}, 'Create token'),
        h('form', { class: 'row', onsubmit: async (e) => { e.preventDefault(); try { const r = await api('POST', '/api/v1/tokens', { name: name.value.trim(), role: role.value }); loadTokens(r); } catch (er) { replace(msg, h('div', { class: 'msg bad' }, er.message)); } } }, name, role, h('button', { class: 'primary', type: 'submit' }, 'Create')),
        h('p', { class: 'muted' }, 'For Prometheus, Home Assistant or scripts: send it as "Authorization: Bearer TOKEN".'), msg);
    } catch (e) { fail(e); }
  }
  loadUsers(); loadTokens();
  return {};
}

function pageAudit(main) {
  const box = h('div', { class: 'scroll' });
  box.style.maxHeight = '75vh';
  let list = [];
  add(main, h('section', { class: 'panel' }, h('h2', {}, 'Audit log', h('span', { class: 'muted' }, 'Newest first')), box));
  const draw = () => replace(box, table(['Time', 'User', 'From', 'Action', 'Target', 'Result', 'Detail'], list.map((e) => h('tr', {}, h('td', { class: 'nowrap' }, dateTime(e.time_unix_ms)), h('td', {}, e.user), h('td', { class: 'mono' }, e.client), h('td', {}, e.action), h('td', {}, e.target), h('td', {}, h('span', { class: 'badge ' + (e.ok ? 'ok' : 'bad') }, e.ok ? 'ok' : 'failed')), h('td', { class: 'muted' }, e.detail || ''))), 'Nothing recorded yet.'));
  get('/audit?limit=500').then((l) => { list = l; draw(); }).catch(fail);
  return { onAudit(e) { list.unshift(e); draw(); } };
}

// ---------- Keys ----------
/// The APRS-IS passcode of a callsign (the SSID does not count); null if it is not a callsign.
function aprsPasscode(login) {
  const m = /^([A-Z0-9]{3,8})(-[A-Z0-9]{1,2})?$/.exec(login.trim().toUpperCase());
  if (!m) return null;
  let hash = 0x73e2;
  [...m[1]].forEach((c, i) => { hash ^= i % 2 ? c.charCodeAt(0) : c.charCodeAt(0) << 8; });
  return hash & 0x7fff;
}
// Admin page to manage entries in the dedicated key store.
function pageKeys(main) {
  const box = h('div');
  const form = h('div');
  add(main, form, box);
  let keys = [];
  async function load() {
    try { keys = (await get('/keys')).keys || []; }
    catch (e) {
      form.hidden = true;
      replace(box, h('div', { class: 'msg bad', role: 'alert' }, e.message));
      return;
    }
    form.hidden = false;
    draw();
  }

  // ---------- Keys ----------
  function draw() {
    const rows = keys.map((k) => {
      const setBtn = h('span');
      const change = h('button', { class: 'small', onclick: () => {
        const v = h('input', { type: 'password', autocomplete: 'new-password', placeholder: 'new value', 'aria-label': `New value for ${k.name}`, size: 24 });
        const setDone = h('button', { class: 'small primary', onclick: async () => {
          try { await api('PATCH', '/api/v1/keys/' + encodeURIComponent(k.name), { value: v.value }); toast(`${k.name}: updated`, 'ok'); load(); } catch (er) { fail(er); }
        } }, 'Set');
        const cancel = h('button', { class: 'small ghost', onclick: draw }, 'Cancel');
        replace(setBtn, v, setDone, ' ', cancel);
        v.focus();
      } }, 'Change');
      const del = h('button', { class: 'small danger', onclick: async () => {
        if (!confirm(`Remove key ${k.name}?`)) return;
        try { await api('DELETE', '/api/v1/keys/' + encodeURIComponent(k.name)); load(); } catch (er) { fail(er); }
      } }, 'Remove');
      const masked = k.masked ? h('code', {}, k.masked) : h('span', { class: 'muted' }, 'not set');
      return h('tr', {},
        h('td', {}, h('strong', {}, k.name)),
        h('td', { class: 'muted small' }, k.description || (k.source || 'file')),
        h('td', {}, masked),
        h('td', { class: 'nowrap' }, change, ' ', del, ' ', setBtn));
    });
    const body = keys.length ? table(['Name', 'Purpose', 'Value', ''], rows) : h('p', { class: 'muted' }, 'No keys yet.');
    replace(box, h('section', { class: 'panel' },
      h('h2', {}, 'Keys', h('span', { class: 'muted' }, 'Values are masked (dots + last 4). Keys are saved to the dedicated server file. Configure each integration separately.')), body));
  }
  const name = h('input', { placeholder: 'key name', 'aria-label': 'Key name', autocomplete: 'off', required: true });
  const val = h('input', { type: 'password', autocomplete: 'new-password', placeholder: 'key value', 'aria-label': 'Key value' });
  const msg = h('div');
  add(form, h('section', { class: 'panel' },
    h('h2', {}, 'Add key'),
    h('form', { class: 'row', onsubmit: async (e) => {
      e.preventDefault();
      try { await api('POST', '/api/v1/keys', { name: name.value.trim(), value: val.value }); toast(`${name.value.trim()}: added`, 'ok'); name.value = ''; val.value = ''; load(); } catch (er) { replace(msg, h('div', { class: 'msg bad' }, er.message)); } } },
      name, val, h('button', { class: 'primary', type: 'submit' }, 'Add')), msg));
  const call = h('input', { placeholder: 'your callsign', 'aria-label': 'Callsign', autocomplete: 'off', size: 12, required: true });
  const code = h('div', { role: 'status' });
  add(main, h('section', { class: 'panel' },
    h('h2', {}, 'APRS passcode generator'),
    h('form', { class: 'row', onsubmit: (e) => {
      e.preventDefault();
      const n = aprsPasscode(call.value);
      replace(code, n === null ? h('div', { class: 'msg bad' }, 'Enter a callsign, with or without an SSID.') : h('p', {}, `Passcode for ${call.value.trim().toUpperCase()}: `, h('code', {}, String(n))));
    } }, call, h('button', { class: 'primary', type: 'submit' }, 'Generate')), code,
    h('p', { class: 'muted small' }, 'For licensed amateurs, with their own callsign. OpenLink works out the passcode for its own D-PRS login by itself; use this for other APRS programs.')));
  load();
  return {};
}

// ---------- login and public dashboard ----------
function loginView() {
  replace($('nav'), guest() ? PAGES.filter(canSee).map(([path, label]) => h('a', { href: '#/' + path }, label)) : []);
  const user = h('input', { autocomplete: 'username', placeholder: 'user', required: true, autofocus: true });
  const pw = h('input', { type: 'password', autocomplete: 'current-password', placeholder: 'password', required: true });
  const msg = h('div');
  const main = clear($('main'));
  add(main, h('section', { class: 'panel login' }, h('h1', {}, 'Log in'),
    h('form', { onsubmit: async (e) => {
      e.preventDefault();
      try {
        await api('POST', '/api/v1/auth/login', { user: user.value.trim(), password: pw.value });
        pw.value = '';
        if (S.ws) S.ws.close();
        if (location.hash === '#/login') location.hash = '#/';
        await start();
      } catch (er) { replace(msg, h('div', { class: 'msg bad' }, er.message)); }
    } }, user, pw, h('button', { class: 'primary', type: 'submit' }, 'Log in'), msg)));
}

function firstRunView() {
  replace($('nav'), []);
  document.title = 'Create administrator · OpenLink Universal';
  const code = h('input', { type: 'password', autocomplete: 'off', maxlength: 128, required: true, autofocus: true });
  const user = h('input', { autocomplete: 'username', maxlength: 64, required: true });
  const pw = h('input', { type: 'password', autocomplete: 'new-password', minlength: 10, required: true });
  const repeat = h('input', { type: 'password', autocomplete: 'new-password', required: true });
  const msg = h('div', { role: 'status' });
  const submit = h('button', { class: 'primary', type: 'submit' }, 'Create administrator');
  const form = h('form', { onsubmit: async (e) => {
    e.preventDefault();
    if (pw.value !== repeat.value) {
      replace(msg, h('div', { class: 'msg bad' }, 'Passwords do not match.'));
      return;
    }
    submit.disabled = true;
    try {
      await api('POST', '/api/v1/auth/first-user', { name: user.value.trim(), password: pw.value, code: code.value.trim() });
      code.value = pw.value = repeat.value = '';
      location.hash = '#/';
      await start();
    } catch (er) {
      replace(msg, h('div', { class: 'msg bad' }, er.message));
    } finally {
      submit.disabled = false;
    }
  } }, h('label', { class: 'f' }, 'Setup code', code), h('label', { class: 'f' }, 'Username', user),
  h('label', { class: 'f' }, 'Password', pw), h('label', { class: 'f' }, 'Repeat password', repeat), submit, msg);
  replace($('main'), h('section', { class: 'panel login' }, h('h1', {}, 'Create the first administrator'),
    h('p', {}, 'Enter the one-time setup code from the olud service log. Use at least 10 characters for the password.'), form));
}

async function logout() {
  try { await api('POST', '/api/v1/auth/logout'); } catch (_) { /* ignore */ }
  S.me = null;
  if (S.ws) S.ws.close();
  location.hash = '#/';
  start();
}

// ---------- start ----------
async function start() {
  try {
    S.me = await get('/auth/me');
  } catch (e) {
    S.me = null;
    $('logout').classList.add('hidden');
    if (e.status === 401) {
      const setup = await get('/auth/first-user').catch(() => null);
      if (setup?.available) {
        $('whoami').textContent = '';
        firstRunView();
        return;
      }
    }
    let publicOn = false;
    let pub = null;
    try { pub = await get('/public'); publicOn = true; } catch (_) { /* off */ }
    if (!publicOn) {
      $('whoami').textContent = '';
      loginView();
      return;
    }
    // The public dashboard: Dashboard and Routing without logging in.
    S.me = { guest: true, user: 'guest', role: 'guest', positions: !!(pub && pub.positions) };
  }
  if (guest()) replace($('whoami'), h('a', { href: '#/login' }, 'Log in'));
  else $('whoami').textContent = S.me.auth ? `${S.me.user} · ${S.me.role}` : 'read-only (no users configured)';
  $('logout').classList.toggle('hidden', guest() || !S.me.auth);
  try { await Promise.all(guest() ? [loadCore(), loadTopology()] : [loadCore(), loadTopology(), loadWarnings()]); } catch (e) { fail(e); }
  connect();
  route();
}

function theme(t) {
  document.documentElement.dataset.theme = t;
  try { localStorage.setItem('olu-theme', t); } catch (_) { /* private mode */ }
}
let saved = null;
try { saved = localStorage.getItem('olu-theme'); } catch (_) { /* private mode */ }
theme(saved || (window.matchMedia && matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'));
$('theme').addEventListener('click', () => theme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark'));
$('logout').addEventListener('click', logout);
window.addEventListener('hashchange', route);
start();
