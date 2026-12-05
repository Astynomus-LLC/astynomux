mod kitty;
pub(super) use kitty::{Event, Keyboard};

use astynomux_client::{Input, Key};
use gpui::Keystroke;

pub(super) enum Gesture {
    Input(Input),
    Page(i8),
}

pub(super) fn translate(stroke: &Keystroke) -> Option<Gesture> {
    let mods = stroke.modifiers;
    let key = stroke.key.as_str();
    if mods.platform || mods.function {
        return None;
    }
    // Bound GPUI actions already got first refusal. Leave multi-modifier shell
    // shortcuts alone rather than converting them to unrelated control bytes.
    if mods.control {
        if mods.alt || mods.shift {
            return None;
        }
        let byte = match key.as_bytes() {
            [b'a'..=b'z'] => key.as_bytes()[0] - b'a' + 1,
            [b'@'..=b'_'] => key.as_bytes()[0] & 31,
            b"space" | b"2" => 0,
            b"?" => 127,
            _ => return None,
        };
        let input = match byte {
            3 => Input::Key {
                key: Key::Interrupt,
            },
            27 => Input::Key { key: Key::Escape },
            byte => Input::Bytes { bytes: vec![byte] },
        };
        return Some(Gesture::Input(input));
    }
    if mods.shift && !mods.alt {
        match key {
            "pageup" => return Some(Gesture::Page(1)),
            "pagedown" => return Some(Gesture::Page(-1)),
            _ => {}
        }
    }
    let logical = if mods.alt {
        None
    } else {
        match key {
            "tab" if mods.shift => Some(Key::BackTab),
            "tab" => Some(Key::Tab),
            "enter" => Some(Key::Enter),
            "escape" => Some(Key::Escape),
            "backspace" => Some(Key::Backspace),
            "up" => Some(Key::Up),
            "down" => Some(Key::Down),
            "left" => Some(Key::Left),
            "right" => Some(Key::Right),
            "home" => Some(Key::Home),
            "end" => Some(Key::End),
            "insert" => Some(Key::Insert),
            "delete" => Some(Key::Delete),
            "pageup" => Some(Key::PageUp),
            "pagedown" => Some(Key::PageDown),
            _ => None,
        }
    };
    if let Some(key) = logical {
        return Some(Gesture::Input(Input::Key { key }));
    }
    let text = stroke
        .key_char
        .as_deref()
        .or_else(|| (key == "space" && !mods.alt).then_some(" "))?;
    if text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    Some(Gesture::Input(Input::Text {
        text: text.to_owned(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    fn key(key: &str, text: Option<&str>, mods: Modifiers) -> Option<Gesture> {
        translate(&Keystroke {
            key: key.into(),
            key_char: text.map(str::to_owned),
            modifiers: mods,
        })
    }

    #[test]
    fn sends_layout_text_not_key_label_and_does_not_type_shortcuts() {
        let mut mods = Modifiers::default();
        assert!(
            matches!(key("q", Some("ๆ"), mods), Some(Gesture::Input(Input::Text { text })) if text == "ๆ")
        );
        mods.platform = true;
        assert!(key("w", Some("w"), mods).is_none());
        mods.platform = false;
        mods.control = true;
        assert!(matches!(
            key("c", None, mods),
            Some(Gesture::Input(Input::Key {
                key: Key::Interrupt
            }))
        ));
        assert!(
            matches!(key("d", None, mods), Some(Gesture::Input(Input::Bytes { bytes })) if bytes == [4])
        );
        mods.shift = true;
        assert!(key("t", None, mods).is_none());
    }

    #[test]
    fn delegates_mode_aware_keys_and_distinguishes_paging_from_scrolling() {
        let mut mods = Modifiers::default();
        assert!(matches!(
            key("up", None, mods),
            Some(Gesture::Input(Input::Key { key: Key::Up }))
        ));
        assert!(matches!(
            key("pagedown", None, mods),
            Some(Gesture::Input(Input::Key { key: Key::PageDown }))
        ));
        mods.shift = true;
        assert!(matches!(
            key("tab", Some("\t"), mods),
            Some(Gesture::Input(Input::Key { key: Key::BackTab }))
        ));
        assert!(matches!(
            key("pagedown", None, mods),
            Some(Gesture::Page(-1))
        ));
    }
}
