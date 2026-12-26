// GNU timeout supervises the entire process group, including hook children.
fn bounded(program: &str, seconds: u32) -> std::process::Command {
    let mut cmd = std::process::Command::new("/usr/bin/timeout");
    cmd.arg("--kill-after=5s")
        .arg(format!("{seconds}s"))
        .arg(program);
    cmd
}

mod doctor;
mod download;
mod generation;
mod install;
mod manifest;
mod prefix;
mod snapshots;
mod state;
mod system;
mod track;
mod ui;

use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use track::Track;

#[derive(Parser)]
#[command(
    name = "bakery",
    about = "Package manager for the bread ecosystem",
    version,
    styles = ui::CLAP_STYLES
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
    /// Override the directory where binaries are installed
    #[arg(long, env = "BAKERY_BIN_DIR", global = true)]
    bin_dir: Option<PathBuf>,
    /// Skip post_install hooks and service-manager side effects
    #[arg(long, global = true)]
    no_hooks: bool,
    /// Assume yes to interactive prompts
    #[arg(short = 'y', long = "yes", global = true)]
    yes: bool,
    /// Show what would happen without downloading, writing, or touching state
    #[arg(long, global = true)]
    dry_run: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Report historical backups. Delete candidates only with --prune.
    Clean {
        #[arg(long)]
        prune: bool,
    },
    /// Install one or more packages
    Install {
        #[arg(required = true, num_args = 1..)]
        packages: Vec<String>,
    },
    /// Remove an installed package (config is never deleted)
    Remove {
        package: String,
        /// Also remove the license file, desktop entry, and data dir
        /// ($prefix/share/<pkg>/); config is still preserved
        #[arg(long)]
        purge: bool,
    },
    /// Update one or all installed packages
    Update {
        /// Package to update (omit or use --all to update everything installed)
        #[arg(conflicts_with = "all")]
        package: Option<String>,
        /// Update all installed packages
        #[arg(long, conflicts_with = "package")]
        all: bool,
    },
    /// List packages
    List {
        /// Show only installed packages
        #[arg(long)]
        installed: bool,
    },
    /// Show details for a package
    Info { package: String },
    /// Search package names and descriptions
    Search { query: String },
    /// Check system dependencies for installed or requested packages
    Doctor {
        /// Package to check; omit to check all installed packages
        package: Option<String>,
    },
    /// Verify installed binaries against the checksum recorded at install time
    Verify {
        /// Package to verify; omit to verify all installed packages
        package: Option<String>,
    },
    /// Roll back a package to its previously installed version, from a
    /// local pre-update backup (not a re-download)
    Rollback { package: String },
    /// Update bakery itself
    SelfUpdate,
    /// Report optional integration capabilities
    Capabilities,
    /// Generate a shell completion script
    Completions { shell: clap_complete::Shell },
    /// View or switch which build track bakery follows (stable/beta/dev)
    Track {
        #[command(subcommand)]
        action: TrackCmd,
    },
}

#[derive(Subcommand)]
enum TrackCmd {
    /// Show the currently selected track
    Show,
    /// Switch tracks. Only changes the preference; run `bakery update --all`
    /// afterwards to actually install builds from the new track.
    Set { track: Track },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if system::dispatch(&cli.command, cli.dry_run, cli.no_hooks)? {
        return Ok(());
    }
    if matches!(cli.command, Cmd::Capabilities) {
        println!("snapper-transactions-v1");
        if snapshots::enabled(&prefix::resolve(cli.bin_dir)) {
            println!("snapper-transactions-configured-v1");
        }
        return Ok(());
    }
    let layout = prefix::resolve(cli.bin_dir);
    let no_hooks = cli.no_hooks;
    let assume_yes = cli.yes;
    let dry_run = cli.dry_run;
    let _guard = if !dry_run
        && matches!(
            cli.command,
            Cmd::Install { .. }
                | Cmd::Remove { .. }
                | Cmd::Rollback { .. }
                | Cmd::SelfUpdate
                | Cmd::Update { .. }
                | Cmd::Track {
                    action: TrackCmd::Set { .. }
                }
                | Cmd::Clean { prune: true }
        ) {
        Some(state::mutation_lock()?)
    } else {
        None
    };
    let track = state::State::load()?.track;

