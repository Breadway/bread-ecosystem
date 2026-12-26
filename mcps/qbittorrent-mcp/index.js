#!/usr/bin/env node
/**
 * mcp-qbittorrent - stdio MCP server for the qBittorrent WebUI (WebUI API v2).
 *
 * Tools:
 *   list_torrents     List torrents; optional category/state filter, sort and
 *                     pagination (limit/offset).
 *   torrent_info      Info for one torrent, by hash.
 *   add_torrent       Add a torrent by magnet: link or http(s) URL of a
 *                     .torrent file. Optional category and savepath.
 *   pause_torrents    Pause torrents: pass the torrent hashes or the literal
 *                     string "all".
 *   resume_torrents   Resume torrents: pass the torrent hashes or "all".
 *   delete_torrents   Delete torrents: pass the torrent hashes (deleteFiles
 *                     default false).
 *   transfer_stats    Global upload/download transfer stats.
 *   get_app_version   qBittorrent version and API version.
 *
 * Environment (read on each start; fallback file
 * ~/.config/roamies-connections/qbittorrent.json is read when the env vars
 * are absent, keys: url / username / password):
 *   QBT_URL       WebUI base URL, e.g. http://127.0.0.1:8080
 *   QBT_USERNAME  WebUI username
 *   QBT_PASSWORD  WebUI password (REQUIRED: the WebUI stores it
 *                 PBKDF2-hashed in qBittorrent.conf, so the plaintext cannot
 *                 be recovered from the config. Use the password you log in
 *                 with on the WebUI.)
 */

import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { z } from "zod";

// ---------------------------------------------------------------------------
// Configuration

function envStr(key) {
  const v = process.env[key];
  return typeof v === "string" && v.trim() !== "" ? v.trim() : null;
}

function readFallbackConfig() {
  const p = join(homedir(), ".config", "roamies-connections", "qbittorrent.json");
  try {
    if (!existsSync(p)) return {};
    const d = JSON.parse(readFileSync(p, "utf8"));
    return d && typeof d === "object" && !Array.isArray(d) ? d : {};
  } catch {
    return {};
  }
}

const fb = readFallbackConfig();

const QBT_URL =
  envStr("QBT_URL") ??
  (String(fb.url ?? fb.serverUrl ?? fb.qbtUrl ?? fb.baseUrl ?? "").trim() ||
    "http://localhost:8080");

const QBT_USERNAME =
  envStr("QBT_USERNAME") ??
  envStr("QBT_USER") ??
  String(fb.username ?? fb.user ?? fb.login ?? "").trim();

const QBT_PASSWORD =
  envStr("QBT_PASSWORD") ?? String(fb.password ?? fb.pass ?? "").trim();

/** Map a WebUI base URL to the WebUI API root: .../ -> .../api/v2 */
function apiRoot(rawUrl) {
  const u = new URL(rawUrl);
  const origin = `${u.protocol}//${u.host}`;
  const path = u.pathname.replace(/\/+$/, "");
  if (/\/api\/v2$/i.test(path)) return origin + path;
  if (path === "") return `${origin}/api/v2`;
  return `${origin}${path}/api/v2`;
}

const API = apiRoot(QBT_URL);

// ---------------------------------------------------------------------------
// qBittorrent WebUI API v2 client (login + cookie session)

let cookies = [];

function captureCookies(res) {
  let list = [];
  if (typeof res.headers.getSetCookie === "function") {
    list = res.headers.getSetCookie();
  }
  if (!list.length) {
    const single = res.headers.get("set-cookie");
    if (single) list = [single];
  }
  const names = list.map((c) => c.split(";")[0].trim()).filter(Boolean);
  if (names.length) cookies = names;
}

async function login() {
  if (cookies.length) return;
  const body = new URLSearchParams({
    username: QBT_USERNAME ?? "",
    password: QBT_PASSWORD ?? "",
  }).toString();
  let res;
  try {
    res = await fetch(`${API}/auth/login`, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body,
    });
  } catch (e) {
    throw new Error(`Could not reach the qBittorrent WebUI at ${API}: ${e?.message ?? e}`);
  }
  const text = await res.text().catch(() => "");
  if (!res.ok) {
    throw new Error(
      `Failed to log in to the qBittorrent WebUI at ${API}: HTTP ${res.status}` +
        (text.trim() ? `: ${text.trim().slice(0, 200)}` : ""),
    );
  }
  captureCookies(res);
  if (!cookies.length) {
    throw new Error(
      `Login to the qBittorrent WebUI at ${API} returned no session cookie. ` +
        `Check QBT_USERNAME (expected "breadway") and QBT_PASSWORD.`,
    );
  }
}

