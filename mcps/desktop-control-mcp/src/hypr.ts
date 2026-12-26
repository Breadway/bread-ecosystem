import { run } from "./exec.js";

let modern: Promise<boolean> | undefined;
async function luaDispatchers(): Promise<boolean> {
  modern ??= run("hyprctl", ["version", "-j"]).then(({ stdout }) => {
    const version = JSON.parse(stdout as string).version as string;
    const match = /(?:^|\s)v?(\d+)\.(\d+)/.exec(version);
    if (!match) throw new Error(`Cannot determine Hyprland version: ${version}`);
    return Number(match[1]) > 0 || Number(match[2]) >= 55;
  }).catch(error => { modern = undefined; throw error; });
  return modern;
}

// Decimal byte escapes are valid Lua strings, including quotes/newlines/Unicode.
export function luaString(value: string): string {
  return '"' + Array.from(Buffer.from(value), b => `\\${String(b).padStart(3, "0")}`).join("") + '"';
}

export async function dispatch(legacy: string[], expression: string): Promise<void> {
  await run("hyprctl", ["dispatch", ...(await luaDispatchers() ? [expression] : legacy)]);
}

export async function moveCursor(x: number, y: number): Promise<void> {
  await dispatch(["movecursor", `${x} ${y}`], `hl.dsp.cursor.move({x=${x},y=${y}})`);
}
