use std::collections::BTreeSet;

use astynomux_plugins::{PluginInfo, Snapshot, Surface, window_config::Side};
use gpui::{Context, Div, SharedString, Stateful, div, prelude::*, rgb};
use serde_json::Value;

use super::{MenuPage, PluginUi, Target, manager::control, surface::panel_card};
use crate::{
    SessionWindow,
    chrome::{CAPTION, Chrome, FOOTER, MD, SM, XS},
};

/// Reserve explicitly positioned panels even if their reference comes after '*'.
/// Unavailable owners/panels take no space, and the wildcard cannot pull an
/// unrelated installed package into a user's layout.
fn panels<'a>(
    cut: &'a Snapshot,
    refs: &'a [String],
) -> impl Iterator<Item = (&'a str, &'a str, &'a PluginInfo, &'a Surface)> {
    refs.iter().flat_map(move |spec| {
        let named = spec.split_once('.').and_then(|(owner, local)| {
            let p = cut.plugins.get(owner).filter(|p| p.loaded)?;
            Some((owner, local, p, p.ui.panels.get(local)?))
        });
        let rest = (spec == "*")
            .then_some(&cut.plugins)
            .into_iter()
            .flatten()
            .filter(|(owner, p)| owner.starts_with("mod:") && p.loaded)
            .flat_map(move |(owner, p)| {
                p.ui.panels.iter().filter_map(move |(local, surface)| {
                    (!refs
                        .iter()
                        .any(|r| r.split_once('.') == Some((owner.as_str(), local.as_str()))))
                    .then_some((owner.as_str(), local.as_str(), p, surface))
                })
            });
        named.into_iter().chain(rest)
    })
}

impl PluginUi {
    pub(crate) fn sidebar_right(&self) -> bool {
        self.layout().sidebar == Side::Right
    }

    pub(crate) fn has_dock(&self) -> bool {
        panels(&self.snapshot, &self.layout().panels)
            .next()
            .is_some()
    }

    // The host also exposes these errors in the legacy discovery/package
    // channels. Prefer the detailed notice with its recovery action, but do
    // not hide a different problem from this or another provider.
    fn has_notice(&self, owner: Option<&str>, message: &str) -> bool {
        let slug = owner.and_then(|s| s.strip_prefix("mod:"));
        self.snapshot.validation.iter().any(|notice| {
            (owner.is_none() && notice.message == message)
                || slug.is_some_and(|slug| {
                    notice.path.extension().is_some_and(|ext| ext == "js")
                        && notice.path.file_stem().is_some_and(|name| name == slug)
                        && notice.message.contains(message)
                })
        })
    }

    pub(super) fn configuration_issues(&self) -> impl Iterator<Item = &str> {
        self.snapshot
            .problems
            .iter()
            .map(String::as_str)
            .filter(|issue| {
                let (owner, message) = issue
                    .split_once(": ")
                    .filter(|(owner, _)| owner.starts_with("mod:"))
                    .map_or((None, *issue), |(owner, message)| (Some(owner), message));
                !self.has_notice(owner, message)
            })
    }

    pub(super) fn package_issues(&self) -> impl Iterator<Item = (&str, &str)> {
        self.snapshot.plugins.iter().filter_map(|(id, p)| {
            let error = p.error.as_deref()?;
            (!self.has_notice(Some(id), error)).then_some((id.as_str(), error))
        })
    }

    pub(crate) fn issue(&self) -> Option<(&str, &str)> {
        self.configuration_issues()
            .next()
            .map(|s| ("Configuration", s))
            .or_else(|| self.diagnostic.as_deref().map(|s| ("Plugins", s)))
            .or_else(|| self.package_issues().next())
            .or_else(|| {
                self.snapshot
                    .feedback
                    .as_deref()?
                    .strip_prefix("Error: ")
                    .map(|s| ("Plugins", s))
            })
    }

    fn has_menus(&self) -> bool {
        self.snapshot
            .plugins
            .values()
            .any(|p| p.loaded && (!p.ui.commands.is_empty() || !p.ui.panes.is_empty()))
    }
}

impl SessionWindow {
    pub(crate) fn panel_dock(&self, c: Chrome, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let mut items = panels(&self.plugins.snapshot, &self.plugins.layout().panels).peekable();
        items.peek()?;
        let mut body = div()
            .id("window-panel-dock")
            .size_full()
            .min_h_0()
            .p(SM)
            .overflow_y_scroll()
            .bg(rgb(c.surface));
        let mut index = 0;
        for (owner, _, p, surface) in items {
            body = body.child(panel_card(surface, owner, p.generation, c, &mut index, cx));
        }
        Some(body)
    }

    pub(crate) fn menu_toggle(&self, c: Chrome, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        self.plugins.has_menus().then(|| {
            control("open-command-menus", "Menus…", c, cx, |this, _, cx| {
                this.plugins.menu = MenuPage::List;
                cx.notify();
            })
            .debug_selector(|| "open-plugin-menu".into())
            .flex_none()
        })
    }

