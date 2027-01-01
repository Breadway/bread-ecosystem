//! One binary generation per package. Hooks, units and data are not reversible.
use crate::{
    install::ensure_safe_component as safe,
    prefix,
    state::{self, InstalledPackage, State},
};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs, path::Path};

const META: &str = ".bakery-generation.json";

#[test]
fn late_failure_restores_overwritten_and_removes_new_files() {
    let dir = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("first"), "old").unwrap();
    for name in ["first", "second"] {
        fs::write(stage.path().join(name), "new").unwrap();
    }
    let next=serde_json::from_value(serde_json::json!({"name":"test","version":"1","binaries":["first","second"],"services":[],"installed_at":""})).unwrap();
    let result = apply(None, next, stage.path(), dir.path(), || {
        bail!("injected failure")
    });
    assert_eq!(result.unwrap_err().to_string(), "injected failure");
    assert_eq!(fs::read(dir.path().join("first")).unwrap(), b"old");
    assert!(!dir.path().join("second").exists());
}

#[test]
fn a_lost_binary_does_not_stop_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("kept"), "old").unwrap();
    let pkg = serde_json::from_value(serde_json::json!({"name":"test","version":"1","binaries":["lost","kept"],"services":[],"installed_at":""})).unwrap();
    snapshot(&pkg, dir.path(), dest.path()).unwrap();
    assert_eq!(fs::read(dest.path().join("kept")).unwrap(), b"old");
    // Rolling back only asks for what was saved.
    let saved: InstalledPackage =
        serde_json::from_slice(&fs::read(dest.path().join(META)).unwrap()).unwrap();
    assert_eq!(saved.binaries, ["kept"]);
    assert!(saved.binary_sha256.contains_key("kept") && saved.binary_sha256.len() == 1);
}

#[cfg(test)]
fn spawn_isolated(test_name: &str) -> bool {
    if std::env::var_os("BAKERY_GENERATION_CHILD").is_some() {
        return false;
    }
    let state = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name])
        .env("BAKERY_GENERATION_CHILD", "1")
        .env("HOME", state.path())
        .env("XDG_STATE_HOME", state.path())
        .status()
        .unwrap()
        .success());
    true
}

#[cfg(test)]
fn test_package(version: &str) -> InstalledPackage {
    let mut package: InstalledPackage = serde_json::from_value(serde_json::json!({
        "name": "test",
        "version": version,
        "binaries": ["lost", "kept"],
        "services": [],
        "installed_at": "",
    }))
    .unwrap();
    if version == "2" {
        package.previous_version = Some("1".into());
    }
    package
}

#[test]
fn update_restores_a_missing_binary_without_dropping_the_backup() {
    if spawn_isolated("generation::update_restores_a_missing_binary_without_dropping_the_backup") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("kept"), "old kept").unwrap();
    for name in ["lost", "kept"] {
        fs::write(stage.path().join(name), format!("new {name}")).unwrap();
    }
    apply(
        Some(&test_package("1")),
        test_package("2"),
        stage.path(),
        dir.path(),
        || Ok(()),
    )
    .unwrap();
    assert_eq!(fs::read(dir.path().join("lost")).unwrap(), b"new lost");
    assert_eq!(fs::read(dir.path().join("kept")).unwrap(), b"new kept");
    let backup = state::backup_dir("test", "1");
    assert_eq!(fs::read(backup.join("kept")).unwrap(), b"old kept");
    assert!(!backup.join("lost").exists());
    let saved: InstalledPackage =
        serde_json::from_slice(&fs::read(backup.join(META)).unwrap()).unwrap();
    assert_eq!(saved.binaries, ["kept"]);
    assert!(saved.binary_sha256.contains_key("kept") && saved.binary_sha256.len() == 1);
    let state = State::load().unwrap();
    assert_eq!(state.packages["test"].version, "2");
}

