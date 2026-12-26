#!/usr/bin/env node
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { z } from "zod";
import { run, runJson, runDetached } from "./exec.js";
import { dispatch, luaString, moveCursor } from "./hypr.js";
import { keycodeFor, parseCombo } from "./keymap.js";

const server = new McpServer({ name: "desktop-control", version: "1.0.0" });

const BUTTON_CODES: Record<string, number> = { left: 0x00, right: 0x01, middle: 0x02 };
function clickByte(button: string, down: boolean, up: boolean): number {
  const base = BUTTON_CODES[button];
  if (base === undefined) throw new Error(`Unknown button "${button}"`);
  let byte = base;
  if (down) byte |= 0x40;
  if (up) byte |= 0x80;
  return byte;
}
function hex(n: number): string {
  return "0x" + n.toString(16).padStart(2, "0").toUpperCase();
}

function text(s: string) {
  return { content: [{ type: "text" as const, text: s }] };
}

// ---------- Mouse ----------

server.tool(
  "mouse_move",
  "Move the mouse cursor to absolute screen coordinates (pixels).",
  { x: z.number().int(), y: z.number().int() },
  async ({ x, y }) => {
    await moveCursor(x, y);
    return text(`Moved cursor to (${x}, ${y})`);
  }
);

server.tool(
  "mouse_move_relative",
  "Move the mouse cursor relative to its current position.",
  { dx: z.number().int(), dy: z.number().int() },
  async ({ dx, dy }) => {
    await run("ydotool", ["mousemove", "--", String(dx), String(dy)]);
    return text(`Moved cursor by (${dx}, ${dy})`);
  }
);

server.tool(
  "get_cursor_position",
  "Get the current cursor position in screen pixel coordinates.",
  {},
  async () => {
    const { stdout } = await run("hyprctl", ["cursorpos"]);
    const [x, y] = (stdout as string).trim().split(",").map((s) => parseInt(s.trim(), 10));
    return { content: [{ type: "text", text: JSON.stringify({ x, y }) }] };
  }
);

server.tool(
  "mouse_click",
  "Click a mouse button, optionally at a given position first. Supports multi-click (e.g. double-click).",
  {
    button: z.enum(["left", "right", "middle"]).default("left"),
    x: z.number().int().optional(),
    y: z.number().int().optional(),
    clicks: z.number().int().min(1).max(3).default(1),
  },
  async ({ button, x, y, clicks }) => {
    if (x !== undefined && y !== undefined) {
      await moveCursor(x, y);
    }
    const byte = hex(clickByte(button, true, true));
    for (let i = 0; i < clicks; i++) {
      await run("ydotool", ["click", byte]);
    }
    return text(`${clicks > 1 ? clicks + "x " : ""}${button}-clicked${x !== undefined ? ` at (${x}, ${y})` : ""}`);
  }
);

server.tool(
  "mouse_down",
  "Press and hold a mouse button (use mouse_up to release).",
  { button: z.enum(["left", "right", "middle"]).default("left") },
  async ({ button }) => {
    await run("ydotool", ["click", hex(clickByte(button, true, false))]);
    return text(`${button} button down`);
  }
);

server.tool(
  "mouse_up",
  "Release a previously pressed mouse button.",
  { button: z.enum(["left", "right", "middle"]).default("left") },
  async ({ button }) => {
    await run("ydotool", ["click", hex(clickByte(button, false, true))]);
    return text(`${button} button up`);
  }
);

server.tool(
  "mouse_drag",
  "Drag from one point to another, holding the given mouse button for the duration.",
  {
    startX: z.number().int(),
    startY: z.number().int(),
    endX: z.number().int(),
    endY: z.number().int(),
    button: z.enum(["left", "right", "middle"]).default("left"),
    steps: z.number().int().min(1).max(100).default(20),
  },
  async ({ startX, startY, endX, endY, button, steps }) => {
    await moveCursor(startX, startY);
    await run("ydotool", ["click", hex(clickByte(button, true, false))]);
    try {
      for (let i = 1; i <= steps; i++) {
        const x = Math.round(startX + ((endX - startX) * i) / steps);
        const y = Math.round(startY + ((endY - startY) * i) / steps);
        await moveCursor(x, y);
      }
    } finally {
      await run("ydotool", ["click", hex(clickByte(button, false, true))]);
    }
    return text(`Dragged (${startX}, ${startY}) -> (${endX}, ${endY}) with ${button} button`);
  }
);

