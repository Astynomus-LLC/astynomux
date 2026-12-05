use super::*;
use Event::{Press, Release, Repeat};

fn keyboard(flags: u8) -> Keyboard {
    let mut keyboard = Keyboard::default();
    keyboard.mode(1, flags);
    keyboard
}

fn stroke(key: &str, text: Option<&str>, modifiers: Modifiers) -> Keystroke {
    Keystroke {
        key: key.into(),
        key_char: text.map(str::to_owned),
        modifiers,
    }
}

fn bytes(gesture: Option<Gesture>) -> Option<Vec<u8>> {
    gesture.map(|g| match g {
        Gesture::Input(Input::Bytes { bytes }) => bytes,
        _ => panic!("expected exact PTY bytes"),
    })
}

fn check(k: &mut Keyboard, s: &Keystroke, event: Event, expected: &[u8]) {
    let actual = bytes(k.key(s, event, false, false, false));
    assert_eq!(actual.as_deref().unwrap_or_default(), expected);
}

#[test]
fn ctrl_and_ctrl_shift_have_distinct_press_repeat_release() {
    let mut k = keyboard(3);
    let ctrl = Modifiers {
        control: true,
        ..Default::default()
    };
    let g = stroke("g", None, ctrl);
    check(&mut k, &g, Press, b"\x1b[103;5u");
    check(&mut k, &g, Release, b"\x1b[103;5:3u");
    let shifted = stroke(
        "g",
        None,
        Modifiers {
            shift: true,
            ..ctrl
        },
    );
    check(&mut k, &shifted, Press, b"\x1b[103;6u");
    check(&mut k, &shifted, Repeat, b"\x1b[103;6:2u");
    check(&mut k, &shifted, Release, b"\x1b[103;6:3u");
    check(&mut k, &shifted, Release, b"");
    // A real key up can have different modifiers (and text) than the down.
    check(&mut k, &shifted, Press, b"\x1b[103;6u");
    check(
        &mut k,
        &stroke("g", Some("g"), Default::default()),
        Release,
        b"\x1b[103;1:3u",
    );
}

#[test]
fn progressive_flags_do_not_capture_plain_text_or_recovery_keys_early() {
    let mut k = keyboard(3);
    for (key, text, expected) in [
        ("q", Some("ๆ"), "ๆ"),
        ("enter", Some("\n"), "\r"),
        ("tab", Some("\t"), "\t"),
        ("backspace", None, "\x7f"),
    ] {
        let s = stroke(key, text, Default::default());
        check(&mut k, &s, Press, expected.as_bytes());
        check(&mut k, &s, Repeat, expected.as_bytes());
        check(&mut k, &s, Release, b"");
    }
    let ctrl_i = stroke(
        "i",
        None,
        Modifiers {
            control: true,
            ..Default::default()
        },
    );
    k.mode(1, 1);
    check(&mut k, &ctrl_i, Press, b"\x1b[105;5u");
    check(&mut k, &ctrl_i, Repeat, b"\x1b[105;5u");
    check(&mut k, &ctrl_i, Release, b"");
    k.mode(1, ALTERNATES);
    check(&mut k, &ctrl_i, Press, b"\t");
    check(
        &mut k,
        &stroke("escape", None, Default::default()),
        Press,
        b"\x1b",
    );
    k.mode(1, DISAMBIGUATE);
    check(
        &mut k,
        &stroke("escape", None, Default::default()),
        Press,
        b"\x1b[27u",
    );
    k.mode(1, 0);
    let ctrl_c = stroke("c", None, ctrl_i.modifiers);
    assert!(matches!(
        k.key(&ctrl_c, Press, false, false, false),
        Some(Gesture::Input(Input::Key {
            key: astynomux_client::Key::Interrupt
        }))
    ));
    check(&mut k, &ctrl_c, Release, b"");
}

