import { execFile, spawn } from "node:child_process";
import { desktopEnv } from "./session.js";

export function run(
  cmd: string,
  args: string[],
  opts: { input?: string; encoding?: BufferEncoding | "buffer"; timeoutMs?: number } = {}
): Promise<{ stdout: string | Buffer; stderr: string }> {
  return new Promise((resolve, reject) => {
    const child = execFile(
      cmd,
      args,
      {
        env: desktopEnv(),
        timeout: opts.timeoutMs ?? 10_000,
        maxBuffer: 64 * 1024 * 1024,
        encoding: opts.encoding === "buffer" ? "buffer" : "utf8",
      },
      (err, stdout, stderr) => {
        if (err) {
          reject(new Error(`${cmd} ${args.join(" ")} failed: ${err.message}\n${stderr}`));
          return;
        }
        resolve({ stdout, stderr: stderr.toString() });
      }
    );
    if (opts.input !== undefined) {
      child.stdin?.end(opts.input);
    }
  });
}

// For commands like `wl-copy` that daemonize/stay resident to serve data
// (e.g. the Wayland clipboard source). We only need to know the write
// succeeded, not wait for the process to exit.
export function runDetached(cmd: string, args: string[], input?: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const child = spawn(cmd, args, { env: desktopEnv(), stdio: ["pipe", "ignore", "pipe"] });
    let stderr = "";
    child.stderr?.on("data", (d) => (stderr += d));
    child.once("error", reject);
    child.once("spawn", () => {
      child.stdin?.end(input ?? "");
      resolve();
    });
    // Surface early failures (e.g. binary missing, bad args) without waiting for exit.
    child.once("exit", (code) => {
      if (code !== null && code !== 0) reject(new Error(`${cmd} ${args.join(" ")} failed (${code}): ${stderr}`));
    });
  });
}

export async function runJson<T>(cmd: string, args: string[]): Promise<T> {
  const { stdout } = await run(cmd, args);
  return JSON.parse(stdout as string) as T;
}
