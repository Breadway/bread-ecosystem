#!/usr/bin/env node
// Runs the upstream nextcloud-mcp-server (not redistributed here) through uvx.
// Credentials come from the environment or a local JSON file, never the package.
const { spawn } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");

const file = process.env.NEXTCLOUD_MCP_CONFIG || path.join(os.homedir(), ".config", "roamies-connections", "calendar.json");
let cfg = {};
try {
  cfg = JSON.parse(fs.readFileSync(file, "utf8"));
} catch (err) {
  if (err.code !== "ENOENT") {
    process.stderr.write(`nextcloud-mcp: cannot read ${file}: ${err.code || "invalid JSON"}\n`);
    process.exit(1);
  }
}

const host = process.env.NEXTCLOUD_HOST || cfg.url;
const user = process.env.NEXTCLOUD_USERNAME || cfg.username;
const password = process.env.NEXTCLOUD_PASSWORD || cfg.appPassword;
if (!host || !user || !password) {
  process.stderr.write("nextcloud-mcp: set NEXTCLOUD_HOST, NEXTCLOUD_USERNAME and NEXTCLOUD_PASSWORD, or provide url, username and appPassword in the config file\n");
  process.exit(1);
}

const child = spawn("uvx", ["nextcloud-mcp-server==0.279.1", "run", "--transport", "stdio"], {
  env: { ...process.env, NEXTCLOUD_HOST: String(host).replace(/\/+$/, ""), NEXTCLOUD_USERNAME: user, NEXTCLOUD_PASSWORD: password },
  stdio: "inherit",
});
child.on("exit", (code) => process.exit(code === null ? 1 : code));
child.on("error", (err) => {
  process.stderr.write(`nextcloud-mcp: failed to start uvx: ${err.message}\n`);
  process.exit(1);
});
for (const sig of ["SIGTERM", "SIGINT", "SIGHUP"]) process.on(sig, () => child.kill(sig));
