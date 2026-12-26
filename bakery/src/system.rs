//! The locker and greeter share one Arch package. Never take ownership of
//! their binaries, PAM configuration or service files in installed.json.
use crate::{ui, Cmd};
use anyhow::{bail, ensure, Context, Result};
use std::process::Command;

const PACMAN: &str = "/usr/bin/pacman";
const PACKAGE: &str = "breadlock";
const TARGET: &str = "breadway/breadlock";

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

fn available() -> Result<String> {
    let listing = query(&["-Sl", "breadway"])?;
    listing
        .lines()
        .find_map(|line| {
            line.strip_prefix("breadway breadlock ")?
                .split_whitespace()
                .next()
        })
        .map(str::to_owned)
        .context("breadlock missing from breadway sync database")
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
            println!("{TARGET} supplies /usr/bin/breadlock and /usr/bin/breadgreet. PAM stays pacman-owned.");
            ui::kv(
                "installed",
                installed()?.as_deref().unwrap_or("not installed"),
            );
            ui::kv("repository", &available()?);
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
    let candidate = available()?;
    if let Some(ref v) = current {
        if compare(v, &candidate)? >= 0 {
            println!("Keeping breadlock {v} (includes breadgreet); repository offers {candidate}");
            return Ok(true);
        }
    }
    println!(
        "{} pacman -S --needed {TARGET} ({candidate}, includes breadgreet)",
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
        command.args(["-S", "--needed", TARGET]).status()?.success(),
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
