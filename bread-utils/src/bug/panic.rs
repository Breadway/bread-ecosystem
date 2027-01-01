//! Rust panic reporting: a panic hook that sends a `panic` marker (message,
//! location, stack as module + offset + build-id) to breadd before the
//! previous hook runs.
//!
//! Raw instruction pointers are captured with `backtrace(3)` and mapped to
//! modules via `/proc/self/maps`, so stripped release binaries still produce
//! stacks the server can symbolicate from the build-id. This runs in normal
//! code, not in a signal handler, so the allocation and loader locks inside
//! `backtrace(3)` are fine here (see [`native`](super::native) for the signal
//! path).
//!
//! The hook must never make a bad situation worse: it is re-entrancy guarded,
//! every step is wrapped in `catch_unwind`, and the send runs on a helper
//! thread with a short deadline so a wedged breadd cannot delay process exit.
//! Message, location and module paths are redacted by [`Scrubber`] before
//! they are serialized.

use std::cell::Cell;
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::maps::Layout;
use super::scrub::{self, Scrubber};
use super::send_request;

/// What a report says in place of a panic message the app asked to withhold.
pub const OMITTED: &str = "(message omitted by the app)";

/// Most frames reported.
pub const MAX_FRAMES: usize = 64;
const SEND_DEADLINE: Duration = Duration::from_millis(400);
/// A function is never larger than this for the probe-depth search.
const PROBE_SPAN: u64 = 4096;

/// Where and how panic reports are sent. Process-wide: the most recent
/// [`configure`] call wins.
#[derive(Debug, Clone)]
pub struct Config {
    pub app: String,
    pub version: Option<String>,
    pub socket: PathBuf,
    /// Directory where a panic marker is spooled before the send attempt, so
    /// breadd can ingest it later when the daemon was down or slow.
    pub spool_dir: PathBuf,
    pub include_message: bool,
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);
static SPOOL_SEQ: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Whether the running executable looks installed (parent directory `bin`),
/// matching bread-bug's `is_installed_exe`. Stored in the spool file so
/// breadd can drop test-build markers the same way it drops their IPC marker.
fn exe_installed() -> Option<bool> {
    let exe = std::env::current_exe().ok()?;
    let exe = exe.to_string_lossy();
    let exe = exe.strip_suffix(" (deleted)").unwrap_or(&exe);
    let parent = Path::new(exe).parent()?.file_name()?;
    Some(parent == "bin")
}

/// Write a durable copy of a panic marker before trying the socket. Returns
/// the file name for breadd to remove once it has recorded the marker.
fn spool_marker(dir: &Path, params: &Value) -> Option<String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .ok()?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));

    let mut payload = params.clone();
    if let Some(installed) = exe_installed() {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("installed".into(), Value::Bool(installed));
        }
    }
    let body = serde_json::to_vec(&payload).ok()?;
    let at = now_ms();
    let seq = SPOOL_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("{at}-{}-{seq}.json", std::process::id());
    let path = dir.join(&name);
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .ok()?;
    if file.write_all(&body).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    let _ = file.sync_all();
    drop(file);
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    Some(name)
}

