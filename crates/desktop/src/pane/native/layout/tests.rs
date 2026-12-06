use super::*;
use astynomux_client::surface::{Presentation, UiTree};
use gpui::{Bounds, StyledText, TestAppContext, TextLayout, VisualTestContext, size};

use crate::chrome::{BODY, ICON};

fn node(id: u64, kind: UiKind) -> UiNode {
    UiNode {
        id,
        kind,
        children: vec![],
        content: Presentation::default(),
        settled: false,
    }
}

// Inspect the glyph locations used by paint, not just the surrounding flex boxes.
fn label(s: &'static str) -> (StyledText, TextLayout) {
    let text = StyledText::new(s);
    let layout = text.layout().clone();
    (text, layout)
}

fn ink(layout: &TextLayout, expected: &str) -> Bounds<Pixels> {
    assert_eq!(layout.wrapped_text(), expected);
    let start = layout.position_for_index(0).unwrap();
    let end = layout.position_for_index(expected.len()).unwrap();
    assert_eq!(start.y, end.y, "stacked label {expected}");
    assert!(
        end.x <= layout.bounds().right() + px(1.),
        "{expected} extends past its box: {end:?} vs {:?}",
        layout.bounds()
    );
    Bounds::new(start, size(end.x - start.x, layout.line_height()))
}

fn draw(cx: &mut VisualTestContext, width: f32, scene: impl IntoElement) {
    cx.draw(Default::default(), size(px(width), px(500.)), |_, _| {
        div()
            .w(px(width))
            .text_size(BODY)
            .line_height(LINE)
            .child(scene)
    });
}

#[gpui::test]
fn usage_columns_use_painted_widths_and_reflow_as_columns(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let labels = ["Tightest quota", "Past year", "Last 30 days", "Busiest day"];
    for width in [640., 180.] {
        let mut parent = node(1, UiKind::Row);
        parent.content.layout = Some(Box::new(Layout {
            wrap: Some(Wrap::Enabled(true)),
            ..Default::default()
        }));
        let mut stats = frame(&parent, Region::Layer, Chrome::LIGHT);
        let mut probes = Vec::new();
        for (i, (&heading, value)) in labels
            .iter()
            .zip(["reset 57%", "$0.00", "32 requests", "Fri 4 Dec · 1 request"])
            .enumerate()
        {
            let mut column = frame(
                &node(10 + i as u64, UiKind::Column),
                Region::Layer,
                Chrome::LIGHT,
            );
            for s in [heading, value] {
                let mut n = node(100 + probes.len() as u64, UiKind::Text);
                n.content.role = Some("omp.usage.stat.label".into());
                n.content.layout = Some(Box::new(Layout {
                    truncate: Some("end".into()),
                    ..Default::default()
                }));
                let (text, layout) = label(s);
                column = column.child(frame(&n, Region::Layer, Chrome::LIGHT).child(text));
                probes.push((s, layout));
            }
            stats = stats.child(column);
        }
        draw(cx, width, stats);
        let mut prev: Option<Bounds<Pixels>> = None;
        for pair in probes.chunks_exact(2) {
            let head = ink(&pair[0].1, pair[0].0);
            let sub = ink(&pair[1].1, pair[1].0);
            assert_eq!(head.left(), sub.left());
            assert!(head.bottom() <= sub.top());
            let column = head.union(&sub);
            assert!(column.right() <= px(width));
            if let Some(previous) = prev {
                if width == 640. {
                    assert_eq!(head.top(), previous.top());
                }
                assert!(previous.right() <= head.left() || previous.bottom() <= head.top());
            }
            prev = Some(column);
        }
    }
}

#[gpui::test]
fn actions_and_composer_keep_inline_glyph_runs_intact(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    for (kind, s) in [
        (UiKind::Button, "copy"),
        (UiKind::Text, "10:21 AM"),
        (UiKind::Text, "high · 模型 🐱"),
    ] {
        let (text, layout) = label(s);
        let (status, status_layout) = label("reset 57%");
        let label_box = frame(&node(4, kind), Region::Dock, Chrome::LIGHT).child(text);
        let row = frame(&node(1, UiKind::Row), Region::Dock, Chrome::LIGHT)
            .child(
                frame(&node(2, UiKind::Icon), Region::Dock, Chrome::LIGHT).child(div().size(ICON)),
            )
            .child(label_box)
            .child(frame(&node(5, UiKind::Text), Region::Dock, Chrome::LIGHT).child(status));
        draw(cx, 114., row);
        let a = ink(&layout, s);
        let b = ink(&status_layout, "reset 57%");
        assert!(a.right() <= px(114.) && b.right() <= px(114.));
        assert!(a.right() <= b.left() || a.bottom() <= b.top());
    }
}

#[gpui::test]
fn composer_tip_wraps_inside_the_remaining_row_width(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let mut row = node(1, UiKind::Row);
    row.children = vec![2, 3];
    let mut tip = node(3, UiKind::Text);
    tip.content.layout = Some(Box::new(Layout {
        wrap: Some(Wrap::Mode("word".into())),
        ..Default::default()
    }));
    let tree = UiTree {
        id: 1,
        root: 1,
        mode: "inline".into(),
        title: None,
        role: None,
        focus: None,
        suspended: false,
        nodes: [row, node(2, UiKind::Icon), tip]
            .into_iter()
            .map(|n| (n.id, Arc::new(n)))
            .collect(),
    };
    let row = &tree.nodes[&1];
    let s = "A longer tip beside an icon should wrap and keep its final word visible.";
    let (text, probe) = label(s);
    let content = flow(frame(row, Region::Main, Chrome::LIGHT), row, None, &tree)
        .child(frame(&tree.nodes[&2], Region::Main, Chrome::LIGHT).child(div().size(ICON)))
        .child(frame(&tree.nodes[&3], Region::Main, Chrome::LIGHT).child(text));
    draw(cx, 200., content);
    let first = probe.position_for_index(0).unwrap();
    let last = probe.position_for_index(s.len()).unwrap();
    assert!(first.x >= ICON && first.y == px(0.));
    assert!(last.y > first.y && last.x <= px(200.));
    assert!(probe.bounds().right() <= px(200.));
}

#[gpui::test]
fn character_extent_uses_the_nodes_inherited_font(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let mut n = node(1, UiKind::Text);
    n.content.layout = Some(Box::new(Layout {
        min_width: Some(Extent::Named("10ch".into())),
        ..Default::default()
    }));
    let tree = UiTree {
        id: 1,
        root: 1,
        nodes: [(1, Arc::new(n))].into(),
        title: None,
        role: None,
        mode: "inline".into(),
        focus: None,
        suspended: false,
    };
    let n = &tree.nodes[&1];
    let (digit, probe) = label("0");
    let sized = finish(frame(n, Region::Main, Chrome::LIGHT).child(digit), n, &tree);
    draw(
        cx,
        640.,
        div()
            .font_family(FAMILY)
            .text_size(px(23.))
            .flex()
            .child(sized),
    );
    let advance = ink(&probe, "0").size.width;
    assert!((probe.bounds().size.width - advance * 10.).abs() <= px(1.));
}
