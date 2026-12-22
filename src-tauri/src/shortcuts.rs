//! Voice shortcuts while another window has focus: mute, deafen, leave and push-to-talk. The web
//! client (`src/stores/globalShortcuts.ts`) decides which and when - only during a call, with the
//! setting on - and this side reports them going down and up. The Electron twin is
//! `electron/src/shortcuts`.
//!
//! - Windows: asks, many times a second, whether the keys of those shortcuts are down. A system
//!   hotkey (`RegisterHotKey`) would take the combination away from every other app and never say
//!   when it was let go; a keyboard hook would see everything typed. This does neither: it cannot
//!   learn about any key it was not given. Windows does not answer it while a program running as
//!   administrator has focus.
//! - macOS: a system hotkey, which does report the release, and needs no permission.
//! - Linux builds of this shell offer nothing (the Linux app is the Electron one).

// Which half is used depends on the platform; the pure parts are tested on all of them.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewWindow};
#[cfg(any(windows, target_os = "macos"))]
use tauri::Emitter;

use crate::MAIN_WINDOW;

const PUSH_TO_TALK: &str = "pushToTalk";
const MAX_SHORTCUTS: usize = 16;
const MAX_TEXT: usize = 64;

#[derive(Clone, Copy, Serialize)]
pub struct Info {
    mode: &'static str,
    /// Whether letting go is reported too; push-to-talk needs it.
    release: bool,
}

/// One shortcut as the page names it. The description it also sends is for Linux.
#[derive(Clone, Debug, Deserialize)]
pub struct Shortcut {
    id: String,
    combo: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Outcome {
    failed: Vec<String>,
    denied: bool,
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Serialize)]
struct Trigger<'a> {
    id: &'a str,
    down: bool,
}

#[cfg(any(windows, target_os = "macos"))]
fn trigger(app: &AppHandle, id: &str, down: bool) {
    let _ = app.emit_to(MAIN_WINDOW, "global-shortcut", Trigger { id, down });
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Mods {
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
}

impl Mods {
    /// Every modifier of `self` is held in `held`.
    fn within(self, held: Mods) -> bool {
        (!self.ctrl || held.ctrl) && (!self.alt || held.alt) && (!self.shift || held.shift) && (!self.meta || held.meta)
    }
}

/// "Ctrl+Shift+M": modifiers in that order, then `KeyboardEvent.key` (which can be "+").
fn parse(combo: &str) -> Option<(Mods, &str)> {
    let mut rest = combo;
    let mut mods = Mods::default();
    for (prefix, flag) in [("Ctrl+", &mut mods.ctrl), ("Alt+", &mut mods.alt), ("Shift+", &mut mods.shift), ("Meta+", &mut mods.meta)] {
        if let Some(r) = rest.strip_prefix(prefix).filter(|r| !r.is_empty()) {
            *flag = true;
            rest = r;
        }
    }
    (!rest.is_empty()).then_some((mods, rest))
}

/// The number of an F-key, 1 to 24.
fn f_key(key: &str) -> Option<u16> {
    key.strip_prefix('F')?.parse().ok().filter(|n| (1..=24).contains(n))
}

fn clean(list: Vec<Shortcut>) -> Vec<Shortcut> {
    let mut out: Vec<Shortcut> = Vec::new();
    for s in list.into_iter().take(MAX_SHORTCUTS) {
        if s.id.len() <= MAX_TEXT && s.combo.len() <= MAX_TEXT && !out.iter().any(|o| o.id == s.id) {
            out.push(s);
        }
    }
    out
}

/// Turns "is this key down" into presses and releases of the shortcuts.
#[derive(Default)]
struct Watcher {
    bindings: Vec<Binding>,
}

#[derive(Clone, Debug)]
struct Binding {
    id: String,
    mods: Mods,
    /// The keys that count as this one: "1" is on the top row and on the number pad.
    keys: Vec<u16>,
    /// The key was down the last time it was looked at.
    held: bool,
    /// It went down as this shortcut, so letting go is reported.
    active: bool,
}

impl Watcher {
    /// A key that is already down when the watching starts has to be let go first.
    fn new(mut bindings: Vec<Binding>, is_down: impl Fn(u16) -> bool) -> Self {
        for b in &mut bindings {
            b.held = b.keys.iter().any(|k| is_down(*k));
        }
        Self { bindings }
    }

    fn step(&mut self, held: Mods, is_down: impl Fn(u16) -> bool) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        for b in &mut self.bindings {
            let down = b.keys.iter().any(|k| is_down(*k));
            if down && !b.held {
                // Talking goes on while Shift is held to run; muting needs the exact combination.
                b.active = if b.id == PUSH_TO_TALK { b.mods.within(held) } else { b.mods == held };
                if b.active {
                    out.push((b.id.clone(), true));
                }
            } else if !down && b.active {
                b.active = false;
                out.push((b.id.clone(), false));
            }
            b.held = down;
        }
        out
    }
}

