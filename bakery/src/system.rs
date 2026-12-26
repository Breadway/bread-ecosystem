//! The locker and greeter share one Arch package. Never take ownership of
//! their binaries, PAM configuration or service files in installed.json.
use crate::{state::State, track::Track, ui, Cmd};
use anyhow::{bail, ensure, Context, Result};
use std::process::Command;

const PACMAN: &str = "/usr/bin/pacman";
const PACKAGE: &str = "breadlock";

fn repo(track: Track) -> &'static str {
    match track {
        Track::Stable => "breadway",
        Track::Beta => "breadway-beta",
        Track::Dev => "breadway-dev",
    }
}

/// Test builds are versioned `X.Y.Zdev<stamp>` and `X.Y.ZrcN`. Leaving their
/// track has to move back to an older package; anything else never does.
fn leaving_track(installed: &str, track: Track) -> bool {
    let version = installed.split('-').next().unwrap_or_default();
    match track {
        Track::Dev => false,
        Track::Beta => version.contains("dev"),
        Track::Stable => version.contains("dev") || version.contains("rc"),
    }
}

pub fn managed(name: &str) -> bool {
    matches!(name, "breadlock" | "breadgreet")
}

fn query(args: &[&str]) -> Result<String> {
    let result = crate::bounded(PACMAN, 20)
        .env("LC_ALL", "C")
        .args(args)
        .output()
        .context("querying pacman")?;
    ensure!(
        result.status.success(),
        "pacman {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

fn installed() -> Result<Option<String>> {
    let packages = query(&["-Q"])?;
    Ok(packages
        .lines()
        .find_map(|line| line.strip_prefix("breadlock "))
        .map(str::to_owned))
}

fn available(track: Track) -> Result<String> {
    let repo = repo(track);
    let listing = query(&["-Sl", repo]).with_context(|| {
        format!("{repo} is not set up in pacman; see \"Login tools\" in the Bakery README, then run pacman -Sy")
    })?;
    let prefix = format!("{repo} {PACKAGE} ");
    listing
        .lines()
        .find_map(|line| line.strip_prefix(&prefix)?.split_whitespace().next())
        .map(str::to_owned)
        .with_context(|| format!("{PACKAGE} missing from the {repo} sync database"))
}

fn compare(current: &str, candidate: &str) -> Result<i32> {
    let out = crate::bounded("/usr/bin/vercmp", 5)
        .args([current, candidate])
        .output()?;
    ensure!(out.status.success(), "vercmp failed");
    Ok(String::from_utf8(out.stdout)?.trim().parse()?)
}

pub fn catalog(installed_only: bool) {
    if !std::path::Path::new(PACMAN).exists() {
        return;
    }
    if let Ok(version) = installed() {
        if version.is_some() || !installed_only {
            ui::heading("System packages", &["pacman"]);
            ui::kv(
                "breadlock",
                &format!(
                    "{} (includes breadgreet)",
                    version.as_deref().unwrap_or("not installed")
                ),
            );
        }
    }
}

pub fn dispatch(cmd: &Cmd, dry: bool, no_hooks: bool) -> Result<bool> {
    let updating = match cmd {
        Cmd::Install { packages } if packages.iter().any(|p| managed(p)) => {
            ensure!(
                packages.iter().all(|p| managed(p)),
                "install breadlock/breadgreet separately from user packages"
            );
            false
        }
        Cmd::Update {
            package: Some(name),
            ..
        } if managed(name) => true,
        Cmd::Info { package: name } if managed(name) => {
            let track = State::load()?.track;
            println!("{}/{PACKAGE} supplies /usr/bin/breadlock and /usr/bin/breadgreet. PAM stays pacman-owned.", repo(track));
            ui::kv(
                "installed",
                installed()?.as_deref().unwrap_or("not installed"),
            );
            ui::kv("repository", &available(track)?);
            return Ok(true);
        }
        Cmd::Doctor {
            package: Some(name),
        }
        | Cmd::Verify {
            package: Some(name),
        } if managed(name) => {
            println!("{}", query(&["-Qk", PACKAGE])?);
            for file in [
                "/usr/bin/breadlock",
                "/usr/bin/breadgreet",
                "/etc/pam.d/breadlock",
            ] {
                ensure!(
                    query(&["-Qoq", file])? == PACKAGE,
                    "unexpected owner of {file}"
                );
            }
            println!("Pacman file presence and ownership verified (not a content checksum)");
            return Ok(true);
        }
        Cmd::Remove { package: name, .. } | Cmd::Rollback { package: name } if managed(name) => {
            bail!(
            "both login tools share breadlock; use pacman directly for system recovery or removal"
        )
        }
        _ => return Ok(false),
    };
    let current = installed()?;
    ensure!(
        !updating || current.is_some(),
        "run bakery install breadlock first"
    );
    let track = State::load()?.track;
    let candidate = available(track)?;
    let target = format!("{}/{PACKAGE}", repo(track));
    if let Some(ref v) = current {
        let order = compare(v, &candidate)?;
        if order == 0 || (order > 0 && !leaving_track(v, track)) {
            println!("Keeping breadlock {v} (includes breadgreet); repository offers {candidate}");
            return Ok(true);
        }
    }
    println!(
        "{} pacman -S --needed {target} ({candidate}, includes breadgreet)",
        if dry { "Would run" } else { "Running" }
    );
    if dry {
        return Ok(true);
    }
    ensure!(
        !no_hooks,
        "pacman manages its own hooks; cannot use --no-hooks"
    );
    // No refresh, no noninteractive override. pacman owns the transaction.
    let uid = crate::bounded("/usr/bin/id", 5).arg("-u").output()?;
    ensure!(uid.status.success(), "cannot determine effective user");
    let mut command = if uid.stdout == b"0\n" {
        Command::new(PACMAN)
    } else {
        let mut c = Command::new("/usr/bin/sudo");
        c.arg(PACMAN);
        c
    };
    ensure!(
        command
            .args(["-S", "--needed", &target])
            .status()?
            .success(),
        "pacman transaction failed"
    );
    ensure!(
        installed()?.as_deref() == Some(&candidate),
        "unexpected installed version; check pacman -Q breadlock"
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_test_builds_move_backwards() {
        assert!(leaving_track("0.3.2dev20261226-1", Track::Stable));
        assert!(leaving_track("0.3.2dev20261226-1", Track::Beta));
        assert!(leaving_track("0.3.2rc1-1", Track::Stable));
        assert!(!leaving_track("0.3.2rc1-1", Track::Beta));
        assert!(!leaving_track("0.3.1-2", Track::Stable));
    }
    #[test]
    fn aliases_cannot_be_other_packages() {
        assert!(managed("breadlock") && managed("breadgreet"));
        assert!(!managed("breadlock-git") && !managed("--overwrite"));
        assert!(dispatch(
            &Cmd::Install {
                packages: vec!["breadgreet".into(), "bread".into()]
            },
            true,
            false
        )
        .is_err());
        assert!(dispatch(
            &Cmd::Rollback {
                package: "breadlock".into()
            },
            true,
            false
        )
        .is_err());
    }
}