#[test]
fn functional_keys_use_their_actual_csi_trailers() {
    let mut k = keyboard(11);
    for (key, press, release) in [
        ("up", "\x1b[A", "\x1b[1;1:3A"),
        ("f3", "\x1b[13~", "\x1b[13;1:3~"),
        ("delete", "\x1b[3~", "\x1b[3;1:3~"),
        ("f13", "\x1b[57376u", "\x1b[57376;1:3u"),
        ("enter", "\x1b[13u", "\x1b[13;1:3u"),
    ] {
        let s = stroke(key, None, Default::default());
        check(&mut k, &s, Press, press.as_bytes());
        check(&mut k, &s, Release, release.as_bytes());
    }
    let s = stroke(
        "pageup",
        None,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    check(&mut k, &s, Press, b"\x1b[5;2~");
    check(&mut k, &s, Release, b"\x1b[5;2:3~");
    k.mode(1, 0);
    assert!(matches!(
        k.key(&s, Press, false, false, false),
        Some(Gesture::Page(1))
    ));
    check(&mut k, &s, Release, b"");
}

#[test]
fn alternate_keys_and_associated_text_are_independent_and_layout_aware() {
    let shifted = Modifiers {
        shift: true,
        ..Default::default()
    };
    let a = stroke("a", Some("A"), shifted);
    let mut k = keyboard(ALL | TEXT);
    check(&mut k, &a, Press, b"\x1b[97;2;65u");
    k.mode(1, ALL | ALTERNATES);
    check(&mut k, &a, Press, b"\x1b[97:65;2u");
    k.mode(1, 31);
    let s = stroke("+", Some("+"), Default::default()); // GPUI folded away Shift
    assert_eq!(
        bytes(k.key(&s, Press, true, false, true)).as_deref(),
        Some(&b"\x1b[61:43;2;43u"[..])
    );
    check(
        &mut k,
        &stroke("=", None, Default::default()),
        Release,
        b"\x1b[61;1:3u",
    );
    let layout = stroke("q", Some("ๆ"), Default::default());
    check(&mut k, &layout, Press, b"\x1b[3654::113;;3654u");
    check(
        &mut k,
        &stroke("q", None, Default::default()),
        Release,
        b"\x1b[3654::113;1:3u",
    );
    check(
        &mut k,
        &stroke("a", Some("a\u{301}"), Default::default()),
        Press,
        b"\x1b[97;;97:769u",
    );
}

#[test]
fn fresh_focus_and_attachment_never_inherit_another_press() {
    let mut k = keyboard(31);
    let s = stroke("x", Some("x"), Default::default());
    check(&mut k, &s, Press, b"\x1b[120;;120u");
    k.focus(Default::default());
    check(&mut k, &s, Release, b"");
    check(&mut k, &s, Repeat, b"");
    check(&mut k, &s, Press, b"\x1b[120;;120u");
    k.mode(2, 31);
    check(&mut k, &s, Release, b"");
    check(&mut k, &s, Press, b"\x1b[120;;120u");
    k.mode(2, 3);
    check(&mut k, &s, Release, b"");
}

#[test]
fn modifier_edges_use_post_event_mask_and_skip_unmatched_release() {
    let mut k = keyboard(ALL | EVENTS);
    let ctrl = Modifiers {
        control: true,
        ..Default::default()
    };
    let send = |k: &mut Keyboard, m, caps| bytes(k.modifiers(m, caps).map(Gesture::Input));
    k.focus(ctrl);
    assert_eq!(send(&mut k, Default::default(), false), None);
    assert_eq!(
        send(&mut k, ctrl, true).as_deref(),
        Some(&b"\x1b[57442;69u"[..])
    );
    assert_eq!(send(&mut k, ctrl, true), None);
    assert_eq!(
        send(&mut k, Default::default(), true).as_deref(),
        Some(&b"\x1b[57442;65:3u"[..])
    );
    k.mode(1, EVENTS);
    assert_eq!(send(&mut k, ctrl, false), None);
}

#[test]
fn event_only_keeps_legacy_press_and_reports_a_nontext_repeat() {
    let mut k = keyboard(EVENTS);
    let s = stroke(
        "g",
        None,
        Modifiers {
            control: true,
            ..Default::default()
        },
    );
    check(&mut k, &s, Press, b"\x07");
    check(&mut k, &s, Repeat, b"\x1b[103;5:2u");
    check(&mut k, &s, Release, b"\x1b[103;5:3u");
}

#[test]
fn alt_shortcut_is_not_associated_text_but_option_layout_text_is() {
    let mut k = keyboard(ALL | TEXT);
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    check(&mut k, &stroke("a", Some("a"), alt), Press, b"\x1b[97;3u");
    check(&mut k, &stroke("a", None, alt), Release, b"");
    check(
        &mut k,
        &stroke("a", Some("å"), alt),
        Press,
        b"\x1b[97;3;229u",
    );
    k.mode(1, DISAMBIGUATE);
    check(&mut k, &stroke("[", Some("["), alt), Press, b"\x1b[91;3u");
}
