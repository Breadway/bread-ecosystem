use crate::backend::{kitty, shell_quote, start_ticks, Window};
use crate::store::{Pane, Record, Tab};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::path::Path;

fn string(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().into()
}

fn home() -> Result<std::path::PathBuf> {
    dirs::home_dir().context("HOME is unavailable")
}

fn command(pane: &Value) -> Result<(Vec<String>, String)> {
    let candidates = pane["foreground_processes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for process in candidates {
        let Some(pid) = process["pid"].as_u64() else {
            continue;
        };
        let path = home()?.join(format!(".claude/sessions/{pid}.json"));
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(registry) = serde_json::from_slice::<Value>(&bytes) {
                let id = registry["sessionId"].as_str().unwrap_or_default();
                let ticks = start_ticks(pid as u32).unwrap_or_default();
                if uuid::Uuid::parse_str(id).is_ok()
                    && registry["procStart"].as_str() == Some(&ticks)
                {
                    return Ok((
                        vec!["claude".into(), "--resume".into(), id.into()],
                        "claude conversation".into(),
                    ));
                }
            }
        }
        // After restoration, the explicit resume arguments remain authoritative.
        let argv: Vec<_> = process["cmdline"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str())
            .collect();
        if argv.len() >= 3
            && Path::new(argv[0]).file_name().is_some_and(|n| n == "codex")
            && argv[1] == "resume"
            && uuid::Uuid::parse_str(argv[2]).is_ok()
        {
            return Ok((
                argv[..3].iter().map(|s| (*s).into()).collect(),
                "codex conversation".into(),
            ));
        }
    }
    let first = pane["cmdline"][0].as_str().unwrap_or("/bin/sh");
    let shell = match Path::new(first).file_name().and_then(|s| s.to_str()) {
        Some("bash" | "zsh" | "fish" | "sh" | "dash" | "nu") => first,
        _ => "/bin/sh",
    };
    // No command tree replay: a foreground ssh/build/script may have side effects.
    Ok((
        vec![shell.into()],
        "shell and directory; foreground job is not resumed".into(),
    ))
}

pub fn capture(window: &Window, socket: &str) -> Result<Vec<Tab>> {
    let listing: Value = serde_json::from_str(&kitty(socket, &["ls"])?)?;
    let os_windows = listing.as_array().context("Invalid Kitty window listing")?;
    ensure!(
        os_windows.len() == 1,
        "This Kitty process owns multiple OS windows; independent mapping is not supported yet"
    );
    let mut result = Vec::new();
    for t in os_windows[0]["tabs"]
        .as_array()
        .context("Missing Kitty tabs")?
    {
        let mut tab = Tab {
            title: string(t, "title"),
            layout: string(t, "layout"),
            panes: vec![],
            active: 0,
            is_active: t["is_active"].as_bool().unwrap_or(false),
            layout_state: t["layout_state"].clone(),
        };
        for pane in t["windows"].as_array().context("Missing Kitty panes")? {
            let id = pane["id"].as_u64().context("Missing pane ID")?;
            let matching = format!("id:{id}");
            let text = |extent| {
                kitty(
                    socket,
                    &[
                        "get-text",
                        "--match",
                        &matching,
                        "--extent",
                        extent,
                        "--ansi",
                        "--add-cursor",
                    ],
                )
            };
            let (argv, fidelity) = command(pane)?;
            let cwd = string(pane, "cwd");
            ensure!(
                !cwd.is_empty() && !cwd.contains('\n'),
                "Unsupported pane directory"
            );
            if pane["is_active"].as_bool() == Some(true) {
                tab.active = tab.panes.len();
            }
            tab.panes.push(Pane {
                title: string(pane, "title"),
                cwd,
                argv,
                fidelity,
                screen: text("screen")?,
                scrollback: text("all")?,
                alternate: text("alternate_scrollback")?,
            });
        }
        ensure!(!tab.panes.is_empty(), "Kitty tab has no panes");
        result.push(tab);
    }
    if result.is_empty() {
        bail!("No tabs captured for {}", window.title);
    }
    Ok(result)
}

pub fn session_file(record: &Record) -> Result<String> {
    let mut lines = Vec::new();
    for (i, tab) in record.tabs.iter().enumerate() {
        ensure!(!tab.title.contains(['\n', '\r']), "Unsupported tab title");
        ensure!(
            tab.layout
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "Invalid Kitty layout"
        );
        if i > 0 {
            lines.push(format!("new_tab {}", tab.title));
        }
        lines.push(format!("layout {}", tab.layout));
        for (pane_index, pane) in tab.panes.iter().enumerate() {
            ensure!(
                !pane.cwd.contains(['\n', '\r']),
                "Unsupported directory name"
            );
            let args = pane
                .argv
                .iter()
                .map(|s| shell_quote(s))
                .collect::<Vec<_>>()
                .join(" ");
            lines.push(format!(
                "launch --cwd {} --title {} {args}",
                shell_quote(&pane.cwd),
                shell_quote(&pane.title.replace(['\n', '\r'], " "))
            ));
            if pane_index == tab.active {
                lines.push("focus".into());
            }
        }
    }
    if let Some(active) = record.tabs.iter().position(|t| t.is_active) {
        lines.push(format!("focus_tab {active}"));
    }
    Ok(lines.join("\n") + "\n")
}
