//! Knead IPC: the same questions [`crate::hypr`] asks Hyprland, answered from
//! Knead's state in the form Hyprland uses.
//!
//! `hypr::request` comes here by itself when Knead is running, so an app that
//! asks through `hypr` works in both. [`ask`] is for what only Knead has.
//!
//! Knead numbers the workspaces of each monitor separately, so a workspace id
//! is only unique together with its monitor.

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::{json, Value};

const TIMEOUT: Duration = Duration::from_secs(2);

/// `None` outside Knead. The variable can outlive a session, so an address
/// that nothing listens on counts as outside too.
fn connect() -> Option<UnixStream> {
    let path = env::var_os("KNEAD_SOCKET")?;
    UnixStream::connect(path).ok()
}

pub fn is_running() -> bool {
    connect().is_some()
}

fn ask_on(mut stream: UnixStream, request: &Value) -> Result<Value, String> {
    let mut reply = String::new();
    let sent = stream
        .set_read_timeout(Some(TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(TIMEOUT)))
        .and_then(|()| stream.write_all(format!("{request}\n").as_bytes()))
        .and_then(|()| BufReader::new(stream).read_line(&mut reply));
    sent.map_err(|e| e.to_string())?;
    let mut reply: Value = serde_json::from_str(&reply).map_err(|e| e.to_string())?;
    if reply["ok"] == true {
        Ok(reply["data"].take())
    } else {
        Err(reply["error"].as_str().unwrap_or("refused").to_string())
    }
}

/// Send one request to Knead, such as `{"request":"state"}`, and return the
/// data in its reply.
pub fn ask(request: &Value) -> Result<Value, String> {
    ask_on(connect().ok_or("Knead is not running")?, request)
}

/// Answer a request in Hyprland's form. The outer `None` means that Knead is
/// not running, and the inner one that it has no answer.
pub(crate) fn hyprland_request(request: &str) -> Option<Option<String>> {
    let stream = connect()?;
    if let Some(action) = dispatch(request) {
        return Some(ask_on(stream, &action).ok().map(|_| "ok".to_string()));
    }
    Some(answer(stream, request).map(|v| v.to_string()))
}

fn answer(stream: UnixStream, request: &str) -> Option<Value> {
    if request == "j/version" {
        return Some(json!({ "compositor": "knead" }));
    }
    let state = ask_on(stream, &json!({ "request": "state" })).ok()?;
    match request {
        "j/activewindow" => Some(active_window(&state)),
        "j/clients" => Some(clients(&state)),
        "j/activeworkspace" => Some(active_workspace(&state)),
        "j/layers" => Some(layers(&state)),
        "j/monitors" => Some(monitors(
            &ask(&json!({ "request": "monitors" })).ok()?,
            &state,
        )),
        _ => None,
    }
}

