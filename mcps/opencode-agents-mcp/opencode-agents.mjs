#!/usr/bin/env node
// It talks to each host's opencode HTTP API (Basic auth, password in ~/.config/opencode/service.json for the local one).
// Sessions are real opencode sessions: opencode -s <id> attaches, and the web UI at the host's :7402 shows them.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';

const CONFIG_DIR = path.join(os.homedir(), '.config', 'opencode-agents-mcp');
const CONFIG_PATH = process.env.OPENCODE_MCP_CONFIG || path.join(CONFIG_DIR, 'config.json');
const STATE_PATH = path.join(CONFIG_DIR, 'state.json');
const CAP = 3;

const readJson = (p, fallback) => { try { return JSON.parse(fs.readFileSync(p, 'utf8')); } catch { return fallback; } };
const writeJson = (p, v) => {
  fs.mkdirSync(path.dirname(p), { recursive: true });
  const tmp = `${p}.${process.pid}.tmp`;
  fs.writeFileSync(tmp, JSON.stringify(v, null, 2), { mode: 0o600 });
  fs.renameSync(tmp, p);
};

function localServicePassword() {
  try { return JSON.parse(fs.readFileSync(path.join(os.homedir(), '.config', 'opencode', 'service.json'), 'utf8')).password || ''; }
  catch { return ''; }
}

function loadConfig() {
  const c = readJson(CONFIG_PATH, {});
  const hosts = { ...(c.hosts ?? {}) };
  if (!hosts.local) hosts.local = { url: 'http://127.0.0.1:7402' };
  for (const [name, h] of Object.entries(hosts)) {
    if (!h.password) h.password = process.env[`OPENCODE_${name.toUpperCase()}_PASSWORD`] || (name === 'local' ? localServicePassword() : '');
    h.url = String(h.url || '').replace(/\/+$/, '');
  }
  return { hosts, defaultHost: c.defaultHost || 'local' };
}
const CONFIG = loadConfig();

function host(name) {
  const key = String(name || CONFIG.defaultHost).toLowerCase();
  const h = CONFIG.hosts[key];
  if (!h) throw new Error(`Unknown host "${key}". Known hosts: ${Object.keys(CONFIG.hosts).join(', ')}.`);
  if (!h.password) throw new Error(`No opencode password for ${key}. Put it in ${CONFIG_PATH} or OPENCODE_${key.toUpperCase()}_PASSWORD.`);
  return { name: key, ...h };
}

