//! The saved passwords: look for one, see it, copy it or delete it.

use std::{
    cell::RefCell,
    collections::HashMap,
    io::Write,
    process::{Command, Stdio},
    rc::Rc,
};

use anyhow::{Context, Result, ensure};
use oo7::dbus::{Item, Service};
use slint::{ComponentHandle, ModelRc, VecModel};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use zeroize::Zeroizing;

use crate::{Passwords, Saved, look};

enum Wish {
    List,
    Lock(bool),
    Show(String),
    Copy(String),
    Delete(String),
}

#[derive(Debug, Clone, Default)]
struct Entry {
    path: String,
    title: String,
    note: String,
    details: String,
}

#[derive(Default)]
struct Page {
    all: Vec<Entry>,
}

/// What is worth telling about where a password belongs.
fn describe(attributes: &HashMap<String, String>, keyring: &str) -> (String, String) {
    let mut known: Vec<_> = attributes
        .iter()
        .filter(|(name, _)| !name.starts_with("xdg:"))
        .collect();
    known.sort();
    let first = [
        "service",
        "server",
        "domain",
        "application",
        "app_id",
        "user",
        "username",
        "account",
    ];
    let mut note: Vec<&str> = first
        .iter()
        .filter_map(|n| attributes.get(*n).map(String::as_str))
        .collect();
    note.retain(|n| !n.is_empty());
    note.dedup();
    let note = if note.is_empty() {
        format!("In {keyring}")
    } else {
        note.join(" · ")
    };
    let mut details = vec![format!("Keyring: {keyring}")];
    details.extend(known.iter().map(|(name, value)| format!("{name}: {value}")));
    (note, details.join("\n"))
}

async fn find(service: &Service, path: &str) -> Result<Item> {
    for keyring in service.collections().await? {
        for item in keyring.items().await? {
            if item.path().as_str() == path {
                return Ok(item);
            }
        }
    }
    anyhow::bail!("It is not there any more")
}

async fn list(service: &Service) -> Result<(Vec<Entry>, bool)> {
    let (mut all, mut locked) = (Vec::new(), false);
    for keyring in service.collections().await? {
        if keyring.is_locked().await? {
            locked = true;
            continue;
        }
        let name = keyring.label().await?;
        for item in keyring.items().await? {
            // Another program may delete one while this is reading.
            let (Ok(title), Ok(attributes)) = (item.label().await, item.attributes().await) else {
                continue;
            };
            let (note, details) = describe(&attributes, &name);
            let title = if title.is_empty() {
                "Without a name".into()
            } else {
                title
            };
            all.push(Entry {
                path: item.path().to_string(),
                title,
                note,
                details,
            });
        }
    }
    all.sort_by_key(|e| e.title.to_lowercase());
    Ok((all, locked))
}

async fn secret(service: &Service, path: &str) -> Result<Zeroizing<Vec<u8>>> {
    let secret = find(service, path).await?.secret().await?;
    Ok(Zeroizing::new(secret.as_bytes().to_vec()))
}

fn copy(secret: &[u8]) -> Result<()> {
    // Marked, so that a clipboard history leaves it out.
    let mut child = Command::new("wl-copy")
        .args(["--sensitive", "--type", "text/plain"])
        .stdin(Stdio::piped())
        .spawn()
        .context("wl-copy is not installed")?;
    child.stdin.take().context("no way in")?.write_all(secret)?;
    ensure!(child.wait()?.success(), "It could not be copied");
    Ok(())
}

type Weak = slint::Weak<Passwords>;

fn tell(window: &Weak, text: String) {
    let _ = window.upgrade_in_event_loop(move |w| w.set_said(text.into()));
}

async fn grant(service: &Service, wish: Wish, window: &Weak) -> Result<bool> {
    match wish {
        Wish::List => return Ok(true),
        Wish::Lock(lock) => {
            for keyring in service.collections().await? {
                if lock {
                    keyring.lock(None).await?;
                } else {
                    keyring.unlock(None).await?;
                }
            }
            return Ok(true);
        }
        Wish::Show(path) => {
            let secret = secret(service, &path).await?;
            let text = match std::str::from_utf8(&secret) {
                Ok(text) => Zeroizing::new(text.to_owned()),
                Err(_) => Zeroizing::new(format!("{} bytes that are not text", secret.len())),
            };
            let _ = window.upgrade_in_event_loop(move |w| {
                w.set_secret(text.as_str().into());
                w.set_shown(true);
            });
        }
        Wish::Copy(path) => {
            copy(&secret(service, &path).await?)?;
            tell(window, "Copied".into());
        }
        Wish::Delete(path) => {
            find(service, &path).await?.delete(None).await?;
            return Ok(true);
        }
    }
    Ok(false)
}

