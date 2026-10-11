# bread-session

Keep Kitty terminal windows, hide them out of the way, and recreate their
supported sessions at the next login. The CLI and watcher are Rust. Python is
used only by the isolated integration test harness and the earlier capture
experiment, never by the installed application.

## Use

```sh
bread-session keep                   # keep and hide the focused Kitty window
bread-session keep --no-hide         # keep it without hiding it
bread-session list                   # IDs, visibility and running/saved status
bread-session show                   # show the most recently kept hidden window
bread-session show ID                # show it on the current workspace
bread-session show ID --original     # show it on its saved workspace
bread-session hide ID                # checkpoint and hide it again
bread-session forget ID              # reveal if running, then stop keeping it
bread-session restore                # reconcile and recreate missing kept windows
bread-session checkpoint             # refresh the current kept-window checkpoints
bread-session                       # capture compositor state to desktop.json
```

IDs accept a unique prefix. Showing a window retains its persistence. Closing
a kept terminal does not forget it; it returns at the next restore/login.
`forget` removes the restore record, does not close the terminal, and keeps
older text archives available on disk.

Each kept window has its own hidden special workspace. Its programs continue
running while hidden. At login the watcher recreates missing kept windows,
preserves their hidden/shown status, and checkpoints running windows every ten
seconds. It exits when its compositor disappears. A new login waits for the
previous watcher to release its lock.

## What comes back

- Working directories, tab and pane counts, layout names, selected tabs/panes,
  and window placement/flags where exposed by Hyprland.
- A Claude conversation when its exact ID can be read from the local process
  registry and its process start identity matches.
- A Codex conversation when explicitly supplied for a single-pane window:
  `bread-session keep --codex-session UUID`. Later checkpoints preserve that
  recipe. Inferred IDs are never resumed automatically.
- A shell in the saved directory for other foreground applications. Arbitrary
  builds, SSH sessions, scripts, and process trees are not replayed. The
  `keep` output reports each pane's restore capability.
- Archived visible terminal text, scrollback and alternate-buffer text.
  These remain archives; they are not injected into a running shell or TUI.

A reboot destroys local process memory. Unsaved interactive input and an
arbitrary program's in-memory execution state do not survive. Original
environment variables are not copied. Missing directories produce a clear
restore failure while retaining the saved record. Kitty split-tree details
are captured as evidence, but only layout name and pane count are recreated
in this first version. Exact Hyprland tiling trees are also unavailable.

`capture` saves compositor windows, monitors, workspaces, focus, layer surfaces
and workspace rules. `restore` currently acts on the kept-terminal list;
generic browser/media/application restore adapters are future work.

## Install locally on BOS

```sh
cargo build --release --locked -p bread-session
bash bread-session/contrib/install-user.sh target/release/bread-session
```

The installer copies the binary to `~/.local/bin/bread-session`, backs up
`~/.config/hypr/binds.json` and `autostart.json`, adds the watcher to BOS's
per-session autostart, and registers two unused shortcuts:

- **Super+Ctrl+H:** keep and hide the focused terminal.
- **Super+Ctrl+Shift+H:** show the most recently kept hidden terminal.

It checks for shortcut conflicts and preserves unrelated entries. Runtime
binding registration does not reload the compositor or move existing windows.
`--no-activate` writes the installation/configuration without registering live
bindings or starting the watcher. Reinstalling does not duplicate entries.

Existing Kitty windows need socket remote control configured, for example:

```conf
allow_remote_control socket-only
listen_on unix:/tmp/kitty-bread-{kitty_pid}
```

The local capture investigation confirmed this is already enabled on the
development machine. The installer does not change Kitty's configuration.
Recreated terminals use their own private IPC socket and enable socket-only
control for that instance.

## Storage and restore behavior

State lives in `$XDG_STATE_HOME/bread-session`, defaulting to
`~/.local/state/bread-session`. `--state-dir` or `BREAD_SESSION_STATE_DIR`
selects another store, which is required for isolated testing.

- `state.json`: versioned restore recipes, live bindings, terminal text and
  checkpoint errors.
- `archives/ID/`: pre-recreation checkpoints, retaining text from earlier
  sessions even after new checkpoints arrive. Archives are not pruned yet.
- `ID.kitty`: generated native Kitty session description.
- `desktop.json`: most recent explicit compositor capture.
- `watch.log`: local watcher output when installed by the shell installer.

Directories are private (0700), records and archives are 0600, updates use
fsync plus atomic rename, and a shared file lock serializes mutations and
restore requests. Invalid/unknown state is preserved and reported instead of
being reset. Saved text, paths and commands can contain personal information.

Within one compositor session, matching requires the boot ID, instance,
window address, PID and process start time. Recreated windows get a unique
application ID. A pending-launch record avoids a second launch during a slow
startup. Restore leaves unrelated windows alone, checks operation replies and
then verifies window state. Floating state is reconciled with observed flags
because Hyprland 0.56.2 ignores float's `action` field. A temporary per-window
rule suppresses Kitty's cached startup maximize request while placement is
restored; normal maximize controls are released afterward.

## Test without touching the live desktop

```sh
cargo test --locked -p bread-session
cargo clippy --locked -p bread-session -- -D warnings
python3 bread-session/tests/headless.py --binary target/debug/bread-session
python3 bread-session/tests/install.py --binary target/debug/bread-session
```

The test uses private HOME, config, state, runtime and D-Bus directories. It
starts headless Weston, a test-only Wayland compatibility proxy for the
installed Aquamarine protocol mismatch, and a separate Hyprland with a
headless output. It never connects to the live compositor socket or starts
test clients on its display. All test processes are stopped on exit.

It exercises three real Kitty windows, extra panes/tabs, quoted directory
names, floating placement, keep/hide/show, repeated/concurrent restore,
watcher exclusion, forgetting without closing, and active installation with
repeatable shortcuts and a watcher that survives installer exit. It terminates the test
compositor and its terminals, starts a new compositor, and verifies that the
login watcher recreates the saved terminals while they remain hidden. This
tests a desktop-session restart, not a physical machine reboot.

The harness prints its artifact directory under `/tmp/bs-test.*`, including
logs, screenshots and `result.json` when successful. Unit tests cover process
identity matching, shell-quote injection, invalid state preservation, and
atomic private writes.