    let operation = match &cli.command {
        Cmd::Install { .. } => Some("install"),
        Cmd::Remove { .. } => Some("remove"),
        Cmd::Update { .. } | Cmd::SelfUpdate => Some("update"),
        Cmd::Rollback { .. } => Some("rollback"),
        _ => None,
    };
    let mut transaction = snapshots::Transaction::begin(&layout, operation, dry_run);
    let result = (|| match cli.command {
        Cmd::Install { packages } => {
            let index = manifest::plan_index(track, dry_run)?;
            for pkg in &packages {
                cmd_install(&index, pkg, &layout, track, no_hooks, assume_yes, dry_run)?;
            }
            Ok(())
        }
        Cmd::Remove { package, purge } => {
            cmd_remove(&package, &layout, assume_yes, purge, no_hooks, dry_run)
        }
        Cmd::Update { package, all } => cmd_update(
            package.as_deref(),
            all,
            &layout,
            track,
            no_hooks,
            assume_yes,
            dry_run,
        ),
        Cmd::List { installed } => cmd_list(installed, track),
        Cmd::Info { package } => cmd_info(&package, track),
        Cmd::Search { query } => cmd_search(&query, track),
        Cmd::Doctor { package } => cmd_doctor(package.as_deref(), track, &layout),
        Cmd::Verify { package } => cmd_verify(package.as_deref(), &layout.bin_dir),
        Cmd::Rollback { package } => generation::rollback(&package, &layout.bin_dir, dry_run),
        Cmd::Clean { prune } => generation::clean(prune && !dry_run),
        // Same update logic as `bakery update bakery`; this is just a
        // documented, discoverable entry point for it, since overwriting
        // bakery's own running binary via a normal update already works
        // (rename-over-running-binary is safe on Linux) but wasn't a real
        // first-class command.
        Cmd::SelfUpdate => cmd_update(
            Some("bakery"),
            false,
            &layout,
            track,
            no_hooks,
            assume_yes,
            dry_run,
        ),
        Cmd::Capabilities => unreachable!("handled before loading state"),
        Cmd::Completions { shell } => cmd_completions(shell),
        Cmd::Track { action } => cmd_track(action, dry_run),
    })();
    transaction.finish(result.is_ok());
    result
}

fn cmd_completions(shell: clap_complete::Shell) -> Result<()> {
    clap_complete::generate(shell, &mut Cli::command(), "bakery", &mut std::io::stdout());
    Ok(())
}

