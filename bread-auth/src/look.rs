//! Colours, sizes and motion: Knead's when it is there, else the wallpaper's.

use serde_json::Value;
use slint::{ComponentHandle, Timer};

use crate::{Passwords, Prompt, Theme};

/// Both windows carry the same theme globals.
pub trait Themed: ComponentHandle + 'static {
    fn theme(&self) -> Theme<'_>;
    fn match_tone(&self);
}

macro_rules! themed {
    ($($window:ident)*) => {
        $(impl Themed for $window {
            fn theme(&self) -> Theme<'_> {
                self.global::<Theme>()
            }
            fn match_tone(&self) {
                self.invoke_match_tone();
            }
        })*
    };
}
themed!(Prompt Passwords);

pub fn from_knead(window: &impl Themed, all: &Value) {
    bread_ui::apply_knead!(window.theme(), all);
    window.match_tone();
}

fn from_palette(window: &impl Themed, all: &Value) {
    bread_ui::apply_wallpaper!(window.theme(), all);
    window.match_tone();
}

/// Take the look and keep it current. Keep the timer alive with the window.
pub fn follow(window: &impl Themed) -> Option<Timer> {
    let knead = window.as_weak();
    let wallpaper = window.as_weak();
    bread_ui::follow!(
        move |all| {
            let window = knead.clone();
            let _ = window.upgrade_in_event_loop(move |window| from_knead(&window, &all));
        },
        move |all| {
            if let Some(window) = wallpaper.upgrade() {
                from_palette(&window, &all);
            }
        }
    )
}
