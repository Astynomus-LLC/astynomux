use std::ops::Range;

use astynomux_client::surface::{EditorState, Span, SpanStyle, UiNode};
use gpui::{
    AnyElement, Bounds, FontStyle, FontWeight, HighlightStyle, Hsla, StyledText, UnderlineStyle,
    canvas, combine_highlights, div, fill, prelude::*, rgb, size,
};

use super::layout::tone;
use crate::chrome::{Chrome, FAMILY, HAIR, LINE, XS};

/// A split surrogate is not a byte boundary. Never index a Rust string with a
/// producer's JavaScript offset, even if the offset happens to fit in usize.
fn byte_at(text: &str, units: usize) -> Option<usize> {
    let mut left = units;
    for (i, c) in text.char_indices() {
        if left == 0 {
            return Some(i);
        }
        left = left.checked_sub(c.len_utf16())?;
    }
    (left == 0).then_some(text.len())
}

fn ink(s: &str, palette: Chrome) -> Option<u32> {
    s.strip_prefix('#')
        .filter(|hex| hex.len() == 6)
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .or_else(|| tone(s, palette))
}

fn format(style: &str, palette: Chrome) -> HighlightStyle {
    let mut h = HighlightStyle::default();
    for token in style.split_whitespace() {
        match token {
            "bold" | "strong" | "heading" => h.font_weight = Some(FontWeight::BOLD),
            "italic" | "em" => h.font_style = Some(FontStyle::Italic),
            "underline" | "link" => {
                h.underline = Some(UnderlineStyle {
                    thickness: HAIR,
                    ..Default::default()
                })
            }
            _ => {
                if let Some(c) = ink(token, palette) {
                    h.color = Some(rgb(c).into());
                }
            }
        }
    }
    h
}

fn highlight(s: &SpanStyle, palette: Chrome) -> HighlightStyle {
    let mut h = format(s.style.as_deref().unwrap_or_default(), palette);
    if let Some(c) = s.color.as_deref().and_then(|s| ink(s, palette)) {
        h.color = Some(rgb(c).into());
    }
    if s.link.is_some() {
        h.underline = Some(UnderlineStyle {
            thickness: HAIR,
            ..Default::default()
        });
    }
    h
}

// The wire's `icon` spans can contain a private code point from omp's icon
// font, not a Unicode symbol. We don't ship that font. Leave a blank instead
// of asking a platform fallback to paint tofu or an unrelated private glyph.
fn append_span(out: &mut String, span: &Span) {
    if span
        .format
        .style
        .as_deref()
        .is_some_and(|s| s.split_whitespace().any(|t| t == "icon"))
    {
        for c in span.text.chars() {
            if matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}')
            {
                // Marks later in the line still address the original UTF-16 offsets.
                out.extend(std::iter::repeat_n(' ', c.len_utf16()));
            } else {
                out.push(c);
            }
        }
    } else {
        out.push_str(&span.text);
    }
}

pub(super) fn rich(
    palette: Chrome,
    plain: Option<&str>,
    spans: Option<&[Span]>,
    marks: Option<&[Span]>,
) -> Option<AnyElement> {
    let spans = spans.unwrap_or_default();
    let marks = marks.unwrap_or_default();
    if spans.is_empty() && marks.is_empty() {
        return plain
            .filter(|p| !p.is_empty())
            .map(|s| s.to_owned().into_any_element());
    }
    let mut source = String::with_capacity(plain.map_or(0, str::len));
    let mut runs = Vec::new();
    for span in spans {
        let start = source.len();
        append_span(&mut source, span);
        let h = highlight(&span.format, palette);
        if h != HighlightStyle::default() {
            runs.push((start..source.len(), h));
        }
    }
    if source.is_empty() {
        source.push_str(plain.unwrap_or_default());
    }
    if source.is_empty() {
        return None;
    }
    if !marks.is_empty() {
        let marked = marks.iter().filter_map(|s| {
            let a = byte_at(&source, s.format.from?)?;
            let b = byte_at(&source, s.format.to?)?;
            Some((a..b, highlight(&s.format, palette)))
        });
        runs = combine_highlights(runs, marked).collect();
    }
    let text = StyledText::new(source).with_highlights(runs);
    let mono = !spans.is_empty()
        && spans.iter().all(|s| {
            s.format
                .style
                .as_deref()
                .is_some_and(|s| s.split_whitespace().any(|t| t == "mono" || t == "code"))
        });
    Some(if mono {
        div().font_family(FAMILY).child(text).into_any_element()
    } else {
        text.into_any_element()
    })
}

