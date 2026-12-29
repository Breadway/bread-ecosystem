//! Asks for the password when a program needs administrator rights. polkit
//! and its helper decide; nothing here grants anything.

use std::{collections::HashMap, process::Stdio, sync::Arc};

use anyhow::{Context, Result, ensure};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::UnixStream,
    process::Command,
    sync::{Mutex, oneshot},
};
use zbus::wire::{OwnedVariant, Variant};
use zeroize::Zeroizing;

use crate::{
    helper::{HelperLine, Transport, discover_transport, parse_helper_line},
    identity::{current_uid, pick_user, read_passwd, users_from_uids},
    session::session_id,
    ui::{Ask, Turn},
};

const PATH: &str = "/com/breadway/PolicyKit1/AuthenticationAgent";
/// As many as `pam_faillock` allows before it locks the account.
const TRIES: usize = 3;

type Identity = (String, HashMap<String, OwnedVariant>);

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
enum Refused {
    #[zbus(error)]
    ZBus(zbus::Error),
    Failed(String),
    Cancelled(String),
}

#[zbus::proxy(
    interface = "org.freedesktop.PolicyKit1.Authority",
    default_service = "org.freedesktop.PolicyKit1",
    default_path = "/org/freedesktop/PolicyKit1/Authority"
)]
trait Authority {
    fn register_authentication_agent(
        &self,
        subject: &(&str, HashMap<&str, Variant<'_>>),
        locale: &str,
        object_path: &str,
    ) -> zbus::Result<()>;
}

struct Agent {
    transport: Transport,
    /// How to stop each request, by its cookie. A cookie is a secret, so it is
    /// never logged.
    open: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl Agent {
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        _icon_name: String,
        details: HashMap<String, String>,
        cookie: String,
        identities: Vec<Identity>,
    ) -> Result<(), Refused> {
        tracing::info!(%action_id, "asked for a password");
        let uids: Vec<u32> = identities.iter().filter_map(uid).collect();
        let users = users_from_uids(&uids, &read_passwd());
        let user = pick_user(&users, current_uid())
            .map(|u| u.name.clone())
            .ok_or_else(|| Refused::Failed("nobody who can log in may allow this".into()))?;
        let (stop, stopped) = oneshot::channel();
        self.open.lock().await.insert(cookie.clone(), stop);
        let ask = question(&action_id, &message, &details, &user);
        let made = tokio::select! {
            made = self.attempts(ask, &user, &cookie) => made,
            _ = stopped => Err(Refused::Cancelled("no longer needed".into())),
        };
        self.open.lock().await.remove(&cookie);
        made
    }

