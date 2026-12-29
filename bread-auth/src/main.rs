//! Asks for passwords on Bread OS: for administrator rights, as polkit's agent,
//! and for the keyring. Both use the same window.

mod exchange;
mod helper;
mod identity;
mod keyring;
mod look;
mod passwords;
mod polkit;
mod session;
mod ui;

use anyhow::{Result, bail};

slint::include_modules!();

const USAGE: &str = "Usage: bread-auth [--passwords | --version]

Runs in the background and asks for passwords: for administrator rights and for
the keyring. Start it with the desktop.

With --passwords, shows the saved passwords instead.";

/// Nobody else may read this process's memory, and it leaves no core dump.
fn keep_private() {
    // SAFETY: this only sets a flag of this process.
    let set = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) };
    if set != 0 {
        tracing::warn!("other programs could read this one's memory");
    }
}

fn serve() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        // Each is useful without the other.
        let (admin, keys) = tokio::join!(polkit::start(), keyring::start());
        for error in [admin.as_ref().err(), keys.as_ref().err()]
            .into_iter()
            .flatten()
        {
            tracing::error!("{error:#}");
        }
        if admin.is_err() && keys.is_err() {
            bail!("there is nothing to ask for");
        }
        std::future::pending::<()>().await;
        Ok(())
    })
}

fn main() -> Result<()> {
    let first = std::env::args().nth(1);
    match first.as_deref() {
        None | Some("--passwords") => {}
        Some("-V" | "--version") => {
            println!("bread-auth {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return Ok(());
        }
        Some(_) => bail!("{USAGE}"),
    }
    let level = tracing_subscriber::EnvFilter::try_from_default_env();
    tracing_subscriber::fmt()
        .with_env_filter(level.unwrap_or_else(|_| "info".into()))
        .with_target(false)
        .init();
    keep_private();
    slint::BackendSelector::new().select()?;
    if first.is_some() {
        slint::set_xdg_app_id("com.breadway.passwords")?;
        return passwords::open();
    }
    slint::set_xdg_app_id("com.breadway.auth")?;
    let served = std::thread::spawn(|| {
        let served = serve();
        let _ = slint::quit_event_loop();
        served
    });
    slint::run_event_loop_until_quit()?;
    served
        .join()
        .unwrap_or_else(|_| bail!("it stopped by mistake"))
}