fn selection(source: &str, e: &EditorState) -> (Option<usize>, Option<Range<usize>>) {
    let head = e.cursor.and_then(|n| byte_at(source, n));
    let selection = head
        .zip(e.anchor.and_then(|n| byte_at(source, n)))
        .filter(|(a, b)| a != b)
        .map(|(a, b)| a.min(b)..a.max(b));
    (head, selection)
}

pub(super) fn editor(palette: Chrome, node: &UiNode, e: &EditorState, focused: bool) -> AnyElement {
    let source = node.content.text.as_deref().unwrap_or_default();
    let (cursor, selection) = selection(source, e);
    let ghost = e.ghost.as_deref().unwrap_or_default();
    let mut value = source.to_owned();
    if !ghost.is_empty() {
        value.push_str(ghost);
    }
    if value.is_empty() {
        value.push_str(e.placeholder.as_deref().unwrap_or_default());
    }
    let mut accents = Vec::new();
    if source.len() < value.len() {
        accents.push((
            source.len()..value.len(),
            HighlightStyle {
                color: Some(rgb(palette.muted).into()),
                ..Default::default()
            },
        ));
    }
    if let Some(range) = selection {
        accents.push((
            range,
            HighlightStyle {
                background_color: Some(Hsla::from(rgb(palette.focus)).opacity(0.36)),
                ..Default::default()
            },
        ));
    }
    let decorations = e
        .decorations
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|d| {
            Some((
                byte_at(source, d.from)?..byte_at(source, d.to)?,
                format(&d.style, palette),
            ))
        });
    // Give the empty, focused field a real line for TextLayout to locate the caret on.
    if value.is_empty() {
        value.push('\u{200b}');
    }
    let text = StyledText::new(value).with_highlights(combine_highlights(decorations, accents));
    let layout = text.layout().clone();
    let mut field = div().relative().min_w_0().flex_1().min_h(LINE).child(text);
    if let Some(head) = cursor.filter(|_| focused) {
        field = field.child(
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    if let Some(pos) = layout.position_for_index(head) {
                        window.paint_quad(fill(
                            Bounds::new(pos, size(HAIR, layout.line_height())),
                            rgb(palette.attention),
                        ));
                    }
                },
            )
            .absolute()
            .inset_0(),
        );
    }
    let mut line = div().id(("editor-line", node.id)).min_w_0().flex().gap(XS);
    if let Some(prompt) = e.prompt.as_ref().filter(|s| !s.is_empty()) {
        line = line.child(div().text_color(rgb(palette.muted)).child(prompt.clone()));
    }
    if let Some(n) = e.max_lines.filter(|&n| n > 0) {
        line = line.max_h(LINE * n as f32).overflow_y_scroll();
    }
    line.child(field).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_font_fallback_preserves_text_and_following_mark_offsets() {
        let mut span = Span {
            text: "界\u{f12b7}🐱\u{e001}".into(),
            format: SpanStyle {
                style: Some("dim icon".into()),
                ..Default::default()
            },
        };
        let mut display = String::new();
        append_span(&mut display, &span);
        assert_eq!(display, "界  🐱 ");
        assert!(display[byte_at(&display, 3).unwrap()..].starts_with('🐱'));
        display.clear();
        span.format.style = None;
        append_span(&mut display, &span);
        assert_eq!(display, span.text);
    }

    #[test]
    fn semantic_span_colors_follow_appearance_but_explicit_ink_survives_it() {
        let explicit = format!("#{:06x}", Chrome::DARK.accent);
        for palette in [Chrome::LIGHT, Chrome::DARK] {
            assert_eq!(ink("warning", palette), Some(palette.attention));
            assert_eq!(ink(&explicit, palette), Some(Chrome::DARK.accent));
        }
    }

    #[test]
    fn a_reversed_selection_after_a_surrogate_pair_paints_the_named_scalars() {
        let text = "🌲é\n界";
        let editor = EditorState {
            cursor: Some(2),
            anchor: Some(5),
            ..Default::default()
        };
        let (head, range) = selection(text, &editor);
        assert_eq!(&text[..head.unwrap()], "🌲");
        assert_eq!(&text[range.unwrap()], "é\n界");
        assert_eq!(byte_at(text, 1), None);
        assert_eq!(byte_at(text, 6), None);
    }
}