thread_local! {
    static IN_HOOK: Cell<bool> = const { Cell::new(false) };
    static PROBE: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Frames between the hook and the panicking function, measured once when
/// the hook is installed by panicking on purpose.
static DEPTH: OnceLock<usize> = OnceLock::new();

fn config() -> MutexGuard<'static, Option<Config>> {
    CONFIG.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Turn panic reporting on with `cfg`, installing the hook on first use.
pub fn configure(cfg: Config) {
    *config() = Some(cfg);
    ensure_hook();
}

/// Turn panic reporting off. The hook stays installed but reports nothing.
pub fn disable() {
    *config() = None;
}

/// Raw return addresses of the current stack, innermost first.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn capture_ips(max: usize) -> Vec<u64> {
    let mut buf = [std::ptr::null_mut::<libc::c_void>(); MAX_FRAMES + 32];
    let want = (max).min(buf.len()) as libc::c_int;
    // SAFETY: `buf` has at least `want` slots; backtrace writes at most that many.
    let n = unsafe { libc::backtrace(buf.as_mut_ptr(), want) };
    buf.iter()
        .take(n.max(0) as usize)
        .map(|p| *p as u64)
        .collect()
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn capture_ips(_max: usize) -> Vec<u64> {
    Vec::new()
}

#[inline(never)]
fn probe_site() {
    // Panics on purpose so the hook can measure its own depth.
    std::panic::panic_any(ProbePanic);
}

struct ProbePanic;

/// Where `ips` first enters `probe_site`, i.e. how many frames the hook and
/// panic machinery add above a panic site.
fn depth_of_probe(ips: &[u64]) -> Option<usize> {
    let start = probe_site as *const () as usize as u64;
    ips.iter()
        .position(|ip| *ip > start && *ip <= start + PROBE_SPAN)
}

fn measure_depth() -> usize {
    // catch_unwind cannot recover an abort-strategy panic. Keep the full
    // stack in those consumers rather than crashing during hook setup.
    if cfg!(panic = "abort") {
        return 0;
    }
    PROBE.with(|p| p.set(Some(0)));
    let _ = std::panic::catch_unwind(probe_site);
    let measured = PROBE.with(|p| p.take()).filter(|d| *d != 0);
    measured.map_or(0, |d| d.saturating_sub(1))
}

fn payload_message(info: &PanicHookInfo<'_>) -> String {
    let p = info.payload();
    p.downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "Box<dyn Any>".to_string())
}

/// Build the `bug.marker` params for a panic. Separate from the hook so it
/// can be tested without panicking. Every string that leaves the process
/// goes through `scrub`.
#[allow(clippy::too_many_arguments)]
pub fn marker_params(
    scrub: &Scrubber,
    app: &str,
    version: Option<&str>,
    exe_build_id: Option<&str>,
    message: &str,
    location: Option<&str>,
    ips: &[u64],
    layout: &Layout,
) -> Value {
    let frames: Vec<Value> = ips
        .iter()
        .take(MAX_FRAMES)
        .filter_map(|ip| {
            let (m, off) = layout.locate(*ip)?;
            Some(json!({
                "module": scrub.redact(&m.path),
                "offset": off,
                "build_id": m.build_id,
            }))
        })
        .collect();
    json!({
        "app": app,
        "marker": {
            "kind": "panic",
            "app_version": version,
            "build_id": exe_build_id,
            "message": scrub.redact(message).chars().take(2000).collect::<String>(),
            "location": location.map(|l| scrub.redact(l)),
            "pid": std::process::id(),
            "frames": frames,
        }
    })
}

fn exe_build_id(layout: &Layout) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let exe = exe.to_str()?;
    layout
        .modules
        .iter()
        .find(|m| m.path == exe)
        .and_then(|m| m.build_id.clone())
}

/// Install the hook once and measure its depth. Idempotent.
fn ensure_hook() {
    let _ = DEPTH.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !IN_HOOK.with(|f| f.replace(true)) {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    report(info);
                }));
                IN_HOOK.with(|f| f.set(false));
            }
            // The install-time probe is silent: no message from the old hook.
            if PROBE.with(Cell::get).is_none() {
                prev(info);
            }
        }));
        measure_depth()
    });
}

