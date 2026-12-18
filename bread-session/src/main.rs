mod backend;
mod store;
mod terminal;

use anyhow::{bail, ensure, Context, Result};
use backend::{Hypr, Window};
use clap::{Parser, Subcommand};
use fs2::FileExt;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::Duration;
use store::{atomic_write, epoch, Binding, LockedStore, PendingLaunch, Record};

#[derive(Parser)]
#[command(
    version,
    about = "Keep Kitty windows, hide them, and restore supported sessions at login"
)]
struct Cli {
    #[arg(long, env = "BREAD_SESSION_STATE_DIR", global = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Capture the desktop layout (default action).
    Capture,
    /// Keep the focused Kitty window and hide it after saving.
    Keep {
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        no_hide: bool,
        /// Explicit conversation ID for a pane running Codex. Single-pane windows only.
        #[arg(long)]
        codex_session: Option<uuid::Uuid>,
    },
    /// List kept windows and their current availability.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Hide a kept window by ID or unique ID prefix.
    Hide { id: String },
    /// Show a kept window on the current workspace (most recent hidden window by default).
    Show {
        id: Option<String>,
        #[arg(long)]
        original: bool,
    },
    /// Stop keeping a window; reveal a hidden window before forgetting it.
    Forget { id: String },
    /// Reconcile kept windows, recreating only missing ones. Never closes extra windows.
    Restore,
    /// Checkpoint currently running kept windows.
    Checkpoint,
    /// Restore once, then checkpoint every ten seconds until this compositor exits.
    Watch,
}

fn select(store: &LockedStore, id: Option<&str>) -> Result<usize> {
    let candidates: Vec<_> = store
        .data
        .records
        .iter()
        .enumerate()
        .filter(|(_, r)| id.map(|id| r.id.starts_with(id)).unwrap_or(r.hidden))
        .map(|(i, _)| i)
        .collect();
    if id.is_none() {
        return candidates.last().copied().context("No hidden kept windows");
    }
    ensure!(
        candidates.len() == 1,
        "Window ID is missing or ambiguous; run bread-session list"
    );
    Ok(candidates[0])
}

fn checkpoint(store: &mut LockedStore, h: &Hypr) -> Result<()> {
    let windows = h.windows()?;
    for record in &mut store.data.records {
        if let Some(w) = record.find(h, &windows) {
            match backend::kitty_socket(w.pid).and_then(|socket| terminal::capture(&w, &socket)) {
                Ok(mut tabs) => {
                    // Keep explicit resume recipes when the foreground tool has returned to a shell.
                    for (t, old) in tabs.iter_mut().zip(&record.tabs) {
                        for (pane, previous) in t.panes.iter_mut().zip(&old.panes) {
                            if previous.fidelity == "codex conversation"
                                && pane.fidelity.starts_with("shell")
                            {
                                pane.argv = previous.argv.clone();
                                pane.fidelity = previous.fidelity.clone();
                            }
                        }
                    }
                    record.tabs = tabs;
                    record.checkpoint_at = epoch();
                    record.checkpoint_error = None;
                    record.binding = Binding::new(h, &w)?;
                    if !w.workspace.name.starts_with("special:") {
                        record.home = w;
                        record.hidden = false;
                    }
                }
                Err(e) => record.checkpoint_error = Some(e.to_string()),
            }
        }
    }
    store.save()
}