async fn serve(mut wishes: UnboundedReceiver<Wish>, window: Weak) -> Result<()> {
    let service = Service::new().await.context("The keyring is not running")?;
    while let Some(wish) = wishes.recv().await {
        match grant(&service, wish, &window).await {
            Ok(false) => continue,
            Ok(true) => {}
            Err(why) => {
                tell(&window, why.to_string());
                let text = why.to_string();
                let _ = window.upgrade_in_event_loop(move |w| w.set_message(text.into()));
                continue;
            }
        }
        let (all, locked) = list(&service).await?;
        let _ = window.upgrade_in_event_loop(move |w| {
            PAGE.with_borrow_mut(|page| page.all = all);
            w.set_locked(locked);
            close(&w);
            draw(&w);
        });
    }
    Ok(())
}

thread_local! {
    static PAGE: RefCell<Page> = RefCell::default();
}

fn close(window: &Passwords) {
    window.set_open(-1);
    window.set_secret("".into());
    window.set_shown(false);
    window.set_said("".into());
}

fn matches(entry: &Entry, search: &str) -> bool {
    let all = format!("{} {} {}", entry.title, entry.note, entry.details).to_lowercase();
    search
        .to_lowercase()
        .split_whitespace()
        .all(|word| all.contains(word))
}

fn draw(window: &Passwords) {
    let search = window.get_search();
    PAGE.with_borrow(|page| {
        let fits = page
            .all
            .iter()
            .enumerate()
            .filter(|(_, e)| matches(e, &search));
        let items: Vec<Saved> = fits
            .map(|(id, e)| Saved {
                id: id as i32,
                title: (&e.title).into(),
                note: (&e.note).into(),
            })
            .collect();
        let message = match (window.get_locked(), page.all.is_empty(), items.is_empty()) {
            (true, true, _) => "The keyring is locked. Unlock it to see what is in it.",
            (true, ..) => "Some keyrings are locked, and not shown here.",
            (_, true, _) => "Passwords that apps save are listed here.",
            (_, _, true) => "Nothing matches. Try another word.",
            _ => "",
        };
        window.set_message(message.into());
        window.set_items(ModelRc::new(VecModel::from(items)));
    });
}

fn connect(window: &Passwords, wishes: UnboundedSender<Wish>) {
    let wishes = Rc::new(wishes);
    let open = |window: &Passwords| {
        let id = usize::try_from(window.get_open()).ok()?;
        PAGE.with_borrow(|page| page.all.get(id).cloned())
    };
    let weak = window.as_weak();
    window.on_filter(move || {
        if let Some(window) = weak.upgrade() {
            close(&window);
            draw(&window);
        }
    });
    let weak = window.as_weak();
    window.on_choose(move |id| {
        let Some(window) = weak.upgrade() else { return };
        close(&window);
        window.set_open(id);
        let entry = open(&window).unwrap_or_default();
        window.set_open_title(entry.title.into());
        window.set_open_details(entry.details.into());
    });
    let (weak, to) = (window.as_weak(), wishes.clone());
    window.on_show_secret(move |show| {
        let Some(window) = weak.upgrade() else { return };
        window.set_shown(false);
        window.set_secret("".into());
        if let Some(entry) = open(&window).filter(|_| show) {
            let _ = to.send(Wish::Show(entry.path));
        }
    });
    let (weak, to) = (window.as_weak(), wishes.clone());
    window.on_copy(move || {
        if let Some(entry) = weak.upgrade().and_then(|w| open(&w)) {
            let _ = to.send(Wish::Copy(entry.path));
        }
    });
    let (weak, to) = (window.as_weak(), wishes.clone());
    window.on_delete(move || {
        if let Some(entry) = weak.upgrade().and_then(|w| open(&w)) {
            let _ = to.send(Wish::Delete(entry.path));
        }
    });
    let to = wishes.clone();
    window.on_unlock(move || drop(to.send(Wish::Lock(false))));
    window.on_lock(move || drop(wishes.send(Wish::Lock(true))));
}

pub fn open() -> Result<()> {
    let window = Passwords::new()?;
    let _look = look::follow(&window);
    let (to, wishes) = unbounded_channel();
    to.send(Wish::List)?;
    connect(&window, to);
    let weak = window.as_weak();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let done = runtime
            .map_err(Into::into)
            .and_then(|r| r.block_on(serve(wishes, weak.clone())));
        if let Err(why) = done {
            tracing::error!("{why:#}");
            let _ = weak.upgrade_in_event_loop(move |w| w.set_message(why.to_string().into()));
        }
    });
    window.invoke_begin();
    window.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_says_where_it_belongs_and_can_be_found() {
        let attributes = [
            ("service", "mail.example"),
            ("username", "alice"),
            ("xdg:schema", "x"),
        ];
        let attributes = attributes.map(|(a, b)| (a.to_owned(), b.to_owned())).into();
        let (note, details) = describe(&attributes, "Login");
        assert_eq!(note, "mail.example · alice");
        assert!(details.contains("Keyring: Login") && !details.contains("xdg"));
        assert_eq!(describe(&HashMap::new(), "Login").0, "In Login");
        let entry = Entry {
            title: "Mail".into(),
            note,
            details,
            ..Entry::default()
        };
        assert!(matches(&entry, "MAIL alice") && !matches(&entry, "bob"));
    }
}
