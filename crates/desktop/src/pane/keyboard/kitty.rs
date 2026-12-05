//! Kitty keyboard protocol (https://sw.kovidgoyal.net/kitty/keyboard-protocol/).
use std::io::Write;

use gpui::{Keystroke, Modifiers};

use super::{Gesture, Input, translate};

const DISAMBIGUATE: u8 = 1;
const EVENTS: u8 = 2;
const ALTERNATES: u8 = 4;
const ALL: u8 = 8;
const TEXT: u8 = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::pane) enum Event {
    Press,
    Repeat,
    Release,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Code(u32, u8);

impl Code {
    fn unicode(n: u32) -> Self {
        Self(n, b'u')
    }
}

fn functional(name: &str) -> Option<Code> {
    let (n, trailer) = match name {
        "up" => (1, b'A'),
        "down" => (1, b'B'),
        "right" => (1, b'C'),
        "left" => (1, b'D'),
        "home" => (1, b'H'),
        "end" => (1, b'F'),
        "begin" => (1, b'E'),
        "insert" => (2, b'~'),
        "delete" => (3, b'~'),
        "pageup" => (5, b'~'),
        "pagedown" => (6, b'~'),
        "escape" => (27, b'u'),
        "tab" => (9, b'u'),
        "enter" => (13, b'u'),
        "backspace" => (127, b'u'),
        "caps_lock" => (57358, b'u'),
        "scroll_lock" => (57359, b'u'),
        "num_lock" => (57360, b'u'),
        "print" => (57361, b'u'),
        "pause" => (57362, b'u'),
        "menu" => (57363, b'u'),
        // GPUI's XKB adapter drops the KP_ prefix. Only distinguish the names
        // that remain distinct from the corresponding ordinary key.
        "decimal" => (57409, b'u'),
        "divide" => (57410, b'u'),
        "multiply" => (57411, b'u'),
        "subtract" => (57412, b'u'),
        "add" => (57413, b'u'),
        "equal" => (57415, b'u'),
        "separator" => (57416, b'u'),
        "xf86audioplay" => (57428, b'u'),
        "xf86audiopause" => (57429, b'u'),
        "xf86audiostop" => (57432, b'u'),
        "xf86audioforward" => (57433, b'u'),
        "xf86audiorewind" => (57434, b'u'),
        "xf86audionext" => (57435, b'u'),
        "xf86audioprev" => (57436, b'u'),
        "xf86audiorecord" => (57437, b'u'),
        "xf86audiolowervolume" => (57438, b'u'),
        "xf86audioraisevolume" => (57439, b'u'),
        "xf86audiomute" => (57440, b'u'),
        _ => match name.strip_prefix('f')?.parse::<u32>().ok()? {
            1 => (1, b'P'),
            2 => (1, b'Q'),
            3 => (13, b'~'),
            4 => (1, b'S'),
            5 => (15, b'~'),
            n @ 6..=10 => (n + 11, b'~'),
            n @ 11..=12 => (n + 12, b'~'),
            n @ 13..=35 => (n + 57363, b'u'),
            _ => return None,
        },
    };
    Some(Code(n, trailer))
}

fn mask(m: Modifiers, caps: bool) -> u8 {
    m.shift as u8
        | (m.alt as u8) << 1
        | (m.control as u8) << 2
        | (m.platform as u8) << 3
        | (caps as u8) << 6
}

fn scalar(s: &str) -> Option<char> {
    let mut chars = s.chars();
    let first = chars.next()?;
    (chars.next().is_none() && !first.is_control()).then_some(first)
}

#[derive(Clone, Copy)]
struct Key {
    id: Code, // stable GPUI label for matching releases, not layout text
    code: Code,
    shifted: Option<char>,
    base: Option<char>,
    functional: bool,
}

impl Key {
    fn from(stroke: &Keystroke, text: Option<&str>, shifted: bool, us: bool) -> Option<Self> {
        if let Some(code) = functional(&stroke.key) {
            return Some(Self {
                id: code,
                code,
                shifted: None,
                base: None,
                functional: true,
            });
        }
        let mut label = if stroke.key == "space" {
            Some(' ')
        } else {
            scalar(&stroke.key)
        };
        let mut alternate = None;
        // GPUI 0.2.2 mac/events.rs::parse_keystroke, linux/platform.rs::from_xkb
        // and windows/keyboard.rs::get_keystroke_key fold Shift into punctuation.
        // Only reverse that transformation when the layout is known.
        if shifted
            && us
            && let Some(c) = label
            && c.is_ascii()
        {
            let shifted_symbols = b"~!@#$%^&*()_+{}|:\"<>?";
            let unshifted_symbols = b"`1234567890-=[]\\;',./";
            if let Some(pos) = shifted_symbols.iter().position(|&b| b == c as u8) {
                alternate = Some(c);
                label = Some(unshifted_symbols[pos] as char);
            }
        }
        let label = label.map(|c| {
            let mut lower = c.to_lowercase();
            let first = lower.next().unwrap_or(c);
            if lower.next().is_none() { first } else { c }
        });
        if label.is_none() && text.is_none() {
            return None;
        }
        let mut primary = label;
        let mut base = None;
        let typed = text.and_then(scalar);
        if !stroke.modifiers.alt && !stroke.modifiers.control && !stroke.modifiers.platform {
            // GPUI uses an ASCII-equivalent key with layout text on non-Latin layouts.
            if let (Some(c), Some(l)) = (typed, label)
                && !c.is_ascii()
                && l.is_ascii()
            {
                primary = Some(c.to_lowercase().next().unwrap_or(c));
                base = Some(l);
            }
            if shifted && typed != primary {
                alternate = typed.or(alternate);
            }
        }
        if shifted
            && alternate.is_none()
            && let Some(c) = primary
            && c.is_ascii_lowercase()
        {
            alternate = Some(c.to_ascii_uppercase());
        }
        Some(Self {
            id: Code::unicode(label.map_or(0, u32::from)),
            code: Code::unicode(primary.map_or(0, u32::from)),
            shifted: alternate,
            base,
            functional: false,
        })
    }

    fn csi(self, mods: u8, event: Event, flags: u8, text: Option<&str>, out: &mut Vec<u8>) {
        let action = flags & EVENTS != 0 && event != Event::Press;
        let embed = text.filter(|_| flags & (TEXT | ALL) == TEXT | ALL && event != Event::Release);
        out.extend_from_slice(b"\x1b[");
        if self.code.0 != 1 || self.code.1 == b'u' || mods != 0 || action || embed.is_some() {
            write!(out, "{}", self.code.0).unwrap();
        }
        if flags & ALTERNATES != 0 {
            let shifted = self.shifted.filter(|_| mods & 1 != 0);
            if shifted.is_some() || self.base.is_some() {
                out.push(b':');
            }
            if let Some(c) = shifted {
                write!(out, "{}", c as u32).unwrap();
            }
            if let Some(c) = self.base {
                write!(out, ":{}", c as u32).unwrap();
            }
        }
        if mods != 0 || action || embed.is_some() {
            out.push(b';');
        }
        if mods != 0 || action {
            write!(out, "{}", mods + 1).unwrap();
        }
        if action {
            out.extend_from_slice(if event == Event::Repeat { b":2" } else { b":3" });
        }
        if let Some(text) = embed {
            for (i, c) in text.chars().enumerate() {
                out.push(if i == 0 { b';' } else { b':' });
                write!(out, "{}", c as u32).unwrap();
            }
        }
        out.push(self.code.1);
    }

    /// Emit one down event, returning whether this key can also report an up.
    fn down(
        mut self,
        name: &str,
        text: Option<&str>,
        mods: u8,
        flags: u8,
        event: Event,
        out: &mut Vec<u8>,
    ) -> bool {
        let legacy = flags & (DISAMBIGUATE | ALL) == 0;
        let report_action = event == Event::Repeat && flags & EVENTS != 0;
        let held = mods & 15;
        let shift = held & 1 != 0;
        let alt = held & 2 != 0;
        let ctrl = held & 4 != 0;
        let super_key = held & 8 != 0;
        // XKB and Win32 can attach the ordinary glyph to an Alt shortcut;
        // Option/AltGr can instead have produced real, different layout text.
        let keypad = matches!(self.code, Code(57409..=57416, b'u'));
        let glyph = if shift { self.shifted } else { None }.or_else(|| char::from_u32(self.code.0));
        let associated = text.filter(|t| {
            (!self.functional || keypad)
                && !ctrl
                && !super_key
                && (!alt || scalar(t).is_none_or(|c| Some(c) != glyph))
        });
        if flags & ALL == 0 {
            if let Some(text) = associated {
                out.extend_from_slice(text.as_bytes());
                return false;
            }
            if held == 0
                && (matches!(self.code, Code(9 | 13 | 127, b'u'))
                    || legacy && self.code == Code::unicode(27))
            {
                out.push(self.code.0 as u8);
                return false;
            }
        }
        if legacy && !report_action && !super_key {
            if self.functional && flags & EVENTS == 0 {
                if matches!(self.code, Code(9 | 13 | 27 | 127, b'u')) {
                    if alt {
                        out.push(27);
                    }
                    if self.code.0 == 9 && shift {
                        out.extend_from_slice(b"\x1b[Z");
                    } else {
                        out.push(if self.code.0 == 127 && ctrl {
                            8
                        } else {
                            self.code.0 as u8
                        });
                    }
                    return false;
                }
                if held == 0 && matches!(name, "f1" | "f2" | "f3" | "f4") {
                    out.extend_from_slice(b"\x1bO");
                    out.push(b'P' + name.as_bytes()[1] - b'1');
                    return true;
                }
                if name == "menu" {
                    self.code = Code(29, b'~');
                }
            }
            if !self.functional && (32..127).contains(&self.code.0) && !(ctrl && shift) {
                if alt {
                    out.push(27);
                }
                let b = self.code.0 as u8;
                if ctrl {
                    out.push(control(b));
                } else if let Some(t) = text {
                    out.extend_from_slice(t.as_bytes());
                } else {
                    out.push(if shift { b.to_ascii_uppercase() } else { b });
                }
                return true;
            }
        }
        self.csi(mods, event, flags, associated, out);
        flags & ALL != 0 || !matches!(self.code, Code(9 | 13 | 127, b'u'))
    }
}

fn control(b: u8) -> u8 {
    match b {
        b'a'..=b'z' | b'@'..=b'_' => b & 31,
        b' ' | b'2' => 0,
        b'3'..=b'7' => b - b'3' + 27,
        b'/' => 31,
        b'8' | b'?' => 127,
        b'~' => 30,
        _ => b,
    }
}

struct Held {
    key: Key,
    reports_release: bool,
}

#[derive(Default)]
pub(in crate::pane) struct Keyboard {
    mode: (u64, u8),
    held: Vec<Held>,
    modifier_state: u8,
    sent_modifiers: u8,
}

impl Keyboard {
    pub(in crate::pane) fn focus(&mut self, modifiers: Modifiers) {
        self.held.clear();
        self.sent_modifiers = 0;
        self.modifier_state = mask(modifiers, false);
    }

    pub(in crate::pane) fn mode(&mut self, generation: u64, flags: u8) {
        if self.mode != (generation, flags) {
            self.held.clear();
            self.sent_modifiers = 0;
            self.mode = (generation, flags);
        }
    }

    pub(in crate::pane) fn modifiers(&mut self, modifiers: Modifiers, caps: bool) -> Option<Input> {
        let now = mask(modifiers, false);
        let changed = now ^ std::mem::replace(&mut self.modifier_state, now);
        let flags = self.mode.1;
        if flags & ALL == 0 || changed == 0 {
            return None;
        }
        let mut bytes = Vec::new();
        // GPUI exposes aggregate transitions, never left/right. Represent an
        // aggregate modifier by the left-hand code; don't invent physical edges
        // for caps lock (only its latched state is exposed).
        for (bit, code) in [(1, 57441), (2, 57443), (4, 57442), (8, 57444)] {
            if changed & bit == 0 {
                continue;
            }
            let event = if now & bit != 0 {
                self.sent_modifiers |= bit;
                Event::Press
            } else {
                let reported = self.sent_modifiers & bit != 0;
                self.sent_modifiers &= !bit;
                if flags & EVENTS == 0 || !reported {
                    continue;
                }
                Event::Release
            };
            let code = Code::unicode(code);
            Key {
                code,
                id: code,
                base: None,
                shifted: None,
                functional: true,
            }
            .csi(mask(modifiers, caps), event, flags, None, &mut bytes);
        }
        (!bytes.is_empty()).then_some(Input::Bytes { bytes })
    }

    pub(in crate::pane) fn key(
        &mut self,
        stroke: &Keystroke,
        mut event: Event,
        physical_shift: bool,
        caps: bool,
        us: bool,
    ) -> Option<Gesture> {
        let flags = self.mode.1;
        if flags == 0 {
            return if event == Event::Release {
                None
            } else {
                translate(stroke)
            };
        }
        let mut m = stroke.modifiers;
        if m.function {
            return None;
        }
        m.shift |= physical_shift;
        let text = stroke
            .key_char
            .as_deref()
            .or_else(|| (stroke.key == "space").then_some(" "))
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control));
        let key = Key::from(stroke, text, m.shift, us)?;
        if flags & ALL == 0 && matches!(key.code, Code(57358..=57360, b'u')) {
            return None;
        }
        let found = self.held.iter().position(|h| h.key.id == key.id);
        let mods = mask(m, caps);
        let mut bytes = Vec::new();
        if event == Event::Release {
            let mut held = self.held.swap_remove(found?);
            if flags & EVENTS == 0 || !held.reports_release {
                return None;
            }
            // GPUI recomputes the release using the current layout/modifiers;
            // keep the pressed identity, but Shift may only now have been added.
            if held.key.code == key.code && key.shifted.is_some() {
                held.key.shifted = key.shifted;
            }
            held.key.csi(mods, event, flags, None, &mut bytes);
        } else {
            // GPUI's X11 client filters synthetic KeyRelease but always sets
            // is_held=false; an already-down label is a repeat there.
            if cfg!(target_os = "linux") && found.is_some() {
                event = Event::Repeat;
            }
            if event == Event::Repeat && found.is_none() {
                return None;
            }
            let reports_release = key.down(&stroke.key, text, mods, flags, event, &mut bytes);
            if let Some(index) = found {
                if event == Event::Press {
                    self.held[index] = Held {
                        key,
                        reports_release,
                    };
                }
            } else if key.id != Code::unicode(0) {
                self.held.push(Held {
                    key,
                    reports_release,
                });
            }
        }
        Some(Gesture::Input(Input::Bytes { bytes }))
    }
}

#[cfg(test)]
mod tests;