fn restore_one(store: &mut LockedStore, h: &Hypr, index: usize) -> Result<Window> {
    let record = store.data.records[index].clone();
    let rule_var = format!("bread_session_start_{}", record.id.replace('-', ""));
    let windows = h.windows()?;
    let class_matches = windows.iter().filter(|w| w.class == record.class()).count();
    ensure!(
        class_matches <= 1,
        "Multiple windows have kept identity {}; refusing to guess",
        record.id
    );
    let window = if let Some(w) = record.find(h, &windows) {
        w
    } else if record
        .pending_launch
        .as_ref()
        .is_some_and(|p| p.instance == h.instance && epoch().saturating_sub(p.at) < 30)
    {
        h.wait_for(|w| w.class == record.class())
            .context("Previous launch is still pending; refusing to launch a duplicate")?
    } else {
        for tab in &record.tabs {
            for pane in &tab.panes {
                ensure!(
                    std::path::Path::new(&pane.cwd).is_dir(),
                    "Saved directory is unavailable: {}",
                    pane.cwd
                );
            }
        }
        let path = store.root.join(format!("{}.kitty", record.id));
        let archive = store.root.join("archives").join(&record.id);
        store::private_dir(&archive)?;
        atomic_write(
            &archive.join(format!(
                "{}-{}.json",
                record.checkpoint_at, record.binding.instance
            )),
            &serde_json::to_vec_pretty(&record)?,
        )?;
        atomic_write(&path, terminal::session_file(&record)?.as_bytes())?;
        let runtime = PathBuf::from(std::env::var("XDG_RUNTIME_DIR")?).join("bread-session");
        store::private_dir(&runtime)?;
        let socket = runtime.join(format!("{}.sock", record.id));
        let argv = vec![
            "kitty".into(),
            "--class".into(),
            record.class(),
            "--start-as".into(),
            "normal".into(),
            "--listen-on".into(),
            format!("unix:{}", socket.display()),
            "--override".into(),
            "allow_remote_control=socket-only".into(),
            "--session".into(),
            path.to_string_lossy().into_owned(),
        ];
        store.data.records[index].pending_launch = Some(PendingLaunch {
            instance: h.instance.clone(),
            at: epoch(),
        });
        store.save()?;
        // Kitty may send a cached maximize request after its first map. Suppress
        // that startup request while reconciling, then release the rule below.
        h.eval(&format!(
            "{rule_var}=hl.window_rule({{name={},match={{class={}}},suppress_event='maximize'}})",
            backend::lua_string(&format!("bread-session-start-{}", record.id)),
            backend::lua_string(&format!("^{}$", record.class()))
        ))?;
        if let Err(e) = h.launch(&argv, &record.hidden_workspace()) {
            store.data.records[index].pending_launch = None;
            store.save()?;
            return Err(e);
        }
        h.wait_for(|w| w.class == record.class())?
    };
    store.data.records[index].binding = Binding::new(h, &window)?;
    store.data.records[index].pending_launch = None;
    store.save()?;
    let target = if record.hidden {
        record.hidden_workspace()
    } else {
        record.home.workspace.name.clone()
    };
    if window.workspace.name != target {
        h.move_to(&window, &target)?;
    }
    if record.binding.pid != window.pid || record.binding.instance != h.instance {
        std::thread::sleep(Duration::from_millis(200));
    }
    h.restore_flags(&window, &record.home)?;
    h.eval(&format!(
        "if {rule_var} ~= nil then {rule_var}:set_enabled(false) end"
    ))?;
    // Verify the visibility boundary rather than trusting dispatch success alone.
    h.wait_for(|w| w.address == window.address && w.workspace.name == target)
}

fn restore(store: &mut LockedStore, h: &Hypr) -> Result<()> {
    let mut failures = Vec::new();
    for i in 0..store.data.records.len() {
        let id = store.data.records[i].id.clone();
        match restore_one(store, h, i) {
            Ok(_) => println!("ready {id}"),
            Err(e) => {
                store.data.records[i].checkpoint_error = Some(e.to_string());
                store.save()?;
                failures.push(format!("{id}: {e:#}"));
            }
        }
    }
    if !failures.is_empty() {
        bail!("{}", failures.join("\n"));
    }
    Ok(())
}

fn show(store: &mut LockedStore, h: &Hypr, i: usize, original: bool) -> Result<()> {
    let target = if original {
        store.data.records[i].home.workspace.name.clone()
    } else {
        h.json("activeworkspace")?["name"]
            .as_str()
            .context("No active workspace")?
            .into()
    };
    ensure!(
        !target.starts_with("special:"),
        "Choose a normal workspace before showing a kept window"
    );
    let w = restore_one(store, h, i)?;
    store.data.records[i].hidden = false;
    store.data.records[i].home.workspace.name = target.clone();
    store.save()?;
    h.move_to(&w, &target)?;
    h.eval(&format!(
        "hl.dispatch(hl.dsp.focus({{window={}}}))",
        backend::lua_string(&format!("address:{}", w.address))
    ))?;
    Ok(())
}