    async fn cancel_authentication(&self, cookie: String) {
        if let Some(stop) = self.open.lock().await.remove(&cookie) {
            let _ = stop.send(());
        }
    }
}

impl Agent {
    async fn attempts(&self, mut ask: Ask, user: &str, cookie: &str) -> Result<(), Refused> {
        let turn = Turn::wait().await;
        for _ in 0..TRIES {
            let Some(password) = turn.ask(ask.clone()).await else {
                return Err(Refused::Cancelled("cancelled by the user".into()));
            };
            ask.warning = match authenticate(&self.transport, user, cookie, &password).await {
                Ok(None) => return Ok(()),
                Ok(Some(why)) => why,
                Err(error) => {
                    tracing::warn!("polkit's helper: {error:#}");
                    "The password could not be checked. Try again.".into()
                }
            };
        }
        Err(Refused::Failed("too many wrong passwords".into()))
    }
}

fn uid((kind, details): &Identity) -> Option<u32> {
    (kind == "unix-user").then_some(())?;
    u32::try_from(details.get("uid")?.try_clone().ok()?).ok()
}

/// What is asked, in words. `message` is written by the program's makers.
fn question(action: &str, message: &str, details: &HashMap<String, String>, user: &str) -> Ask {
    let message = match message.trim() {
        "" => format!("A program wants to do something that needs your password: {action}"),
        said => said.to_owned(),
    };
    Ask {
        heading: "Your password is needed".into(),
        message,
        detail: details.get("command_line").cloned().unwrap_or_default(),
        note: format!("For {user}. Cancel if you did not expect this."),
        action: "Allow".into(),
        ..Ask::default()
    }
}

/// Returns nothing if the password was right, or why it was not.
async fn authenticate(
    transport: &Transport,
    user: &str,
    cookie: &str,
    password: &str,
) -> Result<Option<String>> {
    // Each is one line of what the helper reads.
    let whole = |text: &str| !text.contains(['\n', '\0']);
    ensure!(whole(user) && whole(cookie), "polkit sent something odd");
    if !whole(password) {
        return Ok(Some("A password cannot have more than one line.".into()));
    }
    match transport {
        Transport::Socket(path) => {
            let mut stream = UnixStream::connect(path).await.context("connecting")?;
            let hello = Zeroizing::new(format!("{user}\n{cookie}\n"));
            stream.write_all(hello.as_bytes()).await?;
            let (from, to) = stream.into_split();
            converse(BufReader::new(from), to, password).await
        }
        Transport::Exec(path) => {
            let mut child = Command::new(path)
                .arg(user)
                .env("LC_ALL", "C")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .context("starting")?;
            let mut to = child.stdin.take().context("no way in")?;
            let from = child.stdout.take().context("no way out")?;
            let hello = Zeroizing::new(format!("{cookie}\n"));
            to.write_all(hello.as_bytes()).await?;
            let said = converse(BufReader::new(from), to, password).await;
            let _ = child.wait().await;
            said
        }
    }
}

async fn converse(
    mut from: BufReader<impl AsyncRead + Unpin>,
    mut to: impl AsyncWrite + Unpin,
    password: &str,
) -> Result<Option<String>> {
    let wrong = || "That password didn't work. Try again.".to_owned();
    let mut said = None;
    let mut line = String::new();
    loop {
        line.clear();
        if from.read_line(&mut line).await? == 0 {
            return Ok(Some(said.unwrap_or_else(wrong)));
        }
        match parse_helper_line(&line) {
            HelperLine::PromptEchoOff(_) => {
                let answer = Zeroizing::new(format!("{password}\n"));
                to.write_all(answer.as_bytes()).await?;
                to.flush().await?;
            }
            // A visible question is not for the password.
            HelperLine::PromptEchoOn(_) => {
                to.write_all(b"\n").await?;
                to.flush().await?;
            }
            HelperLine::ErrorMsg(text) | HelperLine::TextInfo(text) => {
                said = Some(text).filter(|t| !t.is_empty()).or(said);
            }
            HelperLine::Success => return Ok(None),
            HelperLine::Failure => return Ok(Some(said.unwrap_or_else(wrong))),
            HelperLine::Other(_) => {}
        }
    }
}

/// Stays registered for as long as the returned connection is kept.
pub async fn start() -> Result<zbus::Connection> {
    let transport = discover_transport().context("polkit's helper is not installed")?;
    let session = session_id().context("this is not a login session")?;
    let agent = Agent {
        transport,
        open: Arc::default(),
    };
    let bus = zbus::connection::Builder::system()
        .serve_at(PATH, agent)
        .build()
        .await
        .context("the system bus")?;
    let subject = HashMap::from([("session-id", Variant::from(session.as_str()))]);
    let locale = std::env::var("LANG").unwrap_or_else(|_| "C".into());
    AuthorityProxy::new(&bus)
        .await?
        .register_authentication_agent(&("unix-session", subject), &locale, PATH)
        .await
        .context("polkit has another agent, or refused this one")?;
    tracing::info!("asking for administrator passwords");
    Ok(bus)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn talk(helper: &str, password: &str) -> (Option<String>, String) {
        let (mut theirs, ours) = tokio::io::duplex(1024);
        let (from, to) = tokio::io::split(ours);
        theirs.write_all(helper.as_bytes()).await.unwrap();
        let said = converse(BufReader::new(from), to, password).await.unwrap();
        let mut sent = vec![0; 1024];
        let n = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            tokio::io::AsyncReadExt::read(&mut theirs, &mut sent),
        )
        .await
        .map_or(0, |n| n.unwrap());
        (said, String::from_utf8_lossy(&sent[..n]).into_owned())
    }

    #[tokio::test]
    async fn the_password_only_goes_to_a_hidden_question() {
        let (said, sent) = talk("PAM_PROMPT_ECHO_OFF Password:\nSUCCESS\n", "hunter2").await;
        assert_eq!((said, sent.as_str()), (None, "hunter2\n"));
        let (_, sent) = talk("PAM_PROMPT_ECHO_ON Name:\nFAILURE\n", "hunter2").await;
        assert_eq!(sent, "\n");
    }

    #[tokio::test]
    async fn a_refusal_says_why() {
        let locked = "PAM_ERROR_MSG The account is locked\nFAILURE\n";
        assert_eq!(talk(locked, "x").await.0.unwrap(), "The account is locked");
        assert!(
            talk("FAILURE\n", "x")
                .await
                .0
                .unwrap()
                .contains("didn't work")
        );
    }

    #[test]
    fn the_command_is_shown() {
        let details = HashMap::from([("command_line".into(), "/usr/bin/id".into())]);
        let ask = question("org.example", "", &details, "alice");
        assert_eq!(ask.detail, "/usr/bin/id");
        assert!(ask.message.contains("org.example") && ask.note.contains("alice"));
    }
}