/// The two dispatchers that apps use.
fn dispatch(request: &str) -> Option<Value> {
    if let Some(address) = request.strip_prefix("dispatch focuswindow address:0x") {
        let window = u64::from_str_radix(address.trim(), 16).ok()?;
        return Some(json!({ "request": "do", "action": "show", "window": window }));
    }
    let number: u64 = request
        .strip_prefix("dispatch workspace ")?
        .trim()
        .parse()
        .ok()?;
    Some(json!({ "request": "do", "action": "focus", "workspace": number }))
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn whole(value: &Value) -> i64 {
    value.as_f64().unwrap_or(0.0).round() as i64
}

fn space(number: &Value) -> Value {
    json!({ "id": number, "name": number.to_string() })
}

fn active_space(screen: &Value) -> Option<&Value> {
    list(&screen["workspaces"]).find(|w| w["active"] == true)
}

fn window(state: &Value, at: usize, screen: &Value, on: &Value, window: &Value) -> Value {
    let id = window["id"].as_u64().unwrap_or(0);
    let about = &state["windows"][id.to_string()];
    let (r, corner) = (&window["rect"], &screen["rect"]);
    json!({
        "address": format!("0x{id:x}"),
        "class": about["app"].as_str().unwrap_or(""),
        "title": about["title"].as_str().unwrap_or(""),
        "pid": about["pid"],
        "at": [whole(&r["x"]) + whole(&corner["x"]), whole(&r["y"]) + whole(&corner["y"])],
        "size": [whole(&r["w"]), whole(&r["h"])],
        "workspace": space(&on["number"]),
        "monitor": at,
        "floating": window["floating"] == true,
        "fullscreen": i32::from(window["fullscreen"] == true),
        "mapped": true,
        "visible": on["active"] == true,
    })
}

fn clients(state: &Value) -> Value {
    let mut all = Vec::new();
    for (at, screen) in list(&state["screens"]).enumerate() {
        for on in list(&screen["workspaces"]) {
            all.extend(list(&on["windows"]).map(|w| window(state, at, screen, on, w)));
        }
    }
    all.into()
}

fn active_window(state: &Value) -> Value {
    let screens = list(&state["screens"]).enumerate();
    let found = screens
        .filter(|(_, s)| s["active"] == true)
        .find_map(|(at, screen)| {
            let on = active_space(screen)?;
            let focused = list(&on["windows"]).find(|w| w["focused"] == true)?;
            Some(window(state, at, screen, on, focused))
        });
    found.unwrap_or_else(|| json!({}))
}

fn active_workspace(state: &Value) -> Value {
    let screen = list(&state["screens"]).find(|s| s["active"] == true);
    let on = screen.and_then(active_space);
    on.map_or_else(|| json!({}), |on| space(&on["number"]))
}

/// The ids are places in the list of screens, as in [`window`].
fn monitors(monitors: &Value, state: &Value) -> Value {
    let known: Vec<&Value> = list(monitors).collect();
    let screens = list(&state["screens"]).enumerate();
    let one = |(at, screen): (usize, &Value)| {
        let mut monitor = (*known.iter().find(|m| m["name"] == screen["name"])?).clone();
        monitor["id"] = json!(at);
        monitor["focused"] = json!(screen["active"] == true);
        if let Some(on) = active_space(screen) {
            monitor["activeWorkspace"] = space(&on["number"]);
        }
        Some(monitor)
    };
    screens.filter_map(one).collect()
}

fn layers(state: &Value) -> Value {
    let mut all = serde_json::Map::new();
    for screen in list(&state["screens"]) {
        let corner = &screen["rect"];
        let one = |layer: &Value| {
            let r = &layer["rect"];
            json!({
                "namespace": layer["name"],
                "x": whole(&r["x"]) + whole(&corner["x"]),
                "y": whole(&r["y"]) + whole(&corner["y"]),
                "w": whole(&r["w"]), "h": whole(&r["h"]),
            })
        };
        let there: Vec<Value> = list(&screen["layers"]).map(one).collect();
        let name = screen["name"].as_str().unwrap_or("").to_string();
        all.insert(name, json!({ "levels": { "2": there } }));
    }
    all.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn state() -> Value {
        json!({
            "screens": [
                { "name": "DVI-I-1", "active": false, "rect": { "x": 0, "y": 0, "w": 1080, "h": 1920 },
                  "workspaces": [{ "number": 1, "active": true, "windows": [
                      { "id": 16, "focused": true, "rect": { "x": 10, "y": 50, "w": 300, "h": 200 } }] }] },
                { "name": "eDP-1", "active": true, "rect": { "x": 1080, "y": 840, "w": 1920, "h": 1200 },
                  "layers": [{ "name": "bread-shell", "rect": { "x": 0, "y": 0, "w": 1920, "h": 40 } }],
                  "workspaces": [
                      { "number": 1, "active": false, "windows": [] },
                      { "number": 2, "active": true, "windows": [
                          { "id": 26, "focused": true, "rect": { "x": 10.4, "y": 50, "w": 300, "h": 200 } }] }] },
            ],
            "windows": {
                "16": { "app": "zen", "title": "two", "pid": 43 },
                "26": { "app": "kitty", "title": "one", "pid": 42 },
            },
        })
    }

    #[test]
    fn state_is_told_as_hyprland_would() {
        let state = state();
        let active = active_window(&state);
        assert_eq!(
            (&active["class"], &active["address"]),
            (&json!("kitty"), &json!("0x1a"))
        );
        assert_eq!(active["at"], json!([1090, 890]));
        assert_eq!(active_workspace(&state)["name"], "2");
        let list = json!([{ "name": "eDP-1", "x": 1080 }, { "name": "DVI-I-1", "x": 0 }]);
        let monitors = monitors(&list, &state);
        assert_eq!(monitors[1]["name"], "eDP-1");
        assert_eq!(
            (&monitors[1]["focused"], &monitors[1]["x"]),
            (&json!(true), &json!(1080))
        );
        // A window's monitor is an id from that list.
        assert_eq!(clients(&state)[1]["monitor"], monitors[1]["id"]);
        let bar = &layers(&state)["eDP-1"]["levels"]["2"][0];
        assert_eq!(
            (&bar["namespace"], &bar["y"]),
            (&json!("bread-shell"), &json!(840))
        );
        assert_eq!(active_window(&json!({ "screens": [] })), json!({}));
    }

    #[test]
    fn dispatchers_become_actions() {
        let show = dispatch("dispatch focuswindow address:0x1a").unwrap();
        assert_eq!(
            (&show["action"], &show["window"]),
            (&json!("show"), &json!(26))
        );
        assert_eq!(dispatch("dispatch workspace 3").unwrap()["workspace"], 3);
        assert!(dispatch("dispatch exit").is_none() && dispatch("j/clients").is_none());
    }

    #[test]
    fn knead_answers_while_it_runs_and_hyprland_after_that() {
        let _lock = crate::env_test_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("knead.sock");
        let listener = UnixListener::bind(&path).unwrap();
        unsafe { env::set_var("KNEAD_SOCKET", &path) };
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line, "{\"request\":\"state\"}\n");
            let reply = json!({ "ok": true, "data": state() });
            stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
        });
        let window = crate::hypr::active_window();
        server.join().unwrap();
        let after = hyprland_request("j/activewindow");
        unsafe { env::remove_var("KNEAD_SOCKET") };
        assert_eq!(window.unwrap().class, "kitty");
        assert!(after.is_none(), "nothing listens there any more");
    }
}
