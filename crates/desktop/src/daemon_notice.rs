use astynomux_client::{VERSION, Version};

use super::*;

pub(super) fn supports_split_tab_close(peer: Version) -> bool {
    peer.major == VERSION.major && peer.minor >= 11
}

impl SessionWindow {
    pub(super) fn daemon_notice_version(&self) -> Option<Version> {
        let SessionView::Ready(snapshot) = &self.view else {
            return None;
        };
        let peer = snapshot.daemon_version;
        (peer.major == VERSION.major
            && peer.minor < VERSION.minor
            && self.dismissed_daemon != Some(peer))
        .then_some(peer)
    }

    pub(super) fn reconnect_button(
        &self,
        label: &'static str,
        c: Chrome,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        chrome::button(label, c)
            .tooltip(|_, cx| chrome::hint("Reconnect to this host with a fresh tab view", cx))
            .on_click(
                cx.listener(|this, _, w, cx| this.switch_host(this.scope.host.clone(), w, cx)),
            )
    }

    // Float above the workspace rather than changing the size of live PTYs.
    pub(super) fn daemon_notice(
        &self,
        c: Chrome,
        w: &Window,
        cx: &Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let peer = self.daemon_notice_version()?;
        let features = if supports_split_tab_close(peer) {
            "Some newer desktop features may be unavailable."
        } else {
            "Some features are unavailable, including closing a split tab."
        };
        let steps = if self.scope.host.is_some() {
            "Save work on the host before updating its daemon. Restarting ends running terminals and agents. Reconnect after the host administrator has restarted it."
        } else {
            "Open Updates to check the installed and running versions. Updating files does not stop live work; restarting the core does."
        };
        let viewport = w.viewport_size();
        Some(
            div()
                .id("daemon-version-notice")
                .debug_selector(|| "daemon-version-notice".into())
                .absolute()
                .right(SM)
                .bottom(SM)
                .w((viewport.width - SM * 2.).clamp(px(0.), px(420.)))
                .max_h((viewport.height - SM * 2.).max(px(0.)))
                .overflow_y_scroll()
                .occlude()
                .rounded(chrome::RADIUS)
                .border_1()
                .border_color(rgb(c.attention))
                .bg(rgb(c.strip))
                .text_color(rgb(c.ink))
                .p(MD)
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(c.attention))
                        .child(format!(
                            "Older daemon protocol: {}.{} · Desktop: {}.{}",
                            peer.major, peer.minor, VERSION.major, VERSION.minor
                        )),
                )
                .child(div().mt(XS).child(features))
                .child(
                    div()
                        .mt(XS)
                        .text_size(CAPTION)
                        .text_color(rgb(c.muted))
                        .child(steps),
                )
                .child(
                    div()
                        .mt(SM)
                        .flex()
                        .flex_wrap()
                        .gap(SM)
                        .child(chrome::button("Keep using", c).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.dismissed_daemon = Some(peer);
                                cx.notify();
                            },
                        )))
                        .child(
                            chrome::button("Updates", c)
                                .on_click(cx.listener(|this, _, w, cx| this.show_updates(w, cx))),
                        )
                        .child(self.reconnect_button("Reconnect", c, cx)),
                ),
        )
    }
}
