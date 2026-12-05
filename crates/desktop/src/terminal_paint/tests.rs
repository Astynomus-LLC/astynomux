use super::*;
use astynomux_client::{Marks, Run};

fn span(start: u16, end: u16, flags: u16) -> Run {
    Run {
        start,
        end,
        style: Style {
            flags,
            ..Style::default()
        },
    }
}

#[test]
fn physical_slots_not_unicode_width_place_clusters_and_cursor() {
    let row = Row {
        // Non-space bases in spacers must never produce a glyph.
        chars: "界!x🡒?".into(),
        marks: vec![
            Marks {
                col: 0,
                text: "\u{301}".into(),
            },
            Marks {
                col: 2,
                text: "\u{308}".into(),
            },
            Marks {
                col: 7,
                text: "\u{301}".into(),
            },
        ],
        styles: vec![span(0, 1, WIDE), span(1, 2, SPACER), span(4, 5, MARGIN)],
        wrapped: true,
        ..Row::default()
    };
    let mut seen = Vec::new();
    glyphs(&row, 8, |g| {
        seen.push((g.col, g.width, g.base, g.marks.to_owned()))
    });
    assert_eq!(
        seen,
        [
            (0, 2, '界', "́".into()),
            (2, 1, 'x', "̈".into()),
            (3, 1, '🡒', "".into()),
            (7, 1, ' ', "́".into())
        ]
    );
    assert_eq!(cursor_span(&row, 1, 8), (0, 2));
    assert_eq!(cursor_span(&row, 4, 8), (4, 1));
    glyphs(&row, 1, |_| panic!("wide head without its second column"));
}

#[test]
fn controls_are_inert_and_hidden_cells_do_not_shift_neighbors() {
    let row = Row {
        chars: "\t\u{9b}zw".into(),
        styles: vec![span(2, 3, HIDDEN)],
        ..Row::default()
    };
    let mut seen = Vec::new();
    glyphs(&row, 12, |g| seen.push((g.col, g.base)));
    assert_eq!(seen, [(1, '\u{fffd}'), (3, 'w')]);
}

#[test]
fn patterned_underline_keeps_phase_and_clips_partial_dashes() {
    let mut pieces = Vec::new();
    strokes(px(2.), px(8.), px(4.), px(3.), |left, width| {
        pieces.push((left, width))
    });
    assert_eq!(pieces, [(px(2.), px(2.)), (px(7.), px(3.))]);
    assert_eq!(style::underline(STRIKE | 4096), Some(Underline::Curl));
    assert_eq!(style::underline(STRIKE | 2048), Some(Underline::Double));
    assert_eq!(style::underline(STRIKE), None);
}

#[test]
fn tool_frame_rules_meet_across_fractional_cells_without_covering_the_label() {
    let cell = size(px(8.5), px(18.5));
    for scale in [1., 1.25, 2.] {
        let rules = |c, col, row| {
            box_drawing::Rule::for_char(c).unwrap().strokes(
                Bounds::new(point(cell.width * col, cell.height * row), cell),
                crate::chrome::HAIR,
                scale,
            )
        };
        let [Some(corner_x), Some(corner_y)] = rules('┌', 0., 0.) else {
            panic!("corner")
        };
        let [Some(top), None] = rules('─', 1., 0.) else {
            panic!("top edge")
        };
        let [None, Some(side)] = rules('│', 0., 1.) else {
            panic!("side edge")
        };
        assert_eq!(corner_x.right(), top.left());
        assert_eq!(corner_x.top(), top.top());
        assert_eq!(corner_y.bottom(), side.top());
        assert_eq!(corner_y.left(), side.left());
        assert!(box_drawing::Rule::for_char('O').is_none());
    }
}