async function apiGet(path, params = {}) {
  await login();
  const url = new URL(`${API}${path}`);
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== null && v !== "") url.searchParams.set(k, String(v));
  }
  const res = await fetch(url, { headers: { Cookie: cookies.join("; ") } });
  const text = await res.text().catch(() => "");
  if (!res.ok) {
    throw new Error(`qBittorrent API error on ${path}: HTTP ${res.status}${text ? ": " + text.slice(0, 200) : ""}`);
  }
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
}

async function apiPost(path, fields = {}) {
  await login();
  const res = await fetch(`${API}${path}`, {
    method: "POST",
    headers: { Cookie: cookies.join("; ") },
    body: new URLSearchParams(fields).toString(),
  });
  const text = await res.text().catch(() => "");
  if (!res.ok) {
    throw new Error(`qBittorrent API error on ${path}: HTTP ${res.status}${text ? ": " + text.slice(0, 200) : ""}`);
  }
  return text;
}

// ---------------------------------------------------------------------------
// Torrent helpers

const SORT_FIELDS = {
  name: ["name"],
  size: ["size"],
  ratio: ["ratio"],
  progress: ["progress"],
  added_on: ["added_on", "added"],
  completed_on: ["completed_on", "completion_on"],
  dl_speed: ["dlspeed", "dlSpeed", "downloadSpeed"],
  up_speed: ["upSpeed", "upspeed", "uploadSpeed", "up_speed"],
};

const pickFirst = (t, keys) => {
  for (const k of keys) {
    const v = t?.[k];
    if (v !== undefined && v !== null) return v;
  }
  return undefined;
};

function compareValues(a, b) {
  if (typeof a === "number" && typeof b === "number") return a - b;
  const sa = a === undefined || a === null ? "" : String(a);
  const sb = b === undefined || b === null ? "" : String(b);
  return sa.localeCompare(sb);
}

function matchesState(t, state) {
  const actual = String(t?.state ?? "").toLowerCase();
  const want = String(state).toLowerCase();
  if (want === "all") return true;
  if (actual === want) return true;
  if (want === "stopped") {
    return ["stopped", "paused", "paused_upload", "paused_download"].includes(actual);
  }
  if (want === "active") {
    return ["downloading", "uploading", "queued", "checking", "check_resume", "forced", "moving", "allocated"].includes(actual);
  }
  if (want === "inactive") return ["stopped", "paused"].includes(actual);
  if (want === "errored") return ["errored", "error"].includes(actual);
  return false;
}

async function listTorrents({ category, state, sort, reverse, limit, offset } = {}) {
  const torrents = await apiGet("/torrents/info");
  if (!Array.isArray(torrents)) {
    throw new Error(`Unexpected response from qBittorrent: ${JSON.stringify(torrents).slice(0, 200)}`);
  }
  let out = torrents;
  const cat = category === undefined || category === null ? "" : String(category).trim();
  if (cat && cat !== "all") {
    const c = cat.toLowerCase();
    out = out.filter((t) => String(t.category ?? "").toLowerCase() === c);
  }
  if (state !== undefined && state !== null && state !== "") {
    out = out.filter((t) => matchesState(t, state));
  }
  const keys = SORT_FIELDS[String(sort ?? "").toLowerCase()];
  if (keys) {
    out = [...out].sort((a, b) => compareValues(pickFirst(a, keys), pickFirst(b, keys)));
    if (reverse) out.reverse();
  }
  const off = Number(offset ?? 0) || 0;
  if (off > 0) out = out.slice(off);
  const lim = Number(limit ?? 0) || 0;
  if (lim > 0) out = out.slice(0, lim);
  return out;
}

async function torrentInfo(hash) {
  const torrents = await apiGet("/torrents/info");
  const t = torrents.find((x) => x.hash === hash);
  if (!t) throw new Error(`No torrent found with hash: ${hash}`);
  return t;
}

async function addTorrent({ url, category, savepath } = {}) {
  const fields = { urls: String(url ?? "").trim() };
  if (category !== undefined && category !== null && category !== "") fields.category = String(category);
  if (savepath !== undefined && savepath !== null && savepath !== "") fields.savepath = String(savepath);
  await apiPost("/torrents/add", fields);
  return `Added torrent: ${String(url ?? "").trim()}`;
}

function hashesToList(hashes) {
  if (Array.isArray(hashes)) return hashes.filter(Boolean).join("|");
  return String(hashes ?? "all");
}

async function pauseTorrents({ hashes } = {}) {
  const h = hashesToList(hashes);
  await apiPost("/torrents/pause", { hashes: h });
  return `Paused torrents: ${h}`;
}

async function resumeTorrents({ hashes } = {}) {
  const h = hashesToList(hashes);
  await apiPost("/torrents/resume", { hashes: h });
  return `Resumed torrents: ${h}`;
}