fn report(info: &PanicHookInfo<'_>) {
    let mut ips = capture_ips(MAX_FRAMES + 16);
    // The install-time probe takes the same path as a real panic up to here,
    // which is what makes its measured depth valid for real panics.
    if PROBE.with(Cell::get).is_some() {
        PROBE.with(|p| p.set(depth_of_probe(&ips).map(|d| d + 1)));
        return;
    }
    let skip = DEPTH.get().copied().unwrap_or(0);
    ips.drain(..skip.min(ips.len()));

    let cfg = {
        let Ok(guard) = CONFIG.try_lock() else {
            return;
        };
        match guard.as_ref() {
            Some(c) => c.clone(),
            None => return,
        }
    };
    let layout = Layout::current();
    let scrub = scrub::process_default();
    let message = if cfg.include_message {
        payload_message(info)
    } else {
        OMITTED.to_string()
    };
    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
    let mut params = marker_params(
        scrub,
        &cfg.app,
        cfg.version.as_deref(),
        exe_build_id(&layout).as_deref(),
        &message,
        location.as_deref(),
        &ips,
        &layout,
    );
    if let Some(marker) = params.get_mut("marker").and_then(Value::as_object_mut) {
        marker.insert("t".into(), json!(now_ms()));
    }
    if let Some(name) = spool_marker(&cfg.spool_dir, &params) {
        if let Some(obj) = params.as_object_mut() {
            obj.insert("spool".into(), Value::String(name));
        }
    }
    let socket = cfg.socket;
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("bug-panic-send".into())
        .spawn(move || {
            send_request(&socket, "bug.marker", params);
            let _ = tx.send(());
        });
    if spawned.is_ok() {
        let _ = rx.recv_timeout(SEND_DEADLINE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bug::maps::{Module, Region};

    fn layout() -> Layout {
        Layout {
            modules: vec![Module {
                path: "/usr/bin/app".into(),
                build_id: Some("aabb".into()),
                base: 0x1000,
                is_dyn: true,
            }],
            regions: vec![Region {
                start: 0x2000,
                end: 0x3000,
                module: 0,
            }],
        }
    }

    #[test]
    fn marker_params_map_ips_to_modules_and_drop_unknown_ones() {
        let s = Scrubber::new(None, None);
        let p = marker_params(
            &s,
            "clip",
            Some("0.3"),
            Some("aabb"),
            "boom",
            Some("src/a.rs:1:2"),
            &[0x2100, 0x9999, 0x2200],
            &layout(),
        );
        let m = &p["marker"];
        assert_eq!(p["app"], "clip");
        assert_eq!(m["kind"], "panic");
        assert_eq!(m["message"], "boom");
        assert_eq!(m["location"], "src/a.rs:1:2");
        let frames = m["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["offset"], 0x1100);
        assert_eq!(frames[0]["build_id"], "aabb");
    }

    #[test]
    fn marker_params_redact_home_user_and_secrets() {
        let s = Scrubber::new(Some("/home/erin"), Some("erin"));
        let p = marker_params(
            &s,
            "clip",
            None,
            None,
            "open /home/erin/notes for erin@example.com token=sk-live-SECRET123456",
            Some("/home/erin/src/main.rs:4:2"),
            &[],
            &Layout {
                modules: vec![Module {
                    path: "/home/erin/.local/bin/clip".into(),
                    build_id: None,
                    base: 0,
                    is_dyn: true,
                }],
                regions: vec![],
            },
        );
        let text = p.to_string();
        for leak in ["/home/erin", "erin@example.com", "sk-live-SECRET123456"] {
            assert!(!text.contains(leak), "{leak} leaked: {text}");
        }
        assert_eq!(p["marker"]["location"], "~/src/main.rs:4:2");
    }

    #[test]
    fn spool_marker_writes_private_file_with_payload() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("bread-utils-spool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let params = json!({"app": "knead", "marker": {"kind": "panic", "t": 7}});
        let name = spool_marker(&dir, &params).expect("spool write");
        let file = dir.join(&name);
        let value: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(value["app"], "knead");
        assert_eq!(value["marker"]["kind"], "panic");
        assert!(value["marker"]["t"].as_u64().is_some());
        assert!(value["installed"].is_boolean());
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_messages_are_cut() {
        let s = Scrubber::new(None, None);
        let p = marker_params(
            &s,
            "clip",
            None,
            None,
            &"x".repeat(10_000),
            None,
            &[],
            &Layout::default(),
        );
        assert_eq!(p["marker"]["message"].as_str().unwrap().len(), 2000);
    }

    #[test]
    fn capture_returns_a_nonempty_stack_on_glibc() {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        assert!(capture_ips(16).len() >= 2);
    }

    #[test]
    fn probe_depth_search_finds_the_probe_function() {
        let start = probe_site as *const () as usize as u64;
        assert_eq!(depth_of_probe(&[1, 2, start + 10, 5]), Some(2));
        assert_eq!(depth_of_probe(&[1, 2, 3]), None);
        assert_eq!(depth_of_probe(&[start + PROBE_SPAN + 1]), None);
    }
}
