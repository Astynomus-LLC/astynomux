//! Browser chrome and the lifetime of the native preview belong to this pane.
mod native;
mod sharing;

use crate::{
    chrome::XXS,
    preview_url::parse_address,
    text_field::{FieldKind, Submit, TextField},
};
use anyhow::Result;
use gpui::{
    Bounds, Context, Entity, EventEmitter, MouseButton, Pixels, SharedString, Subscription, Window,
    canvas, div, point, prelude::*, px, rgb, size,
};
use native::NativeView;
pub(super) use sharing::ShareRequested;
use url::Url;

use crate::chrome::{CAPTION, Chrome, Icon, LINE, MD, MICRO, PANE_RADIUS, SM, XS, button, icon};

pub(super) struct SubmittedUrl(pub Option<Url>);

fn address_text(url: Option<&Url>) -> SharedString {
    url.map_or_else(SharedString::default, |url| url.as_str().to_owned().into())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Device {
    Phone,
    Tablet,
    #[default]
    Desktop,
}

impl Device {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Phone => "Phone",
            Self::Tablet => "Tablet",
            Self::Desktop => "Desktop",
        }
    }

    fn width(self) -> f64 {
        match self {
            Self::Phone => 390.,
            Self::Tablet => 768.,
            Self::Desktop => 1280.,
        }
    }

    fn viewport(self, room: Bounds<Pixels>) -> Option<Viewport> {
        if room.size.width <= px(0.) || room.size.height <= px(0.) {
            return None;
        }
        let width = room.size.width.min(self.width().into());
        Some(Viewport {
            bounds: Bounds::new(
                point(room.left() + (room.size.width - width) / 2., room.top()),
                size(width, room.size.height),
            ),
            // The widget occupies real window points; the page gets its full CSS width.
            zoom: f64::from(width) / self.width(),
        })
    }
}

struct Viewport {
    bounds: Bounds<Pixels>,
    zoom: f64,
}

struct Live {
    // Revoke the grant and cancel pending replies before releasing the native view.
    access: Option<sharing::Access>,
    share_error: Option<SharedString>,
    view: NativeView,
}

enum Surface {
    Unmounted,
    Live(Live),
    Failed(SharedString),
}

pub(super) struct BrowserPane {
    url: Option<Url>,
    address: Entity<TextField>,
    device: Device,
    covered: bool,
    surface: Surface,
    _submitted: Subscription,
}

impl EventEmitter<SubmittedUrl> for BrowserPane {}

impl BrowserPane {
    pub(super) fn new(
        url: Option<Url>,
        device: Device,
        covered: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let address =
            cx.new(|cx| TextField::new(FieldKind::Address, address_text(url.as_ref()), cx));
        let submitted = cx.subscribe(&address, |pane, field, _: &Submit, cx| {
            let value = field.read(cx).value().trim();
            let url = if value.is_empty() {
                None
            } else {
                match parse_address(value) {
                    Ok(url) => Some(url),
                    Err(error) => {
                        field.update(cx, |field, cx| {
                            field.reject(format!("{error:#}").into(), cx)
                        });
                        return;
                    }
                }
            };
            field.update(cx, |field, cx| {
                field.set_value(address_text(url.as_ref()), false, cx)
            });
            if pane.url == url {
                pane.reload();
            } else {
                pane.navigate(url.clone());
            }
            cx.emit(SubmittedUrl(url));
            cx.notify();
        });
        Self {
            url,
            address,
            device,
            covered,
            surface: Surface::Unmounted,
            _submitted: submitted,
        }
    }

    pub(super) fn sync_presentation(
        &mut self,
        device: Device,
        covered: bool,
        cx: &mut Context<Self>,
    ) {
        if self.device == device && self.covered == covered {
            return;
        }
        self.device = device;
        if self.covered != covered {
            self.covered = covered;
            if let Surface::Live(live) = &mut self.surface
                && let Err(error) = live.view.set_covered(covered)
            {
                // Never leave a native child intercepting clicks in the settings card.
                self.surface =
                    Surface::Failed(format!("Cannot change preview visibility: {error:#}").into());
            }
        }
        cx.notify();
    }

    pub(super) fn set_url(&mut self, url: Option<Url>, cx: &mut Context<Self>) {
        if self.url != url {
            self.address.update(cx, |address, cx| {
                address.set_value(address_text(url.as_ref()), true, cx)
            });
            self.navigate(url);
            cx.notify();
        }
    }

    fn navigate(&mut self, url: Option<Url>) {
        self.surface = Surface::Unmounted;
        self.url = url;
    }

    pub(super) fn focus_parent(&self) -> Result<()> {
        if let Surface::Live(live) = &self.surface {
            live.view.focus_parent()?;
        }
        Ok(())
    }

