//! Palette, contrast, timing and Knead look helper shared by Bread apps.
//!
//! `Rgb` keeps this crate free of a Slint dependency. The exported macros
//! expand in the app crate, where `slint` is already a dependency.
#![allow(clippy::needless_return)]

use serde_json::Value;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;
use std::thread;

/// How far text must stand out from what is behind it.
pub const CONTRAST: f32 = 4.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
}

/// Parse a `#rrggbb` or `rgba(rrggbbaa)` colour from Knead or a palette file.
pub fn colour(value: &Value) -> Option<Rgb> {
    let text = value.as_str()?;
    if let Some(hex) = text.strip_prefix("rgba(").and_then(|t| t.strip_suffix(')')) {
        let [r, g, b, a] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
        return Some(Rgb { r, g, b, a });
    }
    let hex = text.strip_prefix('#').filter(|h| h.len() == 6)?;
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some(Rgb::new(r, g, b))
}

/// Whether a colour wants dark ink on it.
pub fn is_light(c: Rgb) -> bool {
    brightness(c) > 0.55
}

pub fn brightness(c: Rgb) -> f32 {
    (0.299 * f32::from(c.r) + 0.587 * f32::from(c.g) + 0.114 * f32::from(c.b)) / 255.0
}

/// WCAG contrast ratio between two opaque colours.
pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    fn lum(c: Rgb) -> f32 {
        let ch = |v: u8| {
            let s = f32::from(v) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
    }
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Mix `a` with `b` by `t`, where `t` is the weight of `a`.
pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let blend = |x: u8, y: u8| (f32::from(x) * t + f32::from(y) * (1.0 - t)).round() as u8;
    Rgb {
        r: blend(a.r, b.r),
        g: blend(a.g, b.g),
        b: blend(a.b, b.b),
        a: (f32::from(a.a) * t + f32::from(b.a) * (1.0 - t)).round() as u8,
    }
}

/// Keep `ink` if it reads on `background`, otherwise use a fixed near-black or
/// near-white so text never disappears on a loud wallpaper.
pub fn readable(background: Rgb, ink: Rgb) -> Rgb {
    if contrast(background, ink) >= CONTRAST {
        return ink;
    }
    let dark = Rgb::new(10, 10, 10);
    let light = Rgb::new(246, 246, 246);
    if contrast(background, dark) >= contrast(background, light) {
        dark
    } else {
        light
    }
}

/// Derive `(motion, fade, bouncy)` milliseconds from Knead's spring.
pub fn timing(stiffness: f64, damping: f64, instant: bool) -> (i64, i64, bool) {
    if instant {
        return (0, 0, false);
    }
    let half = damping / 2.0;
    let slowest = (half - (half * half - stiffness).max(0.0).sqrt()).max(1e-4);
    let motion = (4000.0 / slowest).clamp(80.0, 600.0).round() as i64;
    let bouncy = half / stiffness.max(1e-4).sqrt() < 0.6;
    (motion, motion / 2, bouncy)
}

/// The socket Knead listens on.
pub fn knead_path() -> Option<PathBuf> {
    if let Some(known) = env::var_os("KNEAD_SOCKET") {
        return Some(PathBuf::from(known));
    }
    let folder = PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?);
    let mut name = std::ffi::OsString::from("knead-");
    name.push(env::var_os("WAYLAND_DISPLAY")?);
    name.push(".sock");
    Some(folder.join(name))
}

