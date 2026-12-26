# MCP packages

Bakery packages for the MCP servers, published as one group on the dev track.
No package contains credentials or machine configuration.

| Package | Configure |
|---|---|
| bread-mcp | nothing; finds the breadd socket |
| breadboard-mcp | `breadboard auth login`, or `BREADBOARD_SERVER` and `BREADBOARD_TOKEN` |
| bridge-designer-mcp | nothing; writes to `~/Documents/Bridges` |
| cups-mcp | a configured CUPS printer |
| desktop-control-mcp | a running Hyprland session and ydotoold |
| forgejo-mcp | `FORGEJO_URL` (required), `FORGEJO_TOKEN` or `~/.config/forgejo/token` |
| klipper-mcp | `KLIPPER_MCP_ROOT` (configured checkout), `KLIPPER_MCP_TOKEN` |
| mcp-3d-modeler | `uv`; downloads its Python dependencies on first start |
| mcp-agent | `MCP_AGENT_TOKEN`; loopback only |
| nextcloud-mcp | `NEXTCLOUD_HOST`, `NEXTCLOUD_USERNAME`, `NEXTCLOUD_PASSWORD` or the JSON config |
| opencode-agents-mcp | `~/.config/opencode-agents-mcp/config.json` |
| qbittorrent-mcp | `QBT_URL`, `QBT_USERNAME`, `QBT_PASSWORD` or the JSON config |
| tailscale-mcp | a logged-in `tailscale` CLI |

## Migrating an existing setup

- Point each MCP client at the installed binary name instead of a checkout path.
- forgejo-mcp no longer defaults to a server: set `FORGEJO_URL`.
- bridge-designer-mcp now defaults to `~/Documents/Bridges`.
- opencode-agents-mcp no longer grants every permission to the sessions it
  creates, so your OpenCode permission settings apply. Its default host is
  named `local`; rename `hermes` in its config.
- mcp-agent and klipper-mcp now require a token. Do not replace a running
  remote deployment until its clients send it: `Authorization: Bearer` for
  mcp-agent, `X-API-Key` for klipper-mcp. Both bind to loopback only, so a
  tunnel or proxy is needed for remote use. klipper-mcp keeps the ARMED setting
  from your Klipper config.

## Building

    python3 scripts/stage-mcps.py /tmp/mcp-stage
    python3 scripts/test-mcp-packages.py /tmp/mcp-stage

The publisher entry is `bakery-publish.json`.