    /// Use the existing footer's space: a native browser child cannot cover the
    /// menu, and opening it doesn't resize a running PTY or steal its focus.
    pub(crate) fn open_menu_bar(&self, c: Chrome, cx: &mut Context<Self>) -> Option<Div> {
        let plugins = &self.plugins;
        if matches!(plugins.menu, MenuPage::Closed) || !plugins.has_menus() {
            return None;
        }
        let mut bar = div()
            .h(FOOTER)
            .flex_none()
            .min_w_0()
            .px(SM)
            .flex()
            .items_center()
            .gap(SM)
            .bg(rgb(c.strip))
            .border_t_1()
            .border_color(rgb(c.edge))
            .text_size(CAPTION);
        let mut list = div()
            .id("command-menu-items")
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .overflow_x_scroll()
            .whitespace_nowrap()
            .gap(XS);
        let current = match &plugins.menu {
            MenuPage::Commands(t) => t
                .instance(&plugins.snapshot)
                .and_then(|p| Some((t, p, p.ui.menus.get(&t.local)?))),
            _ => None,
        };
        if let Some((t, p, menu)) = current {
            bar = bar.child(
                control("back-to-menus", "‹ Menus", c, cx, |this, _, cx| {
                    this.plugins.menu = MenuPage::List;
                    cx.notify();
                })
                .flex_none(),
            );
            list = list.child(
                div()
                    .flex_none()
                    .px(XS)
                    .text_color(rgb(c.muted))
                    .child(menu.title.clone()),
            );
            for command in &menu.commands {
                list = list.child(menu_command(
                    &t.plugin,
                    t.generation,
                    command,
                    p.ui.commands[command].clone(),
                    c,
                    cx,
                ));
            }
        } else {
            let mut index = 0;
            for (owner, p) in plugins.snapshot.plugins.iter().filter(|(_, p)| p.loaded) {
                for (local, pane) in &p.ui.panes {
                    let spec: std::sync::Arc<str> = format!("{owner}.{local}").into();
                    list = list.child(
                        control(
                            ("open-plugin-pane", index),
                            format!("Open {} · {}", owner, pane.title),
                            c,
                            cx,
                            move |this, w, cx| {
                                this.plugins.menu = MenuPage::Closed;
                                this.open_plugin_tab(spec.clone(), w, cx);
                            },
                        )
                        .debug_selector(|| format!("open-pane:{owner}.{local}"))
                        .flex_none(),
                    );
                    index += 1usize;
                }
                for (local, menu) in &p.ui.menus {
                    let target = Target::new(owner, p.generation, local);
                    list = list.child(
                        control(
                            ("contributed-menu", index),
                            format!("{owner} · {}", menu.title),
                            c,
                            cx,
                            move |this, _, cx| {
                                this.plugins.menu = MenuPage::Commands(target.clone());
                                cx.notify();
                            },
                        )
                        .debug_selector(|| format!("command-menu:{owner}.{local}"))
                        .flex_none(),
                    );
                    index += 1usize;
                }
                // Explicit groups keep their order. Every other registered
                // command is directly available without a second registration.
                let grouped: BTreeSet<_> =
                    p.ui.menus
                        .values()
                        .flat_map(|menu| &menu.commands)
                        .collect();
                for (local, title) in &p.ui.commands {
                    if !grouped.contains(local) {
                        list = list.child(menu_command(
                            owner,
                            p.generation,
                            local,
                            format!("{owner} · {title}"),
                            c,
                            cx,
                        ));
                    }
                }
            }
        }
        Some(
            bar.child(list).child(
                control("close-command-menus", "Done", c, cx, |this, _, cx| {
                    this.plugins.menu = MenuPage::Closed;
                    cx.notify();
                })
                .flex_none()
                .mr(MD),
            ),
        )
    }
}

fn menu_command(
    owner: &str,
    generation: u64,
    local: &str,
    label: String,
    c: Chrome,
    cx: &mut Context<SessionWindow>,
) -> Stateful<Div> {
    let target = Target::new(owner, generation, local);
    control(
        SharedString::from(format!("command:{owner}.{local}:{generation}")),
        label,
        c,
        cx,
        move |this, _, cx| {
            this.plugins.menu = MenuPage::Closed;
            this.submit_plugin(target.invoke(Value::Null), cx);
        },
    )
    .debug_selector(|| format!("menu-command:{owner}.{local}"))
    .flex_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use astynomux_plugins::{Contributions, View};
    use std::sync::Arc;

    #[test]
    fn wildcard_respects_explicit_positions_and_never_shows_disabled_or_unnamed_package_panels() {
        let plugin = |loaded, ids: &[&str]| {
            let mut ui = Contributions::default();
            for id in ids {
                ui.panels.insert(
                    (*id).into(),
                    Surface {
                        title: (*id).into(),
                        view: View::Text { text: (*id).into() },
                    },
                );
            }
            PluginInfo {
                name: "Desk".into(),
                enabled: loaded,
                loaded,
                generation: 1,
                ui: Arc::new(ui),
                blocked_shortcuts: Default::default(),
                permissions: Default::default(),
                grants: Default::default(),
                error: None,
            }
        };
        let mut cut = Snapshot::default();
        cut.plugins
            .insert("desk".into(), plugin(true, &["shown", "hidden"]));
        cut.plugins
            .insert("mod:desk".into(), plugin(true, &["last", "automatic"]));
        cut.plugins
            .insert("mod:off".into(), plugin(false, &["ignored"]));
        let refs = ["missing.panel", "desk.shown", "*", "mod:desk.last"].map(String::from);
        let ids: Vec<_> = panels(&cut, &refs).map(|(o, id, _, _)| (o, id)).collect();
        assert_eq!(
            ids,
            [
                ("desk", "shown"),
                ("mod:desk", "automatic"),
                ("mod:desk", "last")
            ]
        );
        cut.plugins.remove("mod:desk");
        assert!(panels(&cut, &refs[2..]).next().is_none());
    }
}