#[test]
fn late_failure_after_restoring_a_missing_binary_keeps_the_backup() {
    if spawn_isolated("generation::late_failure_after_restoring_a_missing_binary_keeps_the_backup")
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("kept"), "old kept").unwrap();
    for name in ["lost", "kept"] {
        fs::write(stage.path().join(name), format!("new {name}")).unwrap();
    }
    let result = apply(
        Some(&test_package("1")),
        test_package("2"),
        stage.path(),
        dir.path(),
        || bail!("injected failure"),
    );
    assert_eq!(result.unwrap_err().to_string(), "injected failure");
    assert!(!dir.path().join("lost").exists());
    assert_eq!(fs::read(dir.path().join("kept")).unwrap(), b"old kept");
    let backup = state::backup_dir("test", "1");
    assert_eq!(fs::read(backup.join("kept")).unwrap(), b"old kept");
    assert!(!backup.join("lost").exists());
    assert!(!State::load().unwrap().packages.contains_key("test"));
}

#[test]
fn rollback_after_an_update_with_a_lost_binary_restores_the_saved_generation() {
    if spawn_isolated(
        "generation::rollback_after_an_update_with_a_lost_binary_restores_the_saved_generation",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("kept"), "old kept").unwrap();
    for name in ["lost", "kept"] {
        fs::write(stage.path().join(name), format!("new {name}")).unwrap();
    }
    apply(
        Some(&test_package("1")),
        test_package("2"),
        stage.path(),
        dir.path(),
        || Ok(()),
    )
    .unwrap();
    rollback("test", dir.path(), false).unwrap();
    assert!(!dir.path().join("lost").exists());
    assert_eq!(fs::read(dir.path().join("kept")).unwrap(), b"old kept");
    let state = State::load().unwrap();
    assert_eq!(state.packages["test"].version, "1");
    assert_eq!(
        state.packages["test"].previous_version.as_deref(),
        Some("2")
    );
}

fn validate(pkg: &InstalledPackage) -> Result<()> {
    safe(&pkg.name, "package")?;
    safe(&pkg.version, "version")?;
    let mut seen = HashSet::new();
    for name in &pkg.binaries {
        safe(name, "binary")?;
        ensure!(
            name != META && seen.insert(name),
            "reserved or duplicate binary {name}"
        );
    }
    Ok(())
}

fn snapshot(pkg: &InstalledPackage, dir: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    let mut saved = pkg.clone();
    saved.binary_sha256.clear();
    saved.binaries.clear();
    for name in &pkg.binaries {
        let bytes = match fs::read(dir.join(name)) {
            Ok(bytes) => bytes,
            // The update is what brings a lost file back, so it must not stop here.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                eprintln!(
                    "  {}",
                    crate::ui::warn(&format!("{name} was missing, so it is not backed up"))
                );
                continue;
            }
            Err(e) => return Err(e).with_context(|| format!("backing up {name}")),
        };
        saved.binaries.push(name.clone());
        saved
            .binary_sha256
            .insert(name.clone(), hex::encode(Sha256::digest(&bytes)));
        bread_utils::atomic::write_atomic_bytes(&dest.join(name), &bytes, None)?;
    }
    bread_utils::atomic::write_atomic_bytes(&dest.join(META), &serde_json::to_vec(&saved)?, None)?;
    Ok(())
}

pub fn apply(
    old: Option<&InstalledPackage>,
    next: InstalledPackage,
    source: &Path,
    dir: &Path,
    setup: impl FnOnce() -> Result<()>,
) -> Result<()> {
    validate(&next)?;
    let mut names = next.binaries.clone();
    if let Some(pkg) = old {
        validate(pkg)?;
        names.extend(
            pkg.binaries
                .iter()
                .filter(|n| !next.binaries.contains(n))
                .cloned(),
        );
    }
    let undo = tempfile::tempdir()?;
    for name in &names {
        let path = dir.join(name);
        if path.try_exists()? || path.is_symlink() {
            ensure!(
                path.symlink_metadata()?.is_file(),
                "expected regular file: {}",
                path.display()
            );
            fs::copy(&path, undo.path().join(name))?;
        }
    }
    if let Some(pkg) = old {
        snapshot(pkg, dir, &state::backup_dir(&pkg.name, &pkg.version))?;
    }
    let mut changed = Vec::new();
    let result = (|| -> Result<()> {
        for name in &names {
            let path = dir.join(name);
            if next.binaries.contains(name) {
                let bytes = fs::read(source.join(name))?;
                // A privileged install can fail after opening its destination.
                changed.push(name);
                prefix::write_bytes(&path, &bytes, 0o755)?;
            } else {
                prefix::remove_file(&path)?;
                changed.push(name);
            }
        }
        setup()?;
        State::with_lock(|state| {
            state.record(next);
            Ok(())
        })
    })();
    if let Err(err) = result {
        let mut failures = vec![];
        for name in changed.into_iter().rev() {
            let path = dir.join(name);
            let saved = undo.path().join(name);
            let result = if saved.exists() {
                fs::read(saved)
                    .map_err(Into::into)
                    .and_then(|bytes| prefix::write_bytes(&path, &bytes, 0o755))
            } else {
                prefix::remove_file(&path)
            };
            if let Err(e) = result {
                failures.push(format!("{name}: {e}"));
            }
        }
        if !failures.is_empty() {
            bail!(
                "{err:#}; recovery failed: {failures:?}; originals at {}",
                undo.keep().display()
            );
        }
        return Err(err);
    }
    Ok(())
}

