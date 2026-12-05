use super::*;

fn item(id: &str) -> PickerEntry {
    PickerEntry::Item(id.to_owned())
}

fn group() -> PickerEntry {
    PickerEntry::Group {
        group: "recent".into(),
        label: "Recent".into(),
        count: Some(1),
    }
}

#[test]
fn highlight_follows_filtered_order_without_undoing_manual_scroll() {
    let mut viewport = Viewport::default();
    let original = Arc::new(vec![group(), item("a"), item("b"), item("c")]);
    assert_eq!(viewport.reveal(&original, Some("b")), Some(2));
    // A new snapshot with only a different label/action must not yank the reader
    // back to the highlighted item after they scrolled away.
    let refreshed = Arc::new((*original).clone());
    assert_eq!(viewport.reveal(&refreshed, Some("b")), None);
    // A physical key moved the authoritative highlight (the committed value needn't move).
    assert_eq!(viewport.reveal(&refreshed, Some("c")), Some(3));
    let filtered = Arc::new(vec![item("c")]);
    assert_eq!(viewport.reveal(&filtered, Some("c")), Some(0));
    // Retaining the catalogue choice is not evidence that it remains visible.
    let gone = Arc::new(vec![group(), item("a")]);
    assert_eq!(viewport.reveal(&gone, Some("c")), None);
    assert_eq!(viewport.index, None);
    assert_eq!(viewport.reveal(&original, Some("c")), Some(3));
}

#[test]
fn query_caret_respects_utf16_without_splitting_multibyte_text() {
    let query = "é𐐀z";
    let before = |cursor| &query[..cursor_byte(query, cursor)];
    assert_eq!(before(0), "");
    assert_eq!(before(1), "é");
    assert_eq!(before(2), "é");
    assert_eq!(before(3), "é𐐀");
    assert_eq!(before(4), query);
}

#[test]
fn single_click_never_commits_and_double_click_does_not_depend_on_ack_timing() {
    let id = "smoke/beta";
    assert_eq!(
        row_gesture(id, false, 1),
        Some(TreeInput::Select { item: id.into() })
    );
    assert_eq!(row_gesture(id, true, 1), None);
    for highlighted in [false, true] {
        assert_eq!(
            row_gesture(id, highlighted, 2),
            Some(TreeInput::Activate { item: id.into() })
        );
        assert_eq!(row_gesture(id, highlighted, 3), None);
    }
}