fn cmd_track(action: TrackCmd, dry_run: bool) -> Result<()> {
    let state = state::State::load()?;
    match action {
        TrackCmd::Show => {
            ui::heading("Track", &[&ui::style(state.track.as_str(), ui::CYAN)]);
        }
        TrackCmd::Set { track } => {
            if dry_run {
                ui::action("Would select", track.as_str(), None);
                return Ok(());
            }
            if state.track == track {
                println!("{}", ui::unchanged(&format!("already on track {track}")));
                return Ok(());
            }
            // Fail fast on a bad/unreachable track rather than silently
            // recording a preference bakery can't actually serve.
            manifest::load(true, track)
                .with_context(|| format!("could not validate {track} track, not switching"))?;
            state::State::with_lock(|state| {
                state.set_track(track);
                Ok(())
            })?;
            ui::action("Switched", track.as_str(), None);
            ui::step(
                "next",
                &format!("bakery update --all  to install {track} builds"),
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_install(
    index: &manifest::Index,
    name: &str,
    layout: &prefix::Layout,
    track: Track,
    no_hooks: bool,
    assume_yes: bool,
    dry_run: bool,
) -> Result<()> {
    let mut visited = HashSet::new();
    install_with_deps(
        index,
        name,
        layout,
        track,
        no_hooks,
        assume_yes,
        dry_run,
        &mut visited,
    )
}

/// Walk the entire dependency graph, including already-installed packages.
/// The visited set prevents cycles and repeated work for shared dependencies.
#[allow(clippy::too_many_arguments)]
fn install_with_deps(
    index: &manifest::Index,
    name: &str,
    layout: &prefix::Layout,
    track: Track,
    no_hooks: bool,
    assume_yes: bool,
    dry_run: bool,
    visited: &mut HashSet<String>,
) -> Result<()> {
    anyhow::ensure!(
        !system::managed(name),
        "{name} is managed by pacman; install separately"
    );
    if !visited.insert(name.to_string()) {
        return Ok(());
    }

    let pkg = index
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("unknown package: {name}"))?;

    // A current dependency may itself require an updated dependency.
    let state = state::State::load()?;
    for dep in pkg.bread_deps.clone() {
        if !visited.contains(&dep) {
            ui::step(if dry_run { "would need" } else { "dependency" }, &dep);
            install_with_deps(
                index, &dep, layout, track, no_hooks, assume_yes, dry_run, visited,
            )?;
        }
    }

    let previous = state.packages.get(name);

    // Already installed and not older than the index: nothing to do. This
    // doubles as the implicit upgrade path when the index has something
    // newer, so `bakery install <pkg>` is safe to run repeatedly instead of
    // silently reinstalling (and potentially downgrading) every time.
    if let Some(installed) = previous {
        if !should_update(&installed.version, installed.track, track, &pkg.version) {
            println!(
                "  {}",
                ui::unchanged(&format!(
                    "{name} already at {}  (index has {})",
                    installed.version, pkg.version
                ))
            );
            return Ok(());
        }
    }

    ui::action(
        if dry_run {
            if previous.is_some() {
                "Would update"
            } else {
                "Would install"
            }
        } else if previous.is_some() {
            "Updating"
        } else {
            "Installing"
        },
        name,
        Some(&pkg.version),
    );
    if let Some(old) = previous {
        ui::step(
            "version",
            &format!("{} -> {}", old.version, ui::bold(&pkg.version)),
        );
    }
    ui::step("checking", "system dependencies");
    let rep = doctor::check_deps(&pkg.system_deps, &pkg.optional_system_deps)?;
    for warn in &rep.warnings {
        eprintln!(
            "  {}",
            ui::note(&format!("optional dep not installed: {warn}"))
        );
    }
    if !rep.missing.is_empty() {
        eprintln!(
            "  {}",
            ui::fail(&format!(
                "missing system deps for {name}: {}",
                rep.missing.join(", ")
            ))
        );
        eprintln!(
            "  {}",
            ui::dim(&format!(
                "install with: {}",
                doctor::install_hint(&rep.missing)
            ))
        );
        bail!("system deps not satisfied");
    }

    if dry_run {
        print_dry_run_plan(pkg);
        return Ok(());
    }

    install::install_package(pkg, layout, track, previous, no_hooks, assume_yes)
}

/// Prints what `install_with_deps`/`cmd_update` would do for `pkg` under
/// `--dry-run`, once the version-comparison decision to actually act has
/// already been made; this only renders that decision, it never
/// recomputes it, so dry-run and real runs can't drift apart on "would this
/// update happen at all".
fn print_dry_run_plan(pkg: &manifest::Package) {
    ui::kv(
        "binaries",
        &pkg.binaries
            .iter()
            .map(|b| b.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    );
    if !pkg.services.is_empty() {
        ui::kv(
            "services",
            &pkg.services
                .iter()
                .map(|s| s.unit.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
}

fn cmd_remove(
    name: &str,
    layout: &prefix::Layout,
    assume_yes: bool,
    purge: bool,
    no_hooks: bool,
    dry_run: bool,
) -> Result<()> {
    install::remove_package(name, layout, assume_yes, purge, no_hooks, dry_run)
}

#[allow(clippy::too_many_arguments)]
fn cmd_update(
    name: Option<&str>,
    all: bool,
    layout: &prefix::Layout,
    track: Track,
    no_hooks: bool,
    assume_yes: bool,
    dry_run: bool,
) -> Result<()> {
    let index = manifest::plan_index(track, dry_run)?;
    let state = state::State::load()?;
    let bulk_update = all || name.is_none();

    let targets: Vec<String> = match name {
        Some(n) if !all => vec![n.to_string()],
        _ => state.packages.keys().cloned().collect(),
    };

    if targets.is_empty() {
        println!("{}", ui::dim("no packages installed"));
        return Ok(());
    }

    let mut targets = targets;
    targets.sort();
    if all {
        ui::heading("Update", &[&format!("{} packages", targets.len())]);
    }

    let mut any_failed = false;
    let mut updated = 0u32;
    let mut unchanged = 0u32;
    let mut unavailable = 0u32;
    for pkg_name in &targets {
        let installed = match state.packages.get(pkg_name.as_str()) {
            Some(p) => p,
            None => {
                eprintln!(
                    "  {}",
                    ui::fail(&format!("{pkg_name} is not installed, skipping"))
                );
                any_failed = true;
                continue;
            }
        };
        let latest = match index.get(pkg_name) {
            Some(p) => p,
            None => {
                if bulk_update {
                    eprintln!(
                        "  {}",
                        ui::note(&format!(
                            "{pkg_name} is not in the {} index; skipping (remove retired packages with `bakery remove {pkg_name}`)",
                            track.as_str()
                        ))
                    );
                    unavailable += 1;
                } else {
                    eprintln!("  {}", ui::fail(&format!("{pkg_name} not found in index")));
                    any_failed = true;
                }
                continue;
            }
        };

        // A track switch is an explicit user action ("bakery track set beta
        // && bakery update --all") and must always take effect, even if the
        // new track's current build happens to be same-or-lower by strict
        // semver than what's installed (e.g. switching stable -> dev, or a
        // beta RC that shares a base version with the installed stable).
        let changed = should_update(&installed.version, installed.track, track, &latest.version);
        match cmd_install(
            &index, pkg_name, layout, track, no_hooks, assume_yes, dry_run,
        ) {
            Err(e) => {
                eprintln!("failed to update {pkg_name}: {e:#}");
                any_failed = true;
            }
            Ok(()) if changed => updated += 1,
            Ok(()) => unchanged += 1,
        }
    }
    if all {
        let updated_s = format!("{updated} updated");
        let unchanged_s = format!("{unchanged} already current");
        let unavailable_s = format!("{unavailable} unavailable");
        let mut parts: Vec<&str> = Vec::new();
        if updated > 0 {
            parts.push(&updated_s);
        }
        parts.push(&unchanged_s);
        if unavailable > 0 {
            parts.push(&unavailable_s);
        }
        ui::summary(&parts);
    }

    if any_failed {
        bail!("one or more packages could not be updated");
    }
    Ok(())
}

/// Whether `pkg_name` should be updated: always true on a track switch
/// (an explicit user action that must take effect regardless of version
/// ordering), otherwise a real semver comparison via [`is_newer`].
fn should_update(
    installed_version: &str,
    installed_track: Track,
    active_track: Track,
    latest_version: &str,
) -> bool {
    if installed_track != active_track {
        return true;
    }
    is_newer(installed_version, latest_version)
}

/// Is `latest` newer than `installed`? Real semver comparison: the
/// previous plain string-equality check couldn't tell "different" from
/// "actually newer", so it would happily "update" a package to a lexically
/// different but not-newer version. Falls back to a simple inequality check
/// (with a warning) for any version string that isn't valid semver, rather
/// than hard-erroring on packages built before this convention existed.
fn is_newer(installed: &str, latest: &str) -> bool {
    match (
        semver::Version::parse(installed),
        semver::Version::parse(latest),
    ) {
        (Ok(i), Ok(l)) => l > i,
        _ => {
            if installed != latest {
                eprintln!(
                    "  warning: cannot determine if '{latest}' is newer than '{installed}' \
                     (not valid semver); proceeding on inequality alone, this could be a downgrade"
                );
            }
            installed != latest
        }
    }
}

fn catalog_row(pkg: &manifest::Package, state: &state::State) -> ui::CatalogRow {
    ui::CatalogRow {
        name: pkg.name.clone(),
        version: pkg.version.clone(),
        installed: state.is_installed(&pkg.name),
        detail: pkg.description.clone(),
        aside: String::new(),
    }
}

fn cmd_list(installed_only: bool, track: Track) -> Result<()> {
    system::catalog(installed_only);
    let state = state::State::load()?;

    if installed_only {
        if state.packages.is_empty() {
            println!("{}", ui::dim("no packages installed"));
            return Ok(());
        }
        let mut pkgs: Vec<_> = state.packages.values().collect();
        pkgs.sort_by(|a, b| a.name.cmp(&b.name));
        ui::heading("Installed", &[&pkgs.len().to_string()]);
        let rows: Vec<ui::CatalogRow> = pkgs
            .iter()
            .map(|pkg| ui::CatalogRow {
                name: pkg.name.clone(),
                version: pkg.version.clone(),
                installed: true,
                detail: String::new(),
                aside: ui::short_date(&pkg.installed_at),
            })
            .collect();
        ui::print_catalog(&rows);
        return Ok(());
    }

    let index = manifest::load(false, track)?;
    let mut names: Vec<&str> = index.packages.keys().map(|s| s.as_str()).collect();
    names.sort();
    let installed = names.iter().filter(|n| state.is_installed(n)).count();
    let track_part = ui::track_tag(track);
    ui::heading(
        "Packages",
        &[
            &format!("{} in index", names.len()),
            &format!("{installed} installed"),
            &track_part,
        ],
    );
    let rows: Vec<ui::CatalogRow> = names
        .iter()
        .map(|name| catalog_row(&index.packages[*name], &state))
        .collect();
    ui::print_catalog(&rows);
    Ok(())
}

/// Case-insensitive substring match against a package's name or description.
/// Split out from `cmd_search` so the matching rule itself is testable
/// without a real index load.
fn matches_search(name: &str, description: &str, needle_lower: &str) -> bool {
    name.to_lowercase().contains(needle_lower) || description.to_lowercase().contains(needle_lower)
}

fn cmd_search(query: &str, track: Track) -> Result<()> {
    let state = state::State::load()?;
    let index = manifest::load(false, track)?;
    let needle = query.to_lowercase();
    let system_match = matches_search("breadlock", "breadgreet login locker pacman", &needle)
        && Path::new("/usr/bin/pacman").exists();
    if system_match {
        system::catalog(false);
    }

    let mut names: Vec<&str> = index
        .packages
        .values()
        .filter(|pkg| matches_search(&pkg.name, &pkg.description, &needle))
        .map(|pkg| pkg.name.as_str())
        .collect();
    names.sort();

    if names.is_empty() {
        if system_match {
            return Ok(());
        }
        println!("{}", ui::dim(&format!("no packages matched '{query}'")));
        return Ok(());
    }

    ui::heading(
        "Search",
        &[&format!("'{query}'"), &format!("{} matches", names.len())],
    );
    let rows: Vec<ui::CatalogRow> = names
        .iter()
        .map(|name| catalog_row(&index.packages[*name], &state))
        .collect();
    ui::print_catalog(&rows);
    Ok(())
}

fn cmd_info(name: &str, track: Track) -> Result<()> {
    let index = manifest::load(false, track)?;
    let pkg = index
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("unknown package: {name}"))?;

    let state = state::State::load()?;
    let status = if let Some(inst) = state.packages.get(name) {
        ui::style(&format!("installed  {}", inst.version), ui::GREEN)
    } else {
        ui::style("not installed", ui::DIM)
    };

    let track_part = ui::track_tag(track);
    ui::heading(&pkg.name, &[&ui::dim(&pkg.version), &track_part]);
    println!("  {}\n", pkg.description);
    ui::kv("status", &status);
    ui::kv(
        "binaries",
        &pkg.binaries
            .iter()
            .map(|b| b.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    );
    if !pkg.system_deps.is_empty() {
        ui::kv("system deps", &pkg.system_deps.join(", "));
    }
    if !pkg.optional_system_deps.is_empty() {
        ui::kv("optional", &pkg.optional_system_deps.join(", "));
    }
    if !pkg.bread_deps.is_empty() {
        ui::kv("bread deps", &pkg.bread_deps.join(", "));
    }
    if !pkg.services.is_empty() {
        ui::kv(
            "services",
            &pkg.services
                .iter()
                .map(|s| s.unit.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if let Some(inst) = state.packages.get(name) {
        ui::kv("installed", &ui::short_date(&inst.installed_at));
    }
    Ok(())
}

fn report_layout(layout: &prefix::Layout) {
    ui::kv(
        "prefix",
        &format!("{} ({})", layout.prefix.display(), layout.kind_label()),
    );
    ui::kv("bins", &layout.bin_dir.display().to_string());
    ui::kv("share", &layout.share_dir.display().to_string());
    ui::kv("units", &layout.systemd_user_dir.display().to_string());
    ui::kv("state", &state::bakery_state_dir().display().to_string());
}

fn cmd_doctor(name: Option<&str>, track: Track, layout: &prefix::Layout) -> Result<()> {
    let index = manifest::load(false, track)?;
    let state = state::State::load()?;
    diagnose(name, layout, &index, &state)
}

fn diagnose(
    name: Option<&str>,
    layout: &prefix::Layout,
    index: &manifest::Index,
    state: &state::State,
) -> Result<()> {
    let targets: Vec<String> = match name {
        Some(n) => {
            if index.get(n).is_none() {
                bail!("unknown package: {n}");
            }
            vec![n.to_string()]
        }
        None => state.packages.keys().cloned().collect(),
    };

    if targets.is_empty() {
        ui::heading("Doctor", &["no packages"]);
        report_layout(layout);
        println!();
        println!("{}", ui::dim("no packages installed, nothing to check"));
        return Ok(());
    }

    let mut targets = targets;
    targets.sort();
    ui::heading("Doctor", &[&format!("{} packages", targets.len())]);
    report_layout(layout);
    println!();
    let name_w = ui::name_width(&targets);

    let mut all_ok = true;
    for pkg_name in &targets {
        if let Some(pkg) = index.get(pkg_name) {
            if !doctor::report(
                pkg_name,
                &pkg.system_deps,
                &pkg.optional_system_deps,
                name_w,
            ) {
                all_ok = false;
            }
        } else {
            ui::check_row(
                false,
                pkg_name,
                name_w,
                "not found in index (removed from registry?)",
            );
            all_ok = false;
        }

        // System-deps checks alone can't catch a partially-broken install
        // (e.g. a binary manually deleted after install); also confirm
        // every binary this package recorded is still on disk. Existence
        // only, not a checksum re-verification: see `bakery verify` for that.
        if let Some(installed) = state.packages.get(pkg_name) {
            doctor::check_selection(installed, &layout.bin_dir);
            for bin in &installed.binaries {
                let path = layout.bin_dir.join(bin);
                if !path.exists() {
                    eprintln!(
                        "  {}",
                        ui::fail(&format!(
                            "{pkg_name}: recorded binary '{bin}' is missing at {}",
                            path.display()
                        ))
                    );
                    all_ok = false;
                }
            }
        }
    }

    if all_ok {
        ui::summary(&[&ui::ok("all checks passed")]);
    } else {
        bail!("one or more doctor checks failed");
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum VerifyStatus {
    Ok,
    Missing,
    Tampered,
    /// `binary_sha256` has no entry for this binary: an install that
    /// predates `bakery verify` support. Reported plainly rather than
    /// folded into `Ok`, since there's nothing to actually compare against.
    Unknown,
}

/// Recomputes `binary_name`'s on-disk sha256 in `bin_dir` and compares it
/// against `expected`: the hash recorded in `InstalledPackage::
/// binary_sha256` at install time, not a fresh index lookup. The index
/// only carries the checksum for whatever the *current latest* release is,
/// which may not be what's actually installed if the user hasn't updated
/// yet; comparing against that would produce a false "tampered" report for
/// a perfectly intact, just-not-latest binary.
fn verify_binary(bin_dir: &Path, binary_name: &str, expected: Option<&String>) -> VerifyStatus {
    let Some(expected) = expected else {
        return VerifyStatus::Unknown;
    };
    let path = bin_dir.join(binary_name);
    let Ok(bytes) = std::fs::read(&path) else {
        return VerifyStatus::Missing;
    };
    let actual = hex::encode(Sha256::digest(&bytes));
    if &actual == expected {
        VerifyStatus::Ok
    } else {
        VerifyStatus::Tampered
    }
}

fn cmd_verify(name: Option<&str>, bin_dir: &std::path::Path) -> Result<()> {
    let state = state::State::load()?;

    let targets: Vec<String> = match name {
        Some(n) => {
            if !state.is_installed(n) {
                bail!("{n} is not installed");
            }
            vec![n.to_string()]
        }
        None => state.packages.keys().cloned().collect(),
    };

    if targets.is_empty() {
        println!("{}", ui::dim("no packages installed, nothing to verify"));
        return Ok(());
    }

    let mut targets = targets;
    targets.sort();
    ui::heading("Verify", &[&format!("{} packages", targets.len())]);
    let name_w = ui::name_width(&targets);

    let mut any_bad = false;
    for pkg_name in &targets {
        let installed = &state.packages[pkg_name];
        if installed.binary_sha256.is_empty() && !installed.binaries.is_empty() {
            any_bad = true;
            ui::unknown_row(
                pkg_name,
                name_w,
                "no recorded checksums (installed before verify support)",
            );
            continue;
        }
        for bin in &installed.binaries {
            match verify_binary(bin_dir, bin, installed.binary_sha256.get(bin)) {
                VerifyStatus::Ok => ui::check_row(true, pkg_name, name_w, bin),
                VerifyStatus::Missing => {
                    ui::check_row(false, pkg_name, name_w, &format!("{bin}  missing"));
                    any_bad = true;
                }
                VerifyStatus::Tampered => {
                    ui::check_row(
                        false,
                        pkg_name,
                        name_w,
                        &format!("{bin}  tampered (checksum mismatch)"),
                    );
                    any_bad = true;
                }
                VerifyStatus::Unknown => {
                    any_bad = true;
                    ui::unknown_row(
                        pkg_name,
                        name_w,
                        &format!("{bin}  no recorded checksum for this binary"),
                    );
                }
            }
        }
    }

    if any_bad {
        bail!("verification failed for one or more binaries");
    }
    ui::summary(&[&ui::ok("all recorded checksums match")]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn is_newer_detects_real_semver_increase() {
        assert!(is_newer("0.3.1", "0.3.2"));
        assert!(is_newer("0.3.1", "0.4.0"));
        assert!(!is_newer("0.3.2", "0.3.1"));
    }

    #[test]
    fn is_newer_false_when_equal() {
        assert!(!is_newer("0.3.1", "0.3.1"));
    }

    #[test]
    fn is_newer_orders_dev_prereleases_within_a_track() {
        // Two dev builds of the same upcoming patch, ordered by their
        // timestamp+sha build suffix.
        assert!(is_newer(
            "0.3.2-dev.20260722120000+aaa1111",
            "0.3.2-dev.20260722130000+bbb2222"
        ));
    }

    #[test]
    fn is_newer_falls_back_to_inequality_on_unparseable_versions() {
        // Pre-semver version strings should never hard-fail an update check.
        assert!(is_newer("weird-version-1", "weird-version-2"));
        assert!(!is_newer("weird-version-1", "weird-version-1"));
    }

    #[test]
    fn should_update_true_on_track_switch_even_if_not_newer_by_semver() {
        // "bakery track set stable && bakery update --all" from beta must
        // always take effect, even though 0.3.0 < 0.4.0-beta by strict semver.
        assert!(should_update(
            "0.4.0-beta",
            Track::Beta,
            Track::Stable,
            "0.3.0"
        ));
    }

    #[test]
    fn should_update_false_when_same_track_and_not_newer() {
        assert!(!should_update(
            "0.3.1",
            Track::Stable,
            Track::Stable,
            "0.3.1"
        ));
        assert!(!should_update("0.3.2", Track::Dev, Track::Dev, "0.3.1"));
    }

    #[test]
    fn should_update_true_when_same_track_and_newer() {
        assert!(should_update(
            "0.3.1",
            Track::Stable,
            Track::Stable,
            "0.3.2"
        ));
    }

    #[test]
    fn matches_search_matches_name_case_insensitively() {
        assert!(matches_search("BreadHelp", "onboarding guide", "breadhelp"));
    }

    #[test]
    fn matches_search_matches_description_substring() {
        assert!(matches_search("breadhelp", "Onboarding Guide", "onboard"));
    }

    #[test]
    fn matches_search_no_match_returns_false() {
        assert!(!matches_search("breadhelp", "onboarding guide", "zzz"));
    }

    fn empty_binary_package(name: &str, version: &str, url: &str) -> manifest::Package {
        manifest::Package {
            name: name.to_string(),
            description: "test".to_string(),
            version: version.to_string(),
            binaries: vec![manifest::Binary {
                name: name.to_string(),
                dl_url: url.to_string(),
                github_url: url.to_string(),
                sha256: "0".repeat(64),
            }],
            system_deps: vec![],
            optional_system_deps: vec![],
            bread_deps: vec![],
            services: vec![],
            config: None,
            post_install: vec![],
            license_file: None,
            license_file_sha256: None,
            desktop_file: None,
            desktop_file_sha256: None,
            data_archive: None,
            data_archive_sha256: None,
        }
    }

    #[test]
    fn dependencies_follow_active_track_even_for_a_current_parent() {
        if std::env::var_os("BAKERY_TEST_DEP_CHILD").is_none() {
            let dir = tempdir().unwrap();
            assert!(std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::dependencies_follow_active_track_even_for_a_current_parent"
                ])
                .env("BAKERY_TEST_DEP_CHILD", "1")
                .env("XDG_STATE_HOME", dir.path())
                .status()
                .unwrap()
                .success());
            return;
        }
        let mut parent = empty_binary_package("parent", "1.0.0", "");
        parent.bread_deps.push("child".into());
        let mut child = empty_binary_package("child", "2.0.0", "");
        child.binaries.clear();
        let index = manifest::Index {
            version: "1".into(),
            packages: [("parent".into(), parent), ("child".into(), child)].into(),
        };
        let dir = tempdir().unwrap();
        let layout = prefix::Layout::from_prefix(dir.path(), None);
        for old in [None, Some(("1.0.0", "stable")), Some(("3.0.0", "dev"))] {
            let mut state = state::State::default();
            for (name, version, track) in [("parent", "1.0.0", "stable")]
                .into_iter()
                .chain(old.map(|(v, t)| ("child", v, t)))
            {
                state.record(serde_json::from_value(serde_json::json!({"name":name,"version":version,"track":track,"binaries":[],"services":[],"installed_at":""})).unwrap());
            }
            state.save().unwrap();
            cmd_install(&index, "parent", &layout, Track::Stable, true, true, false).unwrap();
            let after = state::State::load().unwrap();
            assert_eq!(after.packages["child"].version, "2.0.0");
            assert_eq!(after.packages["child"].track, Track::Stable);
        }
    }

    #[test]
    fn doctor_reports_missing_deps_and_files() {
        let dir = tempdir().unwrap();
        let layout = prefix::Layout::from_prefix(dir.path(), None);
        let mut pkg = empty_binary_package("app", "1.0.0", "");
        let mut state = state::State::default();
        state.record(serde_json::from_value(serde_json::json!({"name":"app","version":"1.0.0","binaries":["app"],"services":[],"installed_at":""})).unwrap());
        let check = |pkg: manifest::Package| {
            diagnose(
                None,
                &layout,
                &manifest::Index {
                    version: "1".into(),
                    packages: [("app".to_string(), pkg)].into(),
                },
                &state,
            )
        };
        assert!(check(pkg.clone()).is_err());
        fs::create_dir_all(&layout.bin_dir).unwrap();
        fs::write(layout.bin_dir.join("app"), "app").unwrap();
        assert!(check(pkg.clone()).is_ok());
        pkg.system_deps
            .push("bakery-test-dependency-absent-27189".into());
        assert!(check(pkg).is_err());
    }

    #[test]
    fn install_with_deps_dry_run_does_not_download_or_write() {
        let name = "faketestpkg-dry-run";
        // A reserved, essentially-guaranteed-unreachable port: if dry-run
        // ever regressed into actually calling fetch_and_place, this would
        // fail loudly (connection refused) instead of silently passing.
        let pkg = empty_binary_package(name, "9.9.9", "http://127.0.0.1:1/unreachable");
        let mut packages = std::collections::HashMap::new();
        packages.insert(name.to_string(), pkg);
        let index = manifest::Index {
            version: "1".to_string(),
            packages,
        };

        let bin_dir = tempdir().unwrap();
        let layout = prefix::Layout::from_prefix(bin_dir.path(), None);
        let mut visited = HashSet::new();
        install_with_deps(
            &index,
            name,
            &layout,
            Track::Stable,
            true,
            true,
            true, // dry_run
            &mut visited,
        )
        .unwrap();

        assert!(fs::read_dir(bin_dir.path()).unwrap().next().is_none());
    }

    #[test]
    fn verify_binary_ok_when_hash_matches() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("mypkg"), b"good bytes").unwrap();
        let hash = hex::encode(Sha256::digest(b"good bytes"));
        assert_eq!(
            verify_binary(dir.path(), "mypkg", Some(&hash)),
            VerifyStatus::Ok
        );
    }

    #[test]
    fn verify_binary_tampered_when_hash_mismatches() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("mypkg"), b"tampered bytes").unwrap();
        let wrong_hash = "0".repeat(64);
        assert_eq!(
            verify_binary(dir.path(), "mypkg", Some(&wrong_hash)),
            VerifyStatus::Tampered
        );
    }

    #[test]
    fn verify_binary_missing_when_file_absent() {
        let dir = tempdir().unwrap();
        let hash = "0".repeat(64);
        assert_eq!(
            verify_binary(dir.path(), "nope", Some(&hash)),
            VerifyStatus::Missing
        );
    }

    #[test]
    fn verify_binary_unknown_when_no_recorded_hash() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("mypkg"), b"bytes").unwrap();
        assert_eq!(
            verify_binary(dir.path(), "mypkg", None),
            VerifyStatus::Unknown
        );
    }
}