server.tool(
  "mouse_scroll",
  "Scroll the mouse wheel. Positive dy scrolls down, positive dx scrolls right.",
  { dx: z.number().int().default(0), dy: z.number().int().default(0) },
  async ({ dx, dy }) => {
    if (dx !== 0) await run("ydotool", ["mousemove", "-w", "--", String(dx), "0"]);
    if (dy !== 0) await run("ydotool", ["mousemove", "-w", "--", "0", String(dy)]);
    return text(`Scrolled (dx=${dx}, dy=${dy})`);
  }
);

// ---------- Keyboard ----------

server.tool(
  "type_text",
  "Type a string of text as keyboard input (handles arbitrary unicode).",
  { text: z.string() },
  async ({ text: t }) => {
    await run("ydotool", ["type", "--", t]);
    return text(`Typed ${t.length} character(s)`);
  }
);

server.tool(
  "key_press",
  'Press a key or key combo, e.g. "enter", "ctrl+c", "ctrl+shift+t", "alt+Tab". See keymap for supported names.',
  { combo: z.string() },
  async ({ combo }) => {
    const codes = parseCombo(combo);
    const downs = codes.map((c) => `${c}:1`);
    const ups = codes
      .slice()
      .reverse()
      .map((c) => `${c}:0`);
    await run("ydotool", ["key", ...downs, ...ups]);
    return text(`Pressed ${combo}`);
  }
);

server.tool(
  "key_down",
  "Press and hold a single key by name (use key_up to release).",
  { key: z.string() },
  async ({ key }) => {
    const code = keycodeFor(key);
    await run("ydotool", ["key", `${code}:1`]);
    return text(`${key} down`);
  }
);

server.tool(
  "key_up",
  "Release a previously held key by name.",
  { key: z.string() },
  async ({ key }) => {
    const code = keycodeFor(key);
    await run("ydotool", ["key", `${code}:0`]);
    return text(`${key} up`);
  }
);

// ---------- Screen ----------

server.tool(
  "screenshot",
  "Capture a screenshot of a monitor (or the whole layout if no output given) and return it as a PNG image.",
  { output: z.string().optional().describe("Hyprland output name, e.g. eDP-1. Omit for all monitors.") },
  async ({ output }) => {
    const args = output ? ["-o", output, "-"] : ["-"];
    const { stdout } = await run("grim", args, { encoding: "buffer" });
    return {
      content: [{ type: "image" as const, data: (stdout as Buffer).toString("base64"), mimeType: "image/png" }],
    };
  }
);

server.tool(
  "screenshot_region",
  "Interactively select a screen region (click-drag on screen) and capture it as a PNG image. Blocks until the user selects a region.",
  {},
  async () => {
    const { stdout: geometry } = await run("slurp", [], { timeoutMs: 60_000 });
    const { stdout } = await run("grim", ["-g", (geometry as string).trim(), "-"], { encoding: "buffer" });
    return {
      content: [{ type: "image" as const, data: (stdout as Buffer).toString("base64"), mimeType: "image/png" }],
    };
  }
);

server.tool("list_monitors", "List connected monitors and their geometry/scale.", {}, async () => {
  const monitors = await runJson("hyprctl", ["monitors", "-j"]);
  return { content: [{ type: "text", text: JSON.stringify(monitors, null, 2) }] };
});

// ---------- Windows / workspaces (Hyprland) ----------

server.tool("list_windows", "List all open windows (address, class, title, workspace, geometry).", {}, async () => {
  const clients = await runJson("hyprctl", ["clients", "-j"]);
  return { content: [{ type: "text", text: JSON.stringify(clients, null, 2) }] };
});

server.tool("get_active_window", "Get the currently focused window.", {}, async () => {
  const win = await runJson("hyprctl", ["activewindow", "-j"]);
  return { content: [{ type: "text", text: JSON.stringify(win, null, 2) }] };
});

