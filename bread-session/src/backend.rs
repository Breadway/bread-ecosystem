use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::env;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Workspace {
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Window {
    pub address: String,
    pub pid: u32,
    pub class: String,
    pub title: String,
    pub workspace: Workspace,
    pub at: [i32; 2],
    pub size: [i32; 2],
    pub floating: bool,
    pub fullscreen: u8,
    pub monitor: i32,
}

pub struct Hypr {
    pub instance: String,
    pub boot: String,
    socket: PathBuf,
}

impl Hypr {
    pub fn connect() -> Result<Self> {
        let instance =
            env::var("HYPRLAND_INSTANCE_SIGNATURE").context("Run inside a Hyprland session")?;
        // Refuse to discover another session when this environment is stale.
        let runtime = env::var("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is required")?;
        let socket = PathBuf::from(runtime)
            .join("hypr")
            .join(&instance)
            .join(".socket.sock");
        let h = Self {
            instance,
            boot: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
                .trim()
                .into(),
            socket,
        };
        h.windows()?;
        Ok(h)
    }

    pub fn request(&self, request: &str) -> Result<String> {
        let mut socket =
            UnixStream::connect(&self.socket).context("Connect to the specified compositor")?;
        socket.set_read_timeout(Some(Duration::from_secs(3)))?;
        socket.set_write_timeout(Some(Duration::from_secs(3)))?;
        socket.write_all(request.as_bytes())?;
        socket.shutdown(std::net::Shutdown::Write)?;
        let mut response = String::new();
        socket.read_to_string(&mut response)?;
        Ok(response)
    }

    pub fn json(&self, command: &str) -> Result<Value> {
        serde_json::from_str(&self.request(&format!("j/{command}"))?)
            .context("Parse compositor response")
    }

    pub fn windows(&self) -> Result<Vec<Window>> {
        Ok(serde_json::from_value(self.json("clients")?)?)
    }

    pub fn eval(&self, expression: &str) -> Result<()> {
        let reply = self.request(&format!("eval {expression}"))?;
        if reply.trim() != "ok" {
            bail!("Hyprland rejected {expression}: {reply}");
        }
        Ok(())
    }

    pub fn move_to(&self, window: &Window, workspace: &str) -> Result<()> {
        self.eval(&format!(
            "hl.dispatch(hl.dsp.window.move({{workspace={},follow=false,window={}}}))",
            lua_string(workspace),
            lua_string(&format!("address:{}", window.address))
        ))?;
        self.wait_for(|w| w.address == window.address && w.workspace.name == workspace)?;
        Ok(())
    }

    pub fn wait_for(&self, matches: impl Fn(&Window) -> bool) -> Result<Window> {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(w) = self.windows()?.into_iter().find(&matches) {
                return Ok(w);
            }
            if Instant::now() > deadline {
                bail!("Timed out waiting for the expected window state");
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    pub fn launch(&self, argv: &[String], workspace: &str) -> Result<()> {
        let command = argv
            .iter()
            .map(|s| shell_quote(s))
            .collect::<Vec<_>>()
            .join(" ");
        // exec rules apply before map: restored windows do not flash or steal focus.
        self.eval(&format!(
            "hl.dispatch(hl.dsp.exec_cmd({},{{workspace={},no_focus=true}}))",
            lua_string(&command),
            lua_string(&format!("{workspace} silent"))
        ))
    }

    pub fn restore_flags(&self, current: &Window, saved: &Window) -> Result<()> {
        let selector = lua_string(&format!("address:{}", current.address));
        let live = self
            .windows()?
            .into_iter()
            .find(|w| w.address == current.address)
            .context("Window disappeared")?;
        // Hyprland 0.56.2 ignores float's action field and always toggles.
        // Compare actual state and toggle only on a mismatch, then verify.
        if live.fullscreen != 0 && (live.fullscreen != saved.fullscreen || saved.floating) {
            self.eval(&format!("hl.dispatch(hl.dsp.window.fullscreen_state({{internal=0,client=0,window={selector}}}))"))?;
        }
        if live.floating != saved.floating {
            self.eval(&format!(
                "hl.dispatch(hl.dsp.window.float({{window={selector}}}))"
            ))?;
        }
        if saved.floating
            && (live.size != saved.size || live.at != saved.at || live.fullscreen != 0)
        {
            self.eval(&format!(
                "hl.dispatch(hl.dsp.window.resize({{x={},y={},relative=false,window={selector}}}))",
                saved.size[0], saved.size[1]
            ))?;
            self.eval(&format!(
                "hl.dispatch(hl.dsp.window.move({{x={},y={},relative=false,window={selector}}}))",
                saved.at[0], saved.at[1]
            ))?;
        }
        let live = self
            .windows()?
            .into_iter()
            .find(|w| w.address == current.address)
            .context("Window disappeared")?;
        if live.fullscreen != saved.fullscreen {
            self.eval(&format!("hl.dispatch(hl.dsp.window.fullscreen_state({{internal={},client=0,window={selector}}}))", saved.fullscreen))?;
        }
        self.wait_for(|w| {
            w.address == current.address
                && w.floating == saved.floating
                && w.fullscreen == saved.fullscreen
                && (!saved.floating
                    || saved.fullscreen != 0
                    || (w.size == saved.size && w.at == saved.at))
        })?;
        Ok(())
    }
}

pub fn lua_string(s: &str) -> String {
    // JSON strings are not Lua strings for control characters (JSON uses \u).
    let mut out = String::from("\"");
    for b in s.as_bytes() {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0..=31 | 127..=255 => out.push_str(&format!("\\{b:03}")),
            _ => out.push(*b as char),
        }
    }
    out.push('"');
    out
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn start_ticks(pid: u32) -> Result<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    Ok(stat
        .rsplit_once(')')
        .context("Invalid proc stat")?
        .1
        .split_whitespace()
        .nth(19)
        .context("Missing process start time")?
        .into())
}

pub fn kitty_socket(pid: u32) -> Result<String> {
    // Read only KITTY_LISTEN_ON, never persist the rest of a process environment.
    let children =
        std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap_or_default();
    for child in children.split_whitespace() {
        if let Ok(bytes) = std::fs::read(format!("/proc/{child}/environ")) {
            for value in bytes.split(|b| *b == 0) {
                if let Some(sock) = value.strip_prefix(b"KITTY_LISTEN_ON=unix:") {
                    let path = String::from_utf8_lossy(sock).into_owned();
                    if Path::new(&path).exists() {
                        return Ok(format!("unix:{path}"));
                    }
                }
            }
        }
    }
    let default = format!("/tmp/kitty-bread-{pid}");
    if Path::new(&default).exists() {
        return Ok(format!("unix:{default}"));
    }
    bail!("Kitty IPC socket unavailable. Enable socket-only remote control and listen_on; see bread-session/README.md")
}

pub fn run(argv: &[String]) -> Result<String> {
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Drain concurrently: a large scrollback can exceed the pipe buffer.
    let mut stdout = child.stdout.take().context("stdout pipe")?;
    let mut stderr = child.stderr.take().context("stderr pipe")?;
    let output = std::thread::spawn(move || {
        let mut b = Vec::new();
        stdout.read_to_end(&mut b).map(|_| b)
    });
    let error = std::thread::spawn(move || {
        let mut b = Vec::new();
        stderr.read_to_end(&mut b).map(|_| b)
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Command timed out: {}", argv[0]);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = output
        .join()
        .map_err(|_| anyhow::anyhow!("stdout reader failed"))??;
    let stderr = error
        .join()
        .map_err(|_| anyhow::anyhow!("stderr reader failed"))??;
    if !status.success() {
        bail!("{}: {}", argv[0], String::from_utf8_lossy(&stderr));
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

pub fn kitty(socket: &str, args: &[&str]) -> Result<String> {
    let mut argv: Vec<String> = vec!["kitty".into(), "@".into(), "--to".into(), socket.into()];
    argv.extend(args.iter().map(|s| (*s).into()));
    run(&argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_does_not_execute_text_from_window_titles_or_paths() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("must-not-exist");
        let text = format!(
            "a 'quote' $(touch {}) `touch {}`\nλ",
            target.display(),
            target.display()
        );
        let output = Command::new("/bin/sh")
            .args(["-c", &format!("printf %s {}", shell_quote(&text))])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), text);
        assert!(!target.exists());
    }

    #[test]
    fn a_window_binding_cannot_match_another_compositor_or_reused_process() {
        let mut h = Hypr {
            instance: "isolated-one".into(),
            boot: "boot-one".into(),
            socket: PathBuf::new(),
        };
        let mut w = Window {
            address: "0x123".into(),
            pid: std::process::id(),
            class: "kitty".into(),
            title: String::new(),
            workspace: Workspace { name: "1".into() },
            at: [0, 0],
            size: [100, 100],
            floating: false,
            fullscreen: 0,
            monitor: 0,
        };
        let binding = crate::store::Binding::new(&h, &w).unwrap();
        assert!(binding.matches(&h, &w));
        h.instance = "isolated-two".into();
        assert!(!binding.matches(&h, &w));
        h.instance = "isolated-one".into();
        w.pid = u32::MAX;
        assert!(!binding.matches(&h, &w));
    }
}