async function deleteTorrents({ hashes, deleteFiles } = {}) {
  const h = hashesToList(hashes);
  await apiPost("/torrents/delete", { hashes: h, deleteFiles: deleteFiles ? "true" : "false" });
  return `Deleted torrents: ${h}`;
}

async function transferStats() {
  return apiGet("/transfer/info");
}

async function appVersion() {
  return apiGet("/app/version");
}

// ---------------------------------------------------------------------------
// MCP server

const server = new McpServer({ name: "mcp-qbittorrent", version: "1.0.0" });

const text = (t) => ({ content: [{ type: "text", text: t }] });
const textError = (t) => ({ content: [{ type: "text", text: t }], isError: true });
const HASHES_SCHEMA = z.union([z.string(), z.array(z.string())]);

server.registerTool(
  "list_torrents",
  {
    description:
      "List torrents from the qBittorrent WebUI. Optional filters: category (case-insensitive; 'all' means no filter), state " +
      "(WebUI state values such as 'downloading', 'stopped', 'uploading', 'queued', 'checking', 'error', plus group filters 'active', 'inactive', 'errored'; 'all' means no filter). Optional sort: name, size, ratio, progress, added_on, completed_on, dl_speed, up_speed. Optional reverse, limit, offset. Returns an array of torrent objects (hash, name, state, size, progress, ratio, category, ...).",
    inputSchema: z.object({
      category: z.string().optional(),
      state: z.string().optional(),
      sort: z.string().optional(),
      reverse: z.boolean().optional(),
      limit: z.number().optional(),
      offset: z.number().optional(),
    }),
  },
  async (args) => {
    try {
      return text(JSON.stringify(await listTorrents(args ?? {})));
    } catch (e) {
      return textError(String(e?.message ?? e));
    }
  },
);

server.registerTool(
  "torrent_info",
  {
    description: "Info for a single torrent: pass the torrent hash (from list_torrents). Returns the torrent object.",
    inputSchema: z.object({ hash: z.string() }),
  },
  async (args) => {
    try {
      return text(JSON.stringify(await torrentInfo(args?.hash)));
    } catch (e) {
      return textError(String(e?.message ?? e));
    }
  },
);

server.registerTool(
  "add_torrent",
  {
    description:
      "Add a torrent to qBittorrent by magnet: link or http(s) URL of a .torrent file. Optional: category, savepath. Returns a confirmation string.",
    inputSchema: z.object({
      url: z.string().describe("A magnet: URI or an http(s) URL of a .torrent file to add"),
      category: z.string().optional(),
      savepath: z.string().optional(),
    }),
  },
  async (args) => {
    try {
      return text(await addTorrent(args ?? {}));
    } catch (e) {
      return textError(String(e?.message ?? e));
    }
  },
);

server.registerTool(
  "pause_torrents",
  {
    description:
      'Pause torrents. Pass "hashes": the torrent hashes (from list_torrents) or the literal string "all" to pause everything.',
    inputSchema: z.object({ hashes: HASHES_SCHEMA }),
  },
  async (args) => {
    try {
      return text(await pauseTorrents(args));
    } catch (e) {
      return textError(String(e?.message ?? e));
    }
  },
);

server.registerTool(
  "resume_torrents",
  {
    description:
      'Resume torrents. Pass "hashes": the torrent hashes (from list_torrents) or the literal string "all" to resume everything.',
    inputSchema: z.object({ hashes: HASHES_SCHEMA }),
  },
  async (args) => {
    try {
      return text(await resumeTorrents(args));
    } catch (e) {
      return textError(String(e?.message ?? e));
    }
  },
);

server.registerTool(
  "delete_torrents",
  {
    description:
      'Delete torrents. Pass "hashes": the torrent hashes (from list_torrents); "deleteFiles" (default false) controls whether the files are deleted too.',
    inputSchema: z.object({ hashes: HASHES_SCHEMA, deleteFiles: z.boolean().optional() }),
  },
  async (args) => {
    try {
      return text(await deleteTorrents(args));
    } catch (e) {
      return textError(String(e?.message ?? e));
    }
  },
);

server.registerTool(
  "transfer_stats",
  {
    description:
      "Global transfer stats: connection status plus total/peak upload and download speeds and byte counts.",
    inputSchema: z.object({}),
  },
  async () => {
    try {
      return text(JSON.stringify(await transferStats()));
    } catch (e) {
      return textError(String(e?.message ?? e));
    }
  },
);

server.registerTool(
  "get_app_version",
  {
    description: "qBittorrent version and API version.",
    inputSchema: z.object({}),
  },
  async () => {
    try {
      return text(JSON.stringify(await appVersion()));
    } catch (e) {
      return textError(String(e?.message ?? e));
    }
  },
);

// ---------------------------------------------------------------------------
// Entry point

const transport = new StdioServerTransport();
await server.connect(transport);
console.error(`mcp-qbittorrent stdio server started; WebUI API root: ${API}`);