    fn reload(&mut self) {
        match &self.surface {
            Surface::Live(live) => {
                if let Err(error) = live.view.reload() {
                    self.surface = Surface::Failed(format!("Reload failed: {error:#}").into());
                }
            }
            Surface::Failed(_) => self.surface = Surface::Unmounted,
            Surface::Unmounted => {}
        }
    }

    fn place(&mut self, room: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        // The native widget sits above GPUI. While a modal covers it, keep its
        // document and grant, but don't create, move, or expose a child widget.
        if self.covered {
            return;
        }
        let Some(url) = &self.url else { return };
        let Some(next) = self.device.viewport(room) else {
            self.surface = Surface::Unmounted;
            return;
        };
        let result = match &mut self.surface {
            Surface::Live(live) => live.view.layout(next.bounds, next.zoom),
            Surface::Unmounted => {
                NativeView::new(window, cx, url, next.bounds, next.zoom).map(|view| {
                    self.surface = Surface::Live(Live {
                        access: None,
                        share_error: None,
                        view,
                    });
                    // The next paint can offer sharing for a live local page.
                    cx.notify();
                })
            }
            Surface::Failed(_) => return,
        };
        if let Err(error) = result {
            self.surface = Surface::Failed(format!("Preview unavailable: {error:#}").into());
            window.request_animation_frame();
        }
    }
}

impl Render for BrowserPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Chrome::current(cx);
        let reload = self.url.is_some() && !matches!(self.surface, Surface::Unmounted);
        let separate = matches!(&self.surface, Surface::Live(live) if live.view.is_window());
        let tools = self
            .address_and_sharing(c, cx)
            .when(reload, |row| {
                row.child(button("Reload", c).on_click(cx.listener(|pane, _, _, cx| {
                    pane.reload();
                    cx.notify();
                })))
            })
            .when(self.url.is_some(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(MICRO)
                        .text_color(rgb(c.muted))
                        .child(if separate {
                            "Window".into()
                        } else {
                            format!("{} px", self.device.width())
                        }),
                )
            });
        let mut body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center();
        let notice = match &self.surface {
            Surface::Failed(error) => Some((error.clone(), c.error)),
            _ if self.url.is_none() => Some(("Enter a preview URL above.".into(), c.muted)),
            _ if separate => Some((
                "Preview in an Astynomux window. Reload to show it again.".into(),
                c.muted,
            )),
            _ => None,
        };
        if let Some((message, color)) = notice {
            body = body.child(
                div()
                    .px(MD)
                    .flex()
                    .items_center()
                    .gap(SM)
                    .child(icon(Icon::Browser, color))
                    .child(div().min_w_0().text_color(rgb(color)).child(message)),
            );
        }
        if self.url.is_some() && !matches!(self.surface, Surface::Failed(_)) {
            let pane = cx.weak_entity();
            body = body.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        let room = bounds.intersect(&window.content_mask().bounds);
                        let _ = pane.update(cx, |pane, cx| pane.place(room, window, cx));
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
        }
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .rounded(PANE_RADIUS)
            .border_1()
            .border_color(rgb(c.edge))
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(rgb(c.surface))
            .text_color(rgb(c.ink))
            .text_size(CAPTION)
            .line_height(LINE)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .px(SM)
                    .py(XS)
                    .gap(XXS)
                    .bg(rgb(c.strip))
                    .border_b_1()
                    .border_color(rgb(c.edge))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|pane, _, _, cx| {
                            if let Err(error) = pane.focus_parent() {
                                pane.surface = Surface::Failed(
                                    format!("Cannot focus browser controls: {error:#}").into(),
                                );
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(tools)
                    .when_some(self.share_error(), |bar, error| {
                        bar.child(div().text_color(rgb(c.error)).child(error))
                    }),
            )
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_device_selects_its_css_width_without_overlapping_neighboring_panes() {
        let room = Bounds::new(point(px(561.), px(126.)), size(px(382.), px(480.)));
        for (saved, css_width) in [
            (r#""phone""#, 390.),
            (r#""tablet""#, 768.),
            (r#""desktop""#, 1280.),
        ] {
            let device: Device = serde_json::from_str(saved).unwrap();
            let view = device.viewport(room).unwrap();
            assert_eq!(view.bounds, room);
            assert!((f64::from(view.bounds.size.width) / view.zoom - css_width).abs() < 1e-9);
        }
    }

    #[test]
    fn narrower_device_is_centered_at_native_scale() {
        let room = Bounds::new(point(px(410.), px(96.)), size(px(700.), px(400.)));
        let view = Device::Phone.viewport(room).unwrap();
        assert_eq!(
            view.bounds,
            Bounds::new(point(px(565.), px(96.)), size(px(390.), px(400.)))
        );
        assert_eq!(view.zoom, 1.);
    }
}