async function api(name, method, route, body, { timeout = 60_000 } = {}) {
  const h = host(name);
  const res = await fetch(h.url + route, {
    method,
    headers: { authorization: 'Basic ' + Buffer.from(`opencode:${h.password}`).toString('base64'), 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(timeout),
  });
  const text = await res.text();
  let data = text;
  try { data = text ? JSON.parse(text) : null; } catch {}
  if (!res.ok) {
    const why = data?.message || data?._tag || (typeof data === 'string' ? data.slice(0, 200) : '');
    throw new Error(`${name}: HTTP ${res.status}${why ? ` ${why}` : ''}`);
  }
  return data && typeof data === 'object' && 'data' in data ? data.data : data;
}

const absFolder = (folder) => {
  let f = String(folder ?? '').trim() || '~';
  if (f === '~' || f.startsWith('~/')) f = path.join(os.homedir(), f.slice(1));
  return path.resolve(f);
};

async function listActive(name) {
  const data = await api(name, 'GET', '/api/session/active', undefined, { timeout: 8000 });
  return data && typeof data === 'object' ? data : {};
}
async function listAll(name) {
  const data = await api(name, 'GET', '/api/session', undefined, { timeout: 15_000 });
  return Array.isArray(data) ? data : [];
}
async function sessionInfo(name, id) {
  return api(name, 'GET', `/api/session/${encodeURIComponent(id)}`, undefined, { timeout: 10_000 });
}
async function messages(name, id) {
  const data = await api(name, 'GET', `/api/session/${encodeURIComponent(id)}/message`, undefined, { timeout: 15_000 });
  return Array.isArray(data) ? data : [];
}
async function createSession(name, { folder, title, agent, model }) {
  const directory = absFolder(folder);
  if (name === 'local') {
    let st;
    try { st = fs.statSync(directory); } catch { throw new Error(`There is no folder at ${directory}.`); }
    if (!st.isDirectory()) throw new Error(`${directory} isn't a folder.`);
  }
  const body = {
    title: title || `opencode in ${path.basename(directory) || directory}`,
    location: { directory },
  };
  if (agent) body.agent = agent;
  if (model) body.model = model;
  return api(name, 'POST', '/api/session', body, { timeout: 30_000 });
}
async function prompt(name, id, text, delivery = 'steer') {
  return api(name, 'POST', `/api/session/${encodeURIComponent(id)}/prompt`, { text, delivery }, { timeout: 30_000 });
}
async function waitIdle(name, id, timeout_ms = 600_000) {
  // The server's wait endpoint returns before the turn in this version, so poll the message list for the idle marker.
  const ms = Math.max(1000, Math.min(Number(timeout_ms) || 600_000, 30 * 60_000));
  const until = Date.now() + ms;
  while (Date.now() < until) {
    try {
      const r = lastResult(await messages(name, id));
      if (r.status === 'idle') return r;
    } catch {}
    await new Promise((r) => setTimeout(r, 1200));
  }
  throw new Error(`timed out after ${Math.round(ms / 1000)}s`);
}

function lastResult(msgs) {
  // The API returns messages newest first; put them in time order before looking at the last turn.
  const ordered = [...msgs].sort((a, b) => (a.time?.created ?? 0) - (b.time?.created ?? 0));
  const lastUser = ordered.map((m) => m.type).lastIndexOf('user');
  const idle = ordered.slice(lastUser + 1).filter((m) => m.type === 'idle').pop();
  const assistant = ordered.slice(lastUser + 1).filter((m) => m.type === 'assistant').pop();
  let text = '';
  if (assistant) {
    text = (assistant.content ?? []).filter((p) => p.type === 'text').map((p) => p.text).join('\n').trim();
  }
  return { status: idle ? 'idle' : 'working', outcome: idle?.outcome ?? null, text, agent: assistant?.agent ?? null, model: assistant?.model ?? null };
}
const summary = (text, n = 600) => {
  const flat = String(text ?? '').replace(/\s+/g, ' ').trim();
  return flat.length > n ? `${flat.slice(0, n)}…` : flat;
};
const watch = (name, id) => ({ host: name, session: id, tui: `opencode -s ${id}`, url: host(name).url });

function state() { return readJson(STATE_PATH, { sessions: {} }); }
function saveState(s) { writeJson(STATE_PATH, s); }
function track(name, info) {
  const s = state();
  s.sessions[`${name}:${info.id}`] = { host: name, id: info.id, title: info.title ?? '', folder: info.location?.directory ?? '', started: Date.now(), delivered: false };
  saveState(s);
}
async function activeStartedCount() {
  const s = state();
  let n = 0;
  for (const [hostName] of Object.entries(CONFIG.hosts)) {
    const rows = Object.values(s.sessions).filter((x) => x.host === hostName);
    if (!rows.length) continue;
    let active;
    try { active = await listActive(hostName); } catch { continue; }
    n += rows.filter((x) => active[x.id]).length;
  }
  return n;
}

async function describe(name, id, { full = false } = {}) {
  const [info, msgs] = await Promise.all([sessionInfo(name, id).catch(() => null), messages(name, id)]);
  const r = lastResult(msgs);
  const folder = info?.location?.directory ?? '';
  const title = info?.title ?? '';
  const body = full ? (r.text || '(no text yet)') : (summary(r.text) || '(no text yet)');
  return `Session ${id} on ${name} is ${r.status}${r.outcome ? ` (${r.outcome})` : ''}.\n${title ? `${title}\n` : ''}${folder ? `${folder}\n` : ''}${body}\nWatch: ${watch(name, id).tui}  or  ${watch(name, id).url}`;
}

async function startSession(args) {
  const name = String(args.host || CONFIG.defaultHost).toLowerCase();
  host(name);
  if (!String(args.prompt ?? '').trim()) throw new Error('A prompt is required.');
  if ((await activeStartedCount()) >= CAP) throw new Error(`Already ${CAP} sessions started here are running; wait for one to finish or stop one first.`);
  const info = await createSession(name, { folder: args.folder, title: args.title, agent: args.agent, model: args.model });
  const id = info.id;
  track(name, info);
  await prompt(name, id, String(args.prompt), args.delivery === 'queue' ? 'queue' : 'steer');
  let result = '';
  if (args.wait !== false) {
    try {
      await waitIdle(name, id, args.timeout_ms);
      result = `\n${await describe(name, id)}`;
      const s = state(); if (s.sessions[`${name}:${id}`]) { s.sessions[`${name}:${id}`].delivered = true; saveState(s); }
    } catch (e) {
      result = `\nStill working after ${Math.round((Number(args.timeout_ms) || 600000) / 1000)}s (${e.message}). Use session_result or pending_results later.`;
    }
  }
  return `Started ${name}:${id} in ${info.location?.directory ?? absFolder(args.folder)}${info.title ? ` - ${info.title}` : ''}.\nWatch: ${watch(name, id).tui}  or  ${watch(name, id).url}${result}`;
}

async function listSessions(args) {
  const names = args.host ? [String(args.host).toLowerCase()] : Object.keys(CONFIG.hosts);
  const limit = Math.max(1, Math.min(Number(args.limit) || 20, 100));
  const lines = [];
  for (const name of names) {
    host(name);
    let active = {}, all = [];
    try { [active, all] = await Promise.all([listActive(name), listAll(name)]); } catch (e) { lines.push(`${name}: ${e.message}`); continue; }
    // Every session on the server, including ones started by hand, not only the ones this server started.
    const ids = [...new Set([...Object.keys(active), ...all.map((x) => x.id)])];
    if (!ids.length) { lines.push(`${name}: no sessions`); continue; }
    const byId = new Map(all.map((x) => [x.id, x]));
    const rows = ids.map((id) => ({ id, x: byId.get(id) ?? {}, running: !!active[id] }))
      .sort((a, b) => (b.x.time?.updated ?? 0) - (a.x.time?.updated ?? 0))
      .slice(0, args.all ? 100 : limit);
    lines.push(`${name}: ${rows.length} session${rows.length === 1 ? '' : 's'} (${Object.keys(active).length} running)`);
    for (const { id, x, running } of rows) {
      const age = x.time?.updated ? `${Math.round((Date.now() - x.time.updated) / 60000)}m ago` : '';
      lines.push(`- ${id} [${running ? 'running' : 'idle'}] ${x.location?.directory ?? ''}${x.title ? ` - ${x.title}` : ''}${x.agent ? ` · ${x.agent}` : ''}${x.model ? ` · ${x.model.providerID}/${x.model.id}` : ''}${age ? ` · ${age}` : ''}`);
      lines.push(`  watch: opencode -s ${id}  or  ${host(name).url}`);
    }
  }
  return lines.join('\n');
}

async function sendMessage(args) {
  const name = String(args.host || CONFIG.defaultHost).toLowerCase();
  const id = String(args.session || '').trim();
  if (!id) throw new Error('A session id is required.');
  if (!String(args.text ?? '').trim()) throw new Error('A message is required.');
  await prompt(name, id, String(args.text), args.delivery === 'queue' ? 'queue' : 'steer');
  let result = `Sent to ${name}:${id}.`;
  if (args.wait !== false) {
    try { await waitIdle(name, id, args.timeout_ms); result += `\n${await describe(name, id)}`; }
    catch (e) { result += `\nStill working (${e.message}).`; }
  }
  return result;
}

async function sessionResult(args) {
  const name = String(args.host || CONFIG.defaultHost).toLowerCase();
  const id = String(args.session || '').trim();
  if (!id) throw new Error('A session id is required.');
  return describe(name, id, { full: !!args.full });
}

async function waitForSession(args) {
  const name = String(args.host || CONFIG.defaultHost).toLowerCase();
  const id = String(args.session || '').trim();
  if (!id) throw new Error('A session id is required.');
  await waitIdle(name, id, args.timeout_ms);
  return describe(name, id);
}

async function pendingResults() {
  const s = state();
  const open = Object.values(s.sessions).filter((x) => !x.delivered);
  if (!open.length) return 'No undelivered opencode results.';
  const out = [];
  for (const x of open) {
    let msgs;
    try { msgs = await messages(x.host, x.id); } catch (e) { out.push(`${x.host}:${x.id}: ${e.message}`); continue; }
    const r = lastResult(msgs);
    if (r.status !== 'idle') continue;
    x.delivered = true;
    out.push(`Finished ${x.host}:${x.id}${x.title ? ` - ${x.title}` : ''} in ${x.folder}.\n${summary(r.text) || '(no text)'}\nWatch: opencode -s ${x.id}`);
  }
  saveState(s);
  return out.length ? out.join('\n\n') : 'No finished opencode results yet.';
}

const TOOLS = [
  {
    name: 'start_session',
    description: 'Start a real opencode session in a folder on a configured host. By default it waits for the finish and returns a summary; pass wait:false for a background session. Returns the session id, watch command and web UI.',
    inputSchema: {
      type: 'object',
      properties: {
        prompt: { type: 'string', description: 'The task for the opencode agent.' },
        folder: { type: 'string', description: 'Folder to run in. Defaults to your home folder. Any folder is allowed.' },
        host: { type: 'string', enum: Object.keys(CONFIG.hosts), description: 'Default local.' },
        title: { type: 'string', description: 'Session title. Defaults to the folder.' },
        agent: { type: 'string', description: 'opencode agent name. Defaults to the folder config.' },
        model: { type: 'object', description: 'Optional opencode model ref ({providerID, id, variant?}). Defaults to the folder config.' },
        wait: { type: 'boolean', description: 'Wait for the finish and return a summary (default true).' },
        timeout_ms: { type: 'integer', description: 'How long to wait, up to 30 minutes (default 10 minutes).' },
        delivery: { type: 'string', enum: ['steer', 'queue'] },
      },
      required: ['prompt'],
    },
  },
  {
    name: 'list_sessions',
    description: 'List every opencode session on configured hosts (or one host), including ones started by hand: status (running or idle), folder, title, agent, model, age, and a watch command/URL. Use the id with send_message, session_result or wait_for_session.',
    inputSchema: { type: 'object', properties: { host: { type: 'string', enum: Object.keys(CONFIG.hosts) }, all: { type: 'boolean', description: 'Up to 100 instead of the last 20.' }, limit: { type: 'integer', description: 'How many to list (default 20, max 100).' } } },
  },
  {
    name: 'send_message',
    description: 'Send a message into any opencode session from list_sessions, including one started by hand: the next task, or the answer to its question. Waits and returns a summary by default; wait:false just delivers it.',
    inputSchema: {
      type: 'object',
      properties: {
        session: { type: 'string' }, host: { type: 'string', enum: Object.keys(CONFIG.hosts) },
        text: { type: 'string' }, wait: { type: 'boolean' }, timeout_ms: { type: 'integer' },
        delivery: { type: 'string', enum: ['steer', 'queue'], description: 'steer (default) or queue for after the current turn.' },
      },
      required: ['session', 'text'],
    },
  },
  {
    name: 'session_result',
    description: 'What an opencode session last said, its status, folder and watch command. full:true returns the whole message instead of a summary.',
    inputSchema: { type: 'object', properties: { session: { type: 'string' }, host: { type: 'string', enum: Object.keys(CONFIG.hosts) }, full: { type: 'boolean' } }, required: ['session'] },
  },
  {
    name: 'wait_for_session',
    description: 'Wait until an opencode session is idle, then return its summary.',
    inputSchema: { type: 'object', properties: { session: { type: 'string' }, host: { type: 'string', enum: Object.keys(CONFIG.hosts) }, timeout_ms: { type: 'integer' } }, required: ['session'] },
  },
  {
    name: 'pending_results',
    description: 'Summaries from sessions this server started that have finished since you last asked, and were not delivered yet.',
    inputSchema: { type: 'object', properties: {} },
  },
];

const handlers = {
  start_session: startSession,
  list_sessions: listSessions,
  send_message: sendMessage,
  session_result: sessionResult,
  wait_for_session: waitForSession,
  pending_results: pendingResults,
};

function send(msg) { process.stdout.write(JSON.stringify(msg) + '\n'); }
function reply(id, result) { send({ jsonrpc: '2.0', id, result }); }
function fail(id, code, message) { send({ jsonrpc: '2.0', id, error: { code, message } }); }

const rl = readline.createInterface({ input: process.stdin, terminal: false });
rl.on('line', async (line) => {
  if (!line.trim()) return;
  let msg;
  try { msg = JSON.parse(line); } catch { return; }
  const { id, method, params } = msg;
  if (method === 'notifications/initialized') return;
  if (method === 'initialize') {
    return reply(id, { protocolVersion: params?.protocolVersion || '2025-06-18', capabilities: { tools: {} }, serverInfo: { name: 'opencode-agents', version: '1.0.1' } });
  }
  if (method === 'ping') return reply(id, {});
  if (method === 'tools/list') return reply(id, { tools: TOOLS });
  if (method === 'resources/list') return reply(id, { resources: [] });
  if (method === 'prompts/list') return reply(id, { prompts: [] });
  if (method === 'tools/call') {
    const name = params?.name;
    const fn = handlers[name];
    if (!fn) return fail(id, -32602, `Unknown tool ${name}.`);
    try {
      const text = await fn(params?.arguments ?? {});
      return reply(id, { content: [{ type: 'text', text }] });
    } catch (e) {
      return reply(id, { content: [{ type: 'text', text: `Error: ${e.message}` }], isError: true });
    }
  }
  return fail(id, -32601, `Unknown method ${method}.`);
});