pub fn rollback(name: &str, dir: &Path, dry: bool) -> Result<()> {
    let current = State::load()?
        .packages
        .remove(name)
        .context("package is not installed")?;
    validate(&current)?;
    let version = current
        .previous_version
        .as_deref()
        .context("no previous version recorded")?;
    safe(version, "version")?;
    ensure!(
        current.name == name && current.version != version,
        "invalid rollback generation"
    );
    let source = state::backup_dir(name, version);
    let mut target: InstalledPackage = match fs::read(source.join(META)) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Legacy snapshots lack a file list. Require every current name.
            let mut legacy = current.clone();
            legacy.version = version.into();
            legacy.binary_sha256.clear();
            legacy
        }
        Err(e) => return Err(e.into()),
    };
    ensure!(
        target.name == name && target.version == version,
        "backup metadata mismatch"
    );
    validate(&target)?;
    for bin in &target.binaries {
        let bytes =
            fs::read(source.join(bin)).with_context(|| format!("missing backup for {bin}"))?;
        let hash = hex::encode(Sha256::digest(bytes));
        if let Some(expected) = target.binary_sha256.insert(bin.clone(), hash.clone()) {
            ensure!(expected == hash, "backup checksum mismatch for {bin}");
        }
    }
    target.services.clone_from(&current.services);
    target.previous_version = Some(current.version.clone());
    crate::ui::action(
        if dry {
            "Would roll back"
        } else {
            "Rolling back"
        },
        name,
        Some(version),
    );
    if !dry {
        apply(Some(&current), target, &source, dir, || Ok(()))?;
    }
    Ok(())
}

pub fn clean(prune: bool) -> Result<()> {
    let root = state::bakery_state_dir().join("backups");
    ensure!(
        state::bakery_state_dir().join("installed.json").is_file(),
        "no installed.json; refusing cleanup"
    );
    let state = State::load()?;
    for (name, pkg) in &state.packages {
        validate(pkg)?;
        ensure!(name == &pkg.name, "invalid package key");
        if let Some(v) = &pkg.previous_version {
            safe(v, "previous version")?;
        }
    }
    if !root.try_exists()? {
        return Ok(());
    }
    ensure!(root.symlink_metadata()?.is_dir(), "invalid backup root");
    let mut total = 0;
    for entry in fs::read_dir(root)? {
        let pkg = entry?;
        if !pkg.file_type()?.is_dir() {
            continue;
        }
        let name = pkg
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid package name"))?;
        let installed = state.packages.get(&name);
        for entry in fs::read_dir(pkg.path())? {
            let version = entry?;
            if !version.file_type()?.is_dir()
                || installed.is_some_and(|p| {
                    p.previous_version.as_deref().map(std::ffi::OsStr::new)
                        == Some(&version.file_name())
                })
            {
                continue;
            }
            let mut size = 0;
            for file in fs::read_dir(version.path())? {
                let file = file?;
                ensure!(
                    file.file_type()?.is_file(),
                    "unexpected backup entry {}",
                    file.path().display()
                );
                size += file.metadata()?.len();
            }
            println!(
                "{} {} {} bytes",
                if installed.is_some() {
                    "historical"
                } else {
                    "removed package"
                },
                version.path().display(),
                size
            );
            if prune {
                fs::remove_dir_all(version.path())?;
            }
            total += size;
        }
    }
    println!(
        "{} {total} bytes",
        if prune { "Removed" } else { "Would remove" }
    );
    Ok(())
}