/// Connect to Knead and call `apply` with settings now and whenever they
/// change. Reconnects when Knead restarts. Returns false if there is no socket.
pub fn listen_knead<F>(mut apply: F) -> bool
where
    F: FnMut(Value) + Send + 'static,
{
    let Some(path) = knead_path() else {
        return false;
    };
    thread::spawn(move || loop {
        if let Ok(mut stream) = UnixStream::connect(&path) {
            if stream
                .write_all(b"{\"request\":\"settings\"}\n{\"request\":\"subscribe\"}\n")
                .is_ok()
            {
                for (n, line) in BufReader::new(stream).lines().enumerate() {
                    let Some(mut said) = line
                        .ok()
                        .and_then(|l| serde_json::from_str::<Value>(&l).ok())
                    else {
                        break;
                    };
                    if said["event"] == "settings" || n == 0 {
                        apply(said["data"].take());
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(500));
    });
    true
}

/// Where bread gives us a palette when Knead is not running.
pub fn palette_path() -> Option<PathBuf> {
    let absolute = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let cache = absolute("XDG_CACHE_HOME").or_else(|| Some(absolute("HOME")?.join(".cache")))?;
    Some(cache.join("bread/palette.json"))
}

pub fn read_palette(path: &std::path::Path) -> Option<Value> {
    let text = fs::read(path).ok()?;
    serde_json::from_slice::<Value>(&text).ok()
}

#[doc(hidden)]
#[macro_export]
macro_rules! to_color {
    ($c:expr) => {{
        let c = $c;
        slint::Color::from_argb_u8(c.a, c.r, c.g, c.b)
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! set_colours {
    ($theme:expr, $all:expr $(,)?) => {{
        let theme = &$theme;
        let all = $all;
        if let Some(c) = $crate::look::colour(&all["panel_colour"]) {
            theme.set_bg($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["text_colour"]) {
            theme.set_fg($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["active_border"]) {
            theme.set_accent($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["on_accent"]) {
            theme.set_on($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["raise"]) {
            theme.set_raise($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["raise2"]) {
            theme.set_raise2($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["mute"]) {
            theme.set_mute($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["red"]) {
            theme.set_red($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["amber"]) {
            theme.set_amber($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["green"]) {
            theme.set_green($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["blue"]) {
            theme.set_blue($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["pink"]) {
            theme.set_pink($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["teal"]) {
            theme.set_teal($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["shade"]) {
            theme.set_shade($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["backdrop"]) {
            theme.set_backdrop($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["mark_hide"]) {
            theme.set_mark_hide($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["on_red"]) {
            theme.set_on_red($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["button_hover"]) {
            theme.set_button_hover($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["scene_tile"]) {
            theme.set_scene_tile($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["slider_fill"]) {
            theme.set_slider_fill($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["line_rest"]) {
            theme.set_line_rest($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["line_hover"]) {
            theme.set_line_hover($crate::to_color!(c));
        }
        if let Some(c) = $crate::look::colour(&all["clear"]) {
            theme.set_clear($crate::to_color!(c));
        }
        if let Some(v) = all["day"].as_bool() {
            theme.set_day(v);
        }
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! set_numbers {
    ($theme:expr, $all:expr; $($set:ident),* $(,)?) => {{
        $(
            if let Some(v) = $all[&stringify!($set)[4..]].as_f64() {
                $theme.$set(v as f32);
            }
        )*
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! set_floats {
    ($theme:expr, $all:expr; $($set:ident),* $(,)?) => {{
        $(
            if let Some(v) = $all[&stringify!($set)[4..]].as_f64() {
                $theme.$set(v as f32);
            }
        )*
    }};
}

/// Apply all of Knead's standard theme values to a generated `Theme` global.
#[macro_export]
macro_rules! apply_knead {
    ($theme:expr, $all:expr) => {{
        let theme = $theme;
        let all = $all;
        $crate::set_colours!(theme, all);
        $crate::set_numbers!(
            theme, all;
            set_text_badge, set_text_note,
            set_text_label, set_text_body, set_text_clock, set_text_input,
            set_text_heading, set_text_display, set_text_cursor,
            set_radius_hairline, set_radius_dot, set_radius_bar, set_radius_mark,
            set_radius_key, set_radius_tile, set_radius_chip, set_radius_control,
            set_radius_circle, set_radius_row, set_radius_card, set_radius_panel,
            set_space_none, set_space_adjacent, set_space_tighter, set_space_tight,
            set_space_compact, set_space_snug, set_space_small, set_space_base,
            set_space_medium, set_space_large, set_space_wider, set_space_wide,
            set_space_section, set_space_gutter, set_space_hints,
            set_space_hints_column, set_space_note_action, set_border_none,
            set_border_thin, set_border_card, set_border_focus, set_border_strong,
            set_bar_height, set_bar_width, set_size_button, set_size_button_small,
            set_size_row, set_size_field, set_size_tile, set_size_bar_item,
            set_touch_target, set_opacity_disabled, set_page_width,
            set_text_editor, set_size_bar,
        );
        $crate::set_floats!(theme, all; set_opacity_ring, set_icon_line);
        if let Some(v) = all["font"].as_str() { theme.set_font(slint::SharedString::from(v)); }
        if let Some(v) = all["mono"].as_str() { theme.set_mono(slint::SharedString::from(v)); }
        let spring = all
            .get("spring")
            .filter(|m| m.is_object())
            .or_else(|| all.get("motion").filter(|m| m.is_object()));
        let preset = all.get("motion").and_then($crate::serde_json::Value::as_str).unwrap_or("usual");
        let (motion, fade, bouncy, pace, instant) = if let Some(spring) = spring {
            let stiffness = spring["stiffness"].as_f64().unwrap_or(420.0);
            let damping = spring["damping"].as_f64().unwrap_or(32.0);
            let instant = spring["instant"] == true || spring["instant"].as_bool().unwrap_or(false);
            let (motion, fade, bouncy) = $crate::look::timing(stiffness, damping, instant);
            let pace = if instant {
                0.0
            } else {
                match preset {
                    "calm" => 1.6,
                    "quick" => 0.6,
                    _ => 1.0,
                }
            };
            (motion, fade, bouncy, pace, instant)
        } else {
            let pace = match preset {
                "none" | "instant" => 0.0,
                "calm" => 1.6,
                "quick" => 0.6,
                _ => 1.0,
            };
            let motion = (250.0 * pace) as i64;
            (motion, motion / 2, preset == "bouncy", pace, pace == 0.0)
        };
        theme.set_reduced_motion(instant);
        theme.set_motion(motion as i64);
        theme.set_fade(fade as i64);
        theme.set_bouncy(bouncy);
        theme.set_pace(pace as f32);
        let own = all["glyphs"].as_object().cloned().unwrap_or_default();
        let turn = if own.is_empty() { 0 } else { theme.get_glyphs().wrapping_add(1) };
        theme.set_glyphs(turn);
        theme.on_glyph(move |name, _turn| {
            let drawing = own.get(name.as_str()).and_then($crate::serde_json::Value::as_str);
            slint::SharedString::from(drawing.unwrap_or_default())
        });
    }};
}

/// Apply a fallback wallpaper palette when Knead is not running.
#[macro_export]
macro_rules! apply_wallpaper {
    ($theme:expr, $all:expr) => {{
        let theme = $theme;
        let all = $all;
        if let (Some(bg), Some(fg)) = (
            $crate::look::colour(&all["special"]["background"]),
            $crate::look::colour(&all["special"]["foreground"]),
        ) {
            let fg = $crate::look::readable(fg, bg);
            let mute = $crate::look::readable($crate::look::mix(fg, bg, 0.60), bg);
            theme.set_bg($crate::to_color!(bg));
            theme.set_fg($crate::to_color!(fg));
            theme.set_mute($crate::to_color!(mute));
            theme.set_day($crate::look::is_light(bg));
        }
        if let Some(accent) = $crate::look::colour(&all["colors"]["color4"]) {
            theme.set_accent($crate::to_color!(accent));
            let ink = if $crate::look::is_light(accent) {
                0x10u8
            } else {
                0xffu8
            };
            theme.set_on(slint::Color::from_rgb_u8(ink, ink, ink));
        }
    }};
}

/// Follow Knead live, otherwise follow the wallpaper palette and poll it.
#[macro_export]
macro_rules! follow {
    ($on_knead:expr, $on_palette:expr) => {{
        let mut on_knead = $on_knead;
        if $crate::look::listen_knead(move |value| on_knead(value)) {
            None
        } else {
            let path = $crate::look::palette_path();
            let Some(path) = path else { return None };
            let mut on_palette = $on_palette;
            let mut seen: Option<std::time::SystemTime> = None;
            let mut read = move || {
                let changed = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                if changed == seen {
                    return;
                }
                seen = changed;
                if let Some(all) = $crate::look::read_palette(&path) {
                    on_palette(all);
                }
            };
            read();
            let timer = slint::Timer::default();
            timer.start(
                slint::TimerMode::Repeated,
                std::time::Duration::from_secs(2),
                read,
            );
            Some(timer)
        }
    }};
}


/// Generate the standard look module for an app whose window type is given.
/// The callback receives the window after each theme application.
#[macro_export]
macro_rules! theme_app {
    ($window:ty, $on_update:expr) => {
        /// Use Knead's look when it is running.
        pub fn from_knead(window: &$window, all: &$crate::serde_json::Value) {
            use slint::ComponentHandle as _;
            bread_ui::apply_knead!(window.global::<Theme>(), all);
            #[allow(clippy::redundant_closure_call)]
            ($on_update)(window);
        }

        /// Use the wallpaper palette when Knead is not running.
        pub fn from_wallpaper(window: &$window, all: &$crate::serde_json::Value) {
            use slint::ComponentHandle as _;
            bread_ui::apply_wallpaper!(window.global::<Theme>(), all);
            #[allow(clippy::redundant_closure_call)]
            ($on_update)(window);
        }

        /// Follow Knead live, else the wallpaper palette.
        pub fn follow(window: &$window) -> Option<slint::Timer> {
            use slint::ComponentHandle as _;
            let knead = window.as_weak();
            let wallpaper = window.as_weak();
            bread_ui::follow!(
                move |all| {
                    let window = knead.clone();
                    let _ = window.upgrade_in_event_loop(move |window| from_knead(&window, &all));
                },
                move |all| {
                    if let Some(window) = wallpaper.upgrade() {
                        from_wallpaper(&window, &all);
                    }
                }
            )
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn knead_colours_are_read_in_both_forms() {
        assert_eq!(colour(&json!("#e8f1ef")), Some(Rgb::new(0xe8, 0xf1, 0xef)));
        assert_eq!(
            colour(&json!("rgba(01020380)")),
            Some(Rgb {
                r: 1,
                g: 2,
                b: 3,
                a: 0x80
            })
        );
    }

    #[test]
    fn springs_become_durations() {
        let (motion, fade, bouncy) = timing(420.0, 32.0, false);
        assert_eq!(motion, 250);
        assert_eq!(fade, 125);
        assert!(!bouncy);
        assert_eq!(timing(420.0, 32.0, true), (0, 0, false));
    }

    #[test]
    fn unreadable_wallpaper_text_is_corrected() {
        let bg = Rgb::new(240, 240, 240);
        let ink = readable(bg, Rgb::new(250, 250, 250));
        assert!(contrast(bg, ink) >= CONTRAST);
    }
}
