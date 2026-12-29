//! The one window. Whoever needs it waits for a turn, so that two questions
//! are never on the screen at once.

use std::{
    cell::RefCell,
    sync::atomic::{AtomicU64, Ordering},
};

use slint::{CloseRequestResponse, ComponentHandle};
use tokio::sync::{Mutex, MutexGuard, oneshot};
use zeroize::Zeroizing;

use crate::{Prompt, look};

pub type Secret = Zeroizing<String>;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ask {
    pub heading: String,
    pub message: String,
    pub detail: String,
    pub note: String,
    pub warning: String,
    pub action: String,
    pub confirm: bool,
    pub fresh: bool,
}

struct Shown {
    window: Prompt,
    _look: Option<slint::Timer>,
    turn: u64,
    reply: Option<oneshot::Sender<Option<Secret>>>,
}

thread_local! {
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

static BUSY: Mutex<()> = Mutex::const_new(());
static TURNS: AtomicU64 = AtomicU64::new(1);

/// The right to ask. The window closes when this is dropped.
pub struct Turn {
    id: u64,
    _busy: MutexGuard<'static, ()>,
}

impl Turn {
    pub async fn wait() -> Self {
        let _busy = BUSY.lock().await;
        Self {
            id: TURNS.fetch_add(1, Ordering::Relaxed),
            _busy,
        }
    }

    /// Nothing if it was cancelled.
    pub async fn ask(&self, ask: Ask) -> Option<Secret> {
        let (reply, answer) = oneshot::channel();
        let id = self.id;
        let sent = slint::invoke_from_event_loop(move || {
            if let Err(error) = show(id, &ask, reply) {
                tracing::error!("the password window: {error}");
            }
        });
        sent.ok()?;
        answer.await.ok().flatten()
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let id = self.id;
        let _ = slint::invoke_from_event_loop(move || {
            let shown = SHOWN.with_borrow_mut(|s| s.take_if(|s| s.turn == id));
            if let Some(shown) = shown {
                let _ = shown.window.hide();
            }
        });
    }
}

fn reply(answer: Option<Secret>) {
    let to = SHOWN.with_borrow_mut(|s| s.as_mut().and_then(|s| s.reply.take()));
    if let Some(to) = to {
        let _ = to.send(answer);
    }
}

fn make() -> Result<(Prompt, Option<slint::Timer>), slint::PlatformError> {
    let window = Prompt::new()?;
    let look = look::follow(&window);
    let weak = window.as_weak();
    window.on_answered(move |text| {
        if let Some(window) = weak.upgrade() {
            window.set_busy(true);
        }
        reply(Some(Zeroizing::new(text.to_string())));
    });
    window.on_cancelled(|| reply(None));
    window.window().on_close_requested(|| {
        reply(None);
        CloseRequestResponse::KeepWindowShown
    });
    Ok((window, look))
}

fn show(
    turn: u64,
    ask: &Ask,
    to: oneshot::Sender<Option<Secret>>,
) -> Result<(), slint::PlatformError> {
    let old = SHOWN.take().filter(|s| s.turn == turn);
    let is_new = old.is_none();
    let (window, look) = match old {
        Some(old) => (old.window, old._look),
        None => make()?,
    };
    window.set_heading(ask.heading.as_str().into());
    window.set_message(ask.message.as_str().into());
    window.set_detail(ask.detail.as_str().into());
    window.set_note(ask.note.as_str().into());
    window.set_warning(ask.warning.as_str().into());
    let action = Some(ask.action.as_str()).filter(|a| !a.is_empty());
    window.set_action(action.unwrap_or("Continue").into());
    window.set_confirm(ask.confirm);
    window.set_fresh(ask.fresh);
    window.set_busy(false);
    if is_new {
        window.show()?;
    }
    window.invoke_begin();
    SHOWN.set(Some(Shown {
        window,
        _look: look,
        turn,
        reply: Some(to),
    }));
    Ok(())
}
