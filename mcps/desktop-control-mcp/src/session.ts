import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { join, isAbsolute } from "node:path";

function socket(path: string): boolean {
  try { return statSync(path).isSocket(); } catch { return false; }
}

// MCP clients often launch servers without the graphical login environment.
// Discover this user's live session rather than hard-coding a display/signature.
export function desktopEnv(base: NodeJS.ProcessEnv = process.env): NodeJS.ProcessEnv {
  const env = { ...base };
  const runtime = env.XDG_RUNTIME_DIR || `/run/user/${process.getuid!()}`;
  env.XDG_RUNTIME_DIR = runtime;
  const root = join(runtime, "hypr");
  const sessions: { signature: string; display: string }[] = [];
  if (existsSync(root)) {
    for (const signature of readdirSync(root)) {
      try {
        const [pid, display] = readFileSync(join(root, signature, "hyprland.lock"), "utf8").trim().split(/\r?\n/);
        if (!/^\d+$/.test(pid) || !display) continue;
        process.kill(Number(pid), 0);
        if (socket(join(root, signature, ".socket.sock")) && socket(isAbsolute(display) ? display : join(runtime, display))) {
          sessions.push({ signature, display });
        }
      } catch { /* Ignore stale instance directories. */ }
    }
  }
  const selected = sessions.find(s => s.signature === env.HYPRLAND_INSTANCE_SIGNATURE)
    ?? sessions.find(s => s.display === env.WAYLAND_DISPLAY)
    ?? (sessions.length === 1 ? sessions[0] : undefined);
  if (!selected && sessions.length > 1 && (!env.WAYLAND_DISPLAY || !env.HYPRLAND_INSTANCE_SIGNATURE)) {
    throw new Error("Multiple desktop sessions found; set WAYLAND_DISPLAY and HYPRLAND_INSTANCE_SIGNATURE explicitly.");
  }
  if (selected) {
    env.WAYLAND_DISPLAY ||= selected.display;
    env.HYPRLAND_INSTANCE_SIGNATURE ||= selected.signature;
  }
  if (!env.YDOTOOL_SOCKET && socket(join(runtime, ".ydotool_socket"))) {
    env.YDOTOOL_SOCKET = join(runtime, ".ydotool_socket");
  }
  return env;
}