server.tool(
  "focus_window",
  "Focus a window by address (0x...), class, or title substring.",
  { address: z.string().optional(), class: z.string().optional(), title: z.string().optional() },
  async ({ address, class: cls, title }) => {
    let selector: string;
    if (address) selector = `address:${address}`;
    else if (cls) selector = `class:${cls}`;
    else if (title) selector = `title:${title}`;
    else throw new Error("Provide one of address, class, or title");
    await dispatch(["focuswindow", selector], `hl.dsp.focus({window=${luaString(selector)}})`);
    return text(`Focused window matching ${selector}`);
  }
);

server.tool(
  "move_window",
  "Move a window to exact pixel coordinates. Omit address to target the focused window.",
  { x: z.number().int(), y: z.number().int(), address: z.string().optional() },
  async ({ x, y, address }) => {
    const selector = address ? `,address:${address}` : "";
    await dispatch(["movewindowpixel", `exact ${x} ${y}${selector}`],
      `hl.dsp.window.move({x=${x},y=${y},relative=false${address ? `,window=${luaString(`address:${address}`)}` : ""}})`);
    return text(`Moved window to (${x}, ${y})`);
  }
);

server.tool(
  "resize_window",
  "Resize a window to exact pixel dimensions. Omit address to target the focused window.",
  { width: z.number().int(), height: z.number().int(), address: z.string().optional() },
  async ({ width, height, address }) => {
    const selector = address ? `,address:${address}` : "";
    await dispatch(["resizewindowpixel", `exact ${width} ${height}${selector}`],
      `hl.dsp.window.resize({x=${width},y=${height},relative=false${address ? `,window=${luaString(`address:${address}`)}` : ""}})`);
    return text(`Resized window to ${width}x${height}`);
  }
);

server.tool(
  "close_window",
  "Close a window. Omit address to close the focused window.",
  { address: z.string().optional() },
  async ({ address }) => {
    await dispatch(["closewindow", address ? `address:${address}` : "activewindow"],
      `hl.dsp.window.close(${address ? luaString(`address:${address}`) : ""})`);
    return text(`Closed window${address ? ` ${address}` : " (focused)"}`);
  }
);

server.tool("list_workspaces", "List all workspaces.", {}, async () => {
  const ws = await runJson("hyprctl", ["workspaces", "-j"]);
  return { content: [{ type: "text", text: JSON.stringify(ws, null, 2) }] };
});

server.tool(
  "switch_workspace",
  "Switch to a workspace by number or name.",
  { workspace: z.union([z.number().int(), z.string()]) },
  async ({ workspace }) => {
    await dispatch(["workspace", String(workspace)], `hl.dsp.focus({workspace=${luaString(String(workspace))}})`);
    return text(`Switched to workspace ${workspace}`);
  }
);

server.tool(
  "move_window_to_workspace",
  "Move a window to a different workspace. Omit address to move the focused window.",
  { workspace: z.union([z.number().int(), z.string()]), address: z.string().optional() },
  async ({ workspace, address }) => {
    const selector = address ? `,address:${address}` : "";
    await dispatch(["movetoworkspace", `${workspace}${selector}`],
      `hl.dsp.window.move({workspace=${luaString(String(workspace))},follow=true${address ? `,window=${luaString(`address:${address}`)}` : ""}})`);
    return text(`Moved window to workspace ${workspace}`);
  }
);

// ---------- Clipboard ----------

server.tool("clipboard_get", "Read the current clipboard text contents.", {}, async () => {
  const { stdout } = await run("wl-paste", ["--no-newline"]);
  return text(stdout as string);
});

server.tool(
  "clipboard_set",
  "Set the clipboard text contents.",
  { text: z.string() },
  async ({ text: t }) => {
    await runDetached("wl-copy", [], t);
    return text(`Clipboard set (${t.length} characters)`);
  }
);

// ---------- Misc ----------

server.tool(
  "wait",
  "Pause for a number of milliseconds. Useful for sequencing input actions.",
  { ms: z.number().int().min(0).max(30_000) },
  async ({ ms }) => {
    await new Promise((r) => setTimeout(r, ms));
    return text(`Waited ${ms}ms`);
  }
);

const transport = new StdioServerTransport();
await server.connect(transport);
