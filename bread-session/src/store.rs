use crate::backend::{start_ticks, Hypr, Window};
use anyhow::{ensure, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Default, Serialize, Deserialize)]
pub struct Store {
    pub version: u32,
    pub records: Vec<Record>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Binding {
    pub boot: String,
    pub instance: String,
    pub address: String,
    pub pid: u32,
    pub start_ticks: String,
}

impl Binding {
    pub fn new(h: &Hypr, w: &Window) -> Result<Self> {
        Ok(Self {
            boot: h.boot.clone(),
            instance: h.instance.clone(),
            address: w.address.clone(),
            pid: w.pid,
            start_ticks: start_ticks(w.pid)?,
        })
    }

    pub fn matches(&self, h: &Hypr, w: &Window) -> bool {
        self.boot == h.boot
            && self.instance == h.instance
            && self.address == w.address
            && self.pid == w.pid
            && start_ticks(w.pid).is_ok_and(|t| t == self.start_ticks)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub name: String,
    pub hidden: bool,
    pub home: Window,
    pub binding: Binding,
    pub tabs: Vec<Tab>,
    pub checkpoint_at: u64,
    pub checkpoint_error: Option<String>,
    #[serde(default)]
    pub pending_launch: Option<PendingLaunch>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PendingLaunch {
    pub instance: String,
    pub at: u64,
}

impl Record {
    pub fn class(&self) -> String {
        format!("bread-session-{}", self.id)
    }
    pub fn hidden_workspace(&self) -> String {
        format!("special:bread-{}", self.id)
    }

    pub fn find(&self, h: &Hypr, windows: &[Window]) -> Option<Window> {
        windows
            .iter()
            .find(|w| self.binding.matches(h, w))
            .cloned()
            .or_else(|| {
                // A unique app ID survives a crash between launch and binding save.
                let candidates: Vec<_> =
                    windows.iter().filter(|w| w.class == self.class()).collect();
                if candidates.len() == 1 {
                    Some(candidates[0].clone())
                } else {
                    None
                }
            })
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Tab {
    pub title: String,
    pub layout: String,
    pub panes: Vec<Pane>,
    pub active: usize,
    pub is_active: bool,
    pub layout_state: Value,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Pane {
    pub title: String,
    pub cwd: String,
    pub argv: Vec<String>,
    pub fidelity: String,
    pub screen: String,
    pub scrollback: String,
    pub alternate: String,
}

pub struct LockedStore {
    pub root: PathBuf,
    pub data: Store,
    _lock: File,
}

pub fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    ensure!(
        !fs::symlink_metadata(path)?.file_type().is_symlink(),
        "State directory must not be a symlink"
    );
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("Missing parent directory")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

impl LockedStore {
    pub fn open(root: &Path) -> Result<Self> {
        private_dir(root)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(root.join("state.lock"))?;
        lock.lock_exclusive()?;
        let path = root.join("state.json");
        let data = if path.exists() {
            let data: Store = serde_json::from_slice(&fs::read(&path)?)
                .context("Invalid saved state; refusing to overwrite it")?;
            ensure!(
                data.version == 1,
                "Unsupported saved state version {}",
                data.version
            );
            for record in &data.records {
                uuid::Uuid::parse_str(&record.id).context("Invalid saved window ID")?;
            }
            data
        } else {
            Store {
                version: 1,
                ..Default::default()
            }
        };
        Ok(Self {
            root: root.into(),
            data,
            _lock: lock,
        })
    }

    pub fn save(&self) -> Result<()> {
        atomic_write(
            &self.root.join("state.json"),
            &serde_json::to_vec_pretty(&self.data)?,
        )
    }

    pub fn capture(&self, h: &Hypr) -> Result<PathBuf> {
        let mut snapshot = serde_json::Map::new();
        for key in [
            "clients",
            "monitors",
            "workspaces",
            "activewindow",
            "activeworkspace",
            "layers",
            "workspacerules",
        ] {
            snapshot.insert(key.into(), h.json(key)?);
        }
        snapshot.insert("captured_at".into(), Value::from(epoch()));
        let path = self.root.join("desktop.json");
        atomic_write(&path, &serde_json::to_vec_pretty(&snapshot)?)?;
        Ok(path)
    }
}

pub fn epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_or_future_state_is_preserved_instead_of_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        for bytes in [
            b"partial JSON".as_slice(),
            br#"{"version":999,"records":[]}"#.as_slice(),
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(LockedStore::open(dir.path()).is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn saving_replaces_state_atomically_with_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let store = LockedStore::open(dir.path()).unwrap();
        store.save().unwrap();
        let path = dir.path().join("state.json");
        let data: Store = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(data.version, 1);
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