#[cfg(windows)]
mod platform {
    use std::{
        sync::{Arc, Condvar, Mutex},
        time::Duration,
    };

    use tauri::AppHandle;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VkKeyScanW};

    use super::{f_key, parse, trigger, Binding, Info, Mods, Outcome, Shortcut, Watcher};

    pub const INFO: Option<Info> = Some(Info { mode: "passive", release: true });
    /// Short enough that no press is missed and push-to-talk does not clip the first word.
    const POLL: Duration = Duration::from_millis(15);

    #[derive(Default)]
    struct Shared {
        /// A new set, not yet picked up by the thread.
        next: Option<Vec<Binding>>,
        started: bool,
    }

    #[derive(Default)]
    pub struct Shortcuts(Arc<(Mutex<Shared>, Condvar)>);

    fn is_down(vk: u16) -> bool {
        // The top bit: down right now.
        unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
    }

    fn mods() -> Mods {
        // VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN
        Mods { ctrl: is_down(0x11), alt: is_down(0x12), shift: is_down(0x10), meta: is_down(0x5B) || is_down(0x5C) }
    }

    /// The virtual keys a `KeyboardEvent.key` can come from; empty when there is none.
    fn virtual_keys(key: &str) -> Vec<u16> {
        if let Some(n) = f_key(key) {
            return vec![0x6F + n];
        }
        let mut chars = key.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if c.is_ascii_uppercase() {
                return vec![c as u16];
            }
            if let Some(d) = c.to_digit(10) {
                return vec![0x30 + d as u16, 0x60 + d as u16];
            }
            let mut out = Vec::new();
            // Where the current keyboard layout has the character. The shift state it also gives is
            // already in the combo.
            let mut utf16 = [0u16; 2];
            if let [unit] = c.encode_utf16(&mut utf16) {
                let scan = unsafe { VkKeyScanW(*unit) };
                if scan != -1 {
                    out.push(scan as u16 & 0xFF);
                }
            }
            match c {
                '*' => out.push(0x6A),
                '+' => out.push(0x6B),
                '-' => out.push(0x6D),
                '.' => out.push(0x6E),
                '/' => out.push(0x6F),
                _ => {}
            }
            return out;
        }
        let vk = match key {
            "Backspace" => 0x08,
            "Tab" => 0x09,
            "Enter" => 0x0D,
            "Pause" => 0x13,
            "CapsLock" => 0x14,
            "Escape" => 0x1B,
            "Space" => 0x20,
            "PageUp" => 0x21,
            "PageDown" => 0x22,
            "End" => 0x23,
            "Home" => 0x24,
            "ArrowLeft" => 0x25,
            "ArrowUp" => 0x26,
            "ArrowRight" => 0x27,
            "ArrowDown" => 0x28,
            "PrintScreen" => 0x2C,
            "Insert" => 0x2D,
            "Delete" => 0x2E,
            "ContextMenu" => 0x5D,
            "NumLock" => 0x90,
            "ScrollLock" => 0x91,
            "AudioVolumeMute" => 0xAD,
            "AudioVolumeDown" => 0xAE,
            "AudioVolumeUp" => 0xAF,
            "MediaTrackNext" => 0xB0,
            "MediaTrackPrevious" => 0xB1,
            "MediaStop" => 0xB2,
            "MediaPlayPause" => 0xB3,
            _ => return Vec::new(),
        };
        vec![vk]
    }

    fn watch(app: &AppHandle, shared: &(Mutex<Shared>, Condvar)) {
        let (lock, wake) = shared;
        let mut watcher = Watcher::default();
        loop {
            let next = {
                let mut state = lock.lock().unwrap();
                if watcher.bindings.is_empty() {
                    // Nothing to listen for (no call, or the setting is off): sleep until there is.
                    state = wake.wait_while(state, |s| s.next.is_none()).unwrap();
                } else {
                    state = wake.wait_timeout_while(state, POLL, |s| s.next.is_none()).unwrap().0;
                }
                state.next.take()
            };
            if let Some(bindings) = next {
                watcher = Watcher::new(bindings, is_down);
            }
            for (id, down) in watcher.step(mods(), is_down) {
                trigger(app, &id, down);
            }
        }
    }

    impl Shortcuts {
        pub fn set(&self, app: &AppHandle, list: Vec<Shortcut>) -> Outcome {
            let mut outcome = Outcome::default();
            let mut bindings = Vec::new();
            for s in list {
                match parse(&s.combo).map(|(mods, key)| (mods, virtual_keys(key))) {
                    Some((mods, keys)) if !keys.is_empty() => bindings.push(Binding { id: s.id, mods, keys, held: false, active: false }),
                    _ => outcome.failed.push(s.id),
                }
            }
            let (lock, wake) = &*self.0;
            let mut state = lock.lock().unwrap();
            if !state.started && !bindings.is_empty() {
                state.started = true;
                let (app, shared) = (app.clone(), self.0.clone());
                std::thread::spawn(move || watch(&app, &shared));
            }
            state.next = Some(bindings);
            wake.notify_one();
            outcome
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::sync::Mutex;

    use tauri::AppHandle;
    use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut as Hotkey, ShortcutState};

    use super::{code_name, parse, trigger, Info, Outcome, Shortcut};

    pub const INFO: Option<Info> = Some(Info { mode: "grab", release: true });

    #[derive(Default)]
    pub struct Shortcuts(Mutex<Vec<Hotkey>>);

    fn hotkey(combo: &str) -> Option<Hotkey> {
        let (mods, key) = parse(combo)?;
        let code: Code = code_name(key)?.parse().ok()?;
        let mut m = Modifiers::empty();
        // The page calls Command "Ctrl", so that one shortcut works on every platform.
        m.set(Modifiers::SUPER, mods.ctrl || mods.meta);
        m.set(Modifiers::ALT, mods.alt);
        m.set(Modifiers::SHIFT, mods.shift);
        Some(Hotkey::new(Some(m), code))
    }

    impl Shortcuts {
        pub fn set(&self, app: &AppHandle, list: Vec<Shortcut>) -> Outcome {
            let mut outcome = Outcome::default();
            let mut taken = self.0.lock().unwrap();
            for old in taken.drain(..) {
                let _ = app.global_shortcut().unregister(old);
            }
            for s in list {
                let id = s.id.clone();
                let ok = hotkey(&s.combo).is_some_and(|key| {
                    let set = app.global_shortcut().on_shortcut(key, move |app, _, event| {
                        trigger(app, &id, event.state() == ShortcutState::Pressed);
                    });
                    if set.is_ok() {
                        taken.push(key);
                    }
                    set.is_ok()
                });
                if !ok {
                    outcome.failed.push(s.id);
                }
            }
            outcome
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use tauri::AppHandle;

    use super::{Info, Outcome, Shortcut};

    pub const INFO: Option<Info> = None;

    #[derive(Default)]
    pub struct Shortcuts;

    impl Shortcuts {
        pub fn set(&self, _app: &AppHandle, list: Vec<Shortcut>) -> Outcome {
            Outcome { failed: list.into_iter().map(|s| s.id).collect(), denied: false }
        }
    }
}

pub use platform::Shortcuts;

/// `KeyboardEvent.code` for a `KeyboardEvent.key`, on a US keyboard: what a macOS hotkey is set
/// with. None for a key that has no hotkey.
fn code_name(key: &str) -> Option<String> {
    if f_key(key).is_some_and(|n| n <= 20) {
        return Some(key.to_string());
    }
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_uppercase() {
            return Some(format!("Key{c}"));
        }
        if c.is_ascii_digit() {
            return Some(format!("Digit{c}"));
        }
    }
    let code = match key {
        // Shift gives the character on top; the key is the same.
        "!" => "Digit1",
        "@" => "Digit2",
        "#" => "Digit3",
        "$" => "Digit4",
        "%" => "Digit5",
        "^" => "Digit6",
        "&" => "Digit7",
        "*" => "Digit8",
        "(" => "Digit9",
        ")" => "Digit0",
        "`" | "~" => "Backquote",
        "-" | "_" => "Minus",
        "=" | "+" => "Equal",
        "[" | "{" => "BracketLeft",
        "]" | "}" => "BracketRight",
        "\\" | "|" => "Backslash",
        ";" | ":" => "Semicolon",
        "'" | "\"" => "Quote",
        "," | "<" => "Comma",
        "." | ">" => "Period",
        "/" | "?" => "Slash",
        "Space" | "Enter" | "Tab" | "Backspace" | "Delete" | "Home" | "End" | "PageUp" | "PageDown" | "ArrowUp" | "ArrowDown"
        | "ArrowLeft" | "ArrowRight" | "Escape" => key,
        _ => return None,
    };
    Some(code.to_string())
}

/// What this system can do, or null. Only the main window has shortcuts, as in the Electron shell:
/// a popup runs the whole frontend too, with no call of its own.
#[tauri::command]
pub fn shortcuts_info(window: WebviewWindow) -> Option<Info> {
    platform::INFO.filter(|_| window.label() == MAIN_WINDOW)
}

/// Replace the whole set; an empty one stops listening.
#[tauri::command]
pub fn shortcuts_set(window: WebviewWindow, app: AppHandle, shortcuts: Vec<Shortcut>) -> Result<Outcome, String> {
    if window.label() != MAIN_WINDOW {
        return Err("only the main window has global shortcuts".into());
    }
    Ok(app.state::<Shortcuts>().set(&app, clean(shortcuts)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL_SHIFT: Mods = Mods { ctrl: true, alt: false, shift: true, meta: false };

    fn binding(id: &str, mods: Mods, keys: &[u16]) -> Binding {
        Binding { id: id.into(), mods, keys: keys.to_vec(), held: false, active: false }
    }

    #[test]
    fn combos() {
        assert_eq!(parse("Ctrl+Shift+M"), Some((CTRL_SHIFT, "M")));
        assert_eq!(parse("Ctrl+Shift++"), Some((CTRL_SHIFT, "+")));
        assert_eq!(parse("+"), Some((Mods::default(), "+")));
        assert_eq!(parse("F8"), Some((Mods::default(), "F8")));
        assert_eq!(parse(""), None);
        assert_eq!(f_key("F24"), Some(24));
        assert_eq!(f_key("F25"), None);
        assert_eq!(f_key("F"), None);
        assert_eq!(code_name("M").as_deref(), Some("KeyM"));
        assert_eq!(code_name("!").as_deref(), Some("Digit1"));
        assert_eq!(code_name("F21"), None);
        assert_eq!(code_name("Dead"), None);
    }

    #[test]
    fn a_mute_needs_its_exact_modifiers_and_counts_once() {
        let mut w = Watcher::new(vec![binding("toggleMute", CTRL_SHIFT, &[1])], |_| false);
        assert!(w.step(Mods { shift: false, ..CTRL_SHIFT }, |_| true).is_empty());
        // Adding Shift with the key already down is not a press.
        assert!(w.step(CTRL_SHIFT, |_| true).is_empty());
        assert!(w.step(CTRL_SHIFT, |_| false).is_empty());
        assert_eq!(w.step(CTRL_SHIFT, |_| true), [("toggleMute".to_string(), true)]);
        assert!(w.step(CTRL_SHIFT, |_| true).is_empty());
        assert_eq!(w.step(Mods::default(), |_| false), [("toggleMute".to_string(), false)]);
    }

    #[test]
    fn push_to_talk_works_with_other_modifiers_held() {
        let mut w = Watcher::new(vec![binding(PUSH_TO_TALK, Mods::default(), &[1, 2])], |_| false);
        assert_eq!(w.step(CTRL_SHIFT, |k| k == 2), [(PUSH_TO_TALK.to_string(), true)]);
        assert_eq!(w.step(CTRL_SHIFT, |_| false), [(PUSH_TO_TALK.to_string(), false)]);
    }

    #[test]
    fn a_key_held_from_before_has_to_be_let_go_first() {
        let mut w = Watcher::new(vec![binding(PUSH_TO_TALK, Mods::default(), &[1])], |_| true);
        assert!(w.step(Mods::default(), |_| true).is_empty());
        assert!(w.step(Mods::default(), |_| false).is_empty());
        assert_eq!(w.step(Mods::default(), |_| true).len(), 1);
    }

    #[test]
    fn only_well_formed_shortcuts() {
        let s = |id: &str, combo: &str| Shortcut { id: id.into(), combo: combo.into() };
        let out = clean(vec![s("a", "F8"), s("a", "F9"), s("b", &"x".repeat(65))]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].combo, "F8");
    }
}