fn execute(cli: Cli) -> Result<()> {
    let root = cli.state_dir.unwrap_or(
        dirs::state_dir()
            .context("State directory unavailable")?
            .join("bread-session"),
    );
    let action = cli.command.unwrap_or(Action::Capture);
    // Listing remains useful before login or when the compositor is unavailable.
    if let Action::List { json } = action {
        let store = LockedStore::open(&root)?;
        let h = Hypr::connect().ok();
        let windows = h
            .as_ref()
            .and_then(|h| h.windows().ok())
            .unwrap_or_default();
        if json {
            println!("{}", serde_json::to_string_pretty(&store.data)?);
        } else {
            for r in &store.data.records {
                let running = h.as_ref().is_some_and(|h| r.find(h, &windows).is_some());
                println!(
                    "{}\t{}\t{}\t{}",
                    r.id,
                    if r.hidden { "hidden" } else { "shown" },
                    if running { "running" } else { "saved" },
                    r.name
                );
                if let Some(error) = &r.checkpoint_error {
                    println!("  checkpoint: {error}");
                }
            }
        }
        return Ok(());
    }
    let h = Hypr::connect()?;
    if let Action::Watch = action {
        store::private_dir(&root)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(root.join("watch.lock"))?;
        let mut lock = lock;
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        while let Err(e) = lock.try_lock_exclusive() {
            let mut owner = String::new();
            lock.seek(SeekFrom::Start(0))?;
            lock.read_to_string(&mut owner)?;
            if owner.trim() == h.instance || std::time::Instant::now() >= deadline {
                return Err(e).context("A bread-session watcher already owns this state directory");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        lock.set_len(0)?;
        lock.seek(SeekFrom::Start(0))?;
        lock.write_all(h.instance.as_bytes())?;
        lock.sync_all()?;
        {
            let mut store = LockedStore::open(&root)?;
            if let Err(e) = restore(&mut store, &h) {
                eprintln!("Restore incomplete: {e:#}");
            }
        }
        let mut next_checkpoint = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            std::thread::sleep(Duration::from_secs(1));
            if h.windows().is_err() {
                return Ok(());
            }
            if std::time::Instant::now() < next_checkpoint {
                continue;
            }
            let mut store = LockedStore::open(&root)?;
            if let Err(e) = checkpoint(&mut store, &h) {
                eprintln!("Checkpoint failed: {e:#}");
            }
            next_checkpoint = std::time::Instant::now() + Duration::from_secs(10);
        }
    }
    let mut store = LockedStore::open(&root)?;
    match action {
        Action::Capture => println!("{}", store.capture(&h)?.display()),
        Action::Keep {
            window,
            name,
            no_hide,
            codex_session,
        } => {
            let windows = h.windows()?;
            let address = match window {
                Some(address) => address,
                None => h.json("activewindow")?["address"]
                    .as_str()
                    .context("No focused window")?
                    .into(),
            };
            let w = windows
                .iter()
                .find(|w| w.address == address)
                .context("Window not found")?
                .clone();
            ensure!(
                w.class == "kitty" || w.class.starts_with("bread-session-"),
                "Only Kitty windows are supported initially"
            );
            let index = if let Some(i) = store
                .data
                .records
                .iter()
                .position(|r| r.find(&h, &windows).is_some_and(|x| x.address == w.address))
            {
                i
            } else {
                ensure!(
                    !w.workspace.name.starts_with("special:"),
                    "Keep the window from its normal workspace first"
                );
                let socket = backend::kitty_socket(w.pid)?;
                let mut tabs = terminal::capture(&w, &socket)?;
                if let Some(id) = codex_session {
                    ensure!(
                        tabs.len() == 1 && tabs[0].panes.len() == 1,
                        "Specify a Codex ID only for a single-pane window"
                    );
                    tabs[0].panes[0].argv = vec!["codex".into(), "resume".into(), id.to_string()];
                    tabs[0].panes[0].fidelity = "codex conversation".into();
                }
                store.data.records.push(Record {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: name.clone().unwrap_or_else(|| w.title.clone()),
                    hidden: !no_hide,
                    home: w.clone(),
                    binding: Binding::new(&h, &w)?,
                    tabs,
                    checkpoint_at: epoch(),
                    checkpoint_error: None,
                    pending_launch: None,
                });
                store.data.records.len() - 1
            };
            if let Some(name) = name {
                store.data.records[index].name = name;
            }
            store.data.records[index].hidden = !no_hide;
            store.save()?;
            if !no_hide {
                h.move_to(&w, &store.data.records[index].hidden_workspace())?;
            }
            let record = &store.data.records[index];
            println!("kept {} {}", record.id, record.name);
            for t in &record.tabs {
                for p in &t.panes {
                    println!("  restores: {} ({})", p.fidelity, p.cwd);
                }
            }
        }
        Action::Hide { id } => {
            checkpoint(&mut store, &h)?;
            let i = select(&store, Some(&id))?;
            store.data.records[i].hidden = true;
            store.save()?;
            restore_one(&mut store, &h, i)?;
        }
        Action::Show { id, original } => {
            let i = select(&store, id.as_deref())?;
            show(&mut store, &h, i, original)?;
        }
        Action::Forget { id } => {
            let i = select(&store, Some(&id))?;
            if store.data.records[i].hidden
                && store.data.records[i].find(&h, &h.windows()?).is_some()
            {
                show(&mut store, &h, i, false)?;
            }
            let removed = store.data.records.remove(i);
            store.save()?;
            let path = root.join(format!("{}.kitty", removed.id));
            if path.exists() {
                std::fs::remove_file(path)?;
            }
            println!("forgot {}", removed.id);
        }
        Action::Restore => restore(&mut store, &h)?,
        Action::Checkpoint => checkpoint(&mut store, &h)?,
        Action::Watch | Action::List { .. } => unreachable!(),
    }
    Ok(())
}

fn main() {
    if let Err(e) = execute(Cli::parse()) {
        eprintln!("bread-session: {e:#}");
        std::process::exit(1);
    }
}
