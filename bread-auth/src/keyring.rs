//! Asks for the keyring's password. The keyring itself is oo7's, which speaks
//! to the prompter that GNOME's has: `org.gnome.keyring.SystemPrompter`.

use std::{collections::HashMap, sync::Arc};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use tokio::sync::{Mutex, mpsc};
use zbus::{
    message::Header,
    wire::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant},
};

use crate::{
    exchange,
    ui::{Ask, Turn},
};

const NAME: &str = "org.gnome.keyring.SystemPrompter";
const PATH: &str = "/org/gnome/keyring/Prompter";

type Said = HashMap<String, OwnedVariant>;
/// Who asked, and which of its questions this is.
type Asker = (String, OwnedObjectPath);

#[zbus::proxy(interface = "org.gnome.keyring.internal.Prompter.Callback")]
trait Callback {
    fn prompt_ready(
        &self,
        reply: &str,
        properties: HashMap<&str, Variant<'_>>,
        exchange: &str,
    ) -> zbus::Result<()>;
    fn prompt_done(&self) -> zbus::Result<()>;
}

struct Question {
    ask: Ask,
    exchange: String,
}

#[derive(Clone, Default)]
struct Prompter {
    /// Dropping one ends it.
    open: Arc<Mutex<HashMap<Asker, mpsc::Sender<Question>>>>,
}

fn asker(header: &Header<'_>, path: ObjectPath<'_>) -> zbus::fdo::Result<Asker> {
    let sender = header.sender().map(ToString::to_string);
    let sender = sender.ok_or_else(|| zbus::fdo::Error::Failed("who is asking?".into()))?;
    Ok((sender, path.to_owned().into()))
}

#[zbus::interface(name = "org.gnome.keyring.internal.Prompter")]
impl Prompter {
    async fn begin_prompting(
        &self,
        callback: ObjectPath<'_>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        let asker = asker(&header, callback)?;
        let (to, from) = mpsc::channel(4);
        self.open.lock().await.insert(asker.clone(), to);
        let (open, bus) = (self.open.clone(), bus.clone());
        tokio::spawn(async move {
            if let Err(error) = answer(&bus, &asker, from).await {
                tracing::warn!("the keyring: {error:#}");
            }
            open.lock().await.remove(&asker);
        });
        Ok(())
    }

    async fn perform_prompt(
        &self,
        callback: ObjectPath<'_>,
        kind: &str,
        properties: Said,
        exchange: String,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let asker = asker(&header, callback)?;
        let ask = question(kind, &properties);
        let to = self.open.lock().await.get(&asker).cloned();
        let unknown = || zbus::fdo::Error::Failed("that prompt was not begun".into());
        to.ok_or_else(unknown)?
            .try_send(Question { ask, exchange })
            .map_err(|_| unknown())
    }

    async fn stop_prompting(
        &self,
        callback: ObjectPath<'_>,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.open.lock().await.remove(&asker(&header, callback)?);
        Ok(())
    }
}

/// See to one prompt from its beginning to its end.
async fn answer(
    bus: &zbus::Connection,
    (sender, path): &Asker,
    mut questions: mpsc::Receiver<Question>,
) -> Result<()> {
    let callback = CallbackProxy::builder(bus)
        .destination(sender.as_str())
        .path(path)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    // Nobody would close it for an app that has crashed.
    let names = zbus::fdo::DBusProxy::new(bus).await?;
    let mut gone = names
        .receive_name_owner_changed_with_args(&[(0, sender.as_str())])
        .await?;
    let turn = Turn::wait().await;
    callback.prompt_ready("", HashMap::new(), "").await?;
    let talk = async {
        while let Some(Question { ask, exchange }) = questions.recv().await {
            let confirm = ask.confirm;
            // It may be told to stop while the user is still typing.
            let said = tokio::select! {
                said = turn.ask(ask) => said,
                () = closed(&mut questions) => break,
            };
            let (reply, sealed) = match said {
                None => ("no", String::new()),
                Some(_) if confirm => ("yes", String::new()),
                Some(password) => ("yes", exchange::seal(&exchange, &password)?),
            };
            callback
                .prompt_ready(reply, HashMap::new(), &sealed)
                .await?;
        }
        callback.prompt_done().await?;
        anyhow::Ok(())
    };
    tokio::select! {
        done = talk => done,
        _ = gone.next() => Ok(()),
    }
}

async fn closed(questions: &mut mpsc::Receiver<Question>) {
    while !questions.is_closed() || !questions.is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

fn question(kind: &str, said: &Said) -> Ask {
    // Some senders wrap each value twice.
    let value = |name: &str| {
        let value = said.get(name)?.try_clone().ok()?;
        Some(match value.downcast_ref::<Variant<'_>>() {
            Ok(inner) => inner.try_to_owned().ok()?,
            Err(_) => value,
        })
    };
    let text = |name| value(name).and_then(|v| String::try_from(v).ok());
    let text = |name| text(name).unwrap_or_default();
    let fresh = value("password-new").and_then(|v| bool::try_from(v).ok());
    let heading = [text("title"), text("message"), "Keyring".into()];
    Ask {
        heading: heading
            .into_iter()
            .find(|t| !t.is_empty())
            .unwrap_or_default(),
        message: Some(text("description"))
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| text("message")),
        warning: text("warning"),
        action: text("continue-label").replace('_', ""),
        confirm: kind == "confirm",
        fresh: fresh == Some(true),
        ..Ask::default()
    }
}

/// Serves for as long as the returned connection is kept.
pub async fn start() -> Result<zbus::Connection> {
    let bus = zbus::connection::Builder::session()
        .serve_at(PATH, Prompter::default())
        .name(NAME)
        .build()
        .await
        .context("another program already asks for the keyring's password")?;
    tracing::info!("asking for keyring passwords");
    Ok(bus)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_wrapped_once_or_twice() {
        let once = |v: Variant<'_>| v.try_to_owned().unwrap();
        let said = Said::from([
            ("title".into(), once(Variant::from("Unlock Keyring"))),
            (
                "description".into(),
                once(Variant::new(Variant::from("It is locked"))),
            ),
            ("password-new".into(), once(Variant::from(true))),
            ("continue-label".into(), once(Variant::from("_Unlock"))),
        ]);
        let ask = question("password", &said);
        assert_eq!(
            (ask.heading.as_str(), ask.message.as_str()),
            ("Unlock Keyring", "It is locked")
        );
        assert!(ask.fresh && !ask.confirm);
        assert_eq!(ask.action, "Unlock");
    }
}
