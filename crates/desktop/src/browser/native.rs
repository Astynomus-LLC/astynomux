use std::sync::Arc;

use anyhow::{Context as _, Result, ensure};
use astynomux_client::browser_tools::Command;
use gpui::{App, Bounds, Pixels, Window};
use serde_json::Value;
use tokio::sync::oneshot;
use url::{Origin, Url};
use wry::{NewWindowResponse, PermissionResponse, Rect, WebView, WebViewBuilder, dpi};

mod agent;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

pub(super) struct NativeView {
    // Invalidate pending observation before releasing the view, then its GTK container.
    agent: Option<Arc<agent::Page>>,
    view: WebView,
    #[cfg(target_os = "linux")]
    host: linux::Host,
    bounds: Bounds<Pixels>,
    zoom: f64,
}

fn is_web_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
}

fn allows(origin: &Origin, target: &str) -> bool {
    Url::parse(target).is_ok_and(|url| is_web_url(&url) && url.origin() == *origin)
}

fn logical_rect(bounds: Bounds<Pixels>) -> Rect {
    let x = f32::from(bounds.origin.x);
    let y = f32::from(bounds.origin.y);
    let width = f32::from(bounds.size.width).max(1.);
    let height = f32::from(bounds.size.height).max(1.);
    Rect {
        position: dpi::LogicalPosition::new(x, y).into(),
        size: dpi::LogicalSize::new(width, height).into(),
    }
}

impl NativeView {
    pub(super) fn new(
        window: &mut Window,
        _cx: &mut App,
        url: &Url,
        bounds: Bounds<Pixels>,
        zoom: f64,
    ) -> Result<Self> {
        ensure!(
            is_web_url(url),
            "Expected an HTTP(S) preview without credentials"
        );
        let origin = url.origin();
        let agent = agent::Page::for_url(url);
        // No initialization script, message handler, custom protocol, or shared profile.
        // Install policy before submitting the first request, not after page load.
        let builder = WebViewBuilder::new()
            .with_incognito(true)
            .with_devtools(false)
            .with_focused(false)
            .with_autoplay(false)
            .with_navigation_handler(move |target| allows(&origin, &target))
            .with_download_started_handler(|_, _| false)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_permission_handler(|_| PermissionResponse::Deny);
        let builder = if let Some(page) = &agent {
            let page = Arc::downgrade(page);
            builder.with_on_page_load_handler(move |event, _| {
                if let Some(page) = page.upgrade() {
                    page.load_event(event);
                }
            })
        } else {
            builder
        };
        let rect = logical_rect(bounds);
        #[cfg(target_os = "macos")]
        let view = {
            use objc2::MainThreadMarker;
            use objc2_web_kit::{WKWebViewConfiguration, WKWebsiteDataStore};
            use wry::{WebViewBuilderExtDarwin, WebViewBuilderExtMacos};

            let main = MainThreadMarker::new().context("WKWebView requires the UI thread")?;
            // SAFETY: configure a newly created main-thread object before constructing its view.
            let config = unsafe {
                let config = WKWebViewConfiguration::new(main);
                config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(main));
                config.setAllowsAirPlayForMediaPlayback(false);
                let preferences = config.preferences();
                preferences.setFraudulentWebsiteWarningEnabled(false);
                preferences.setJavaScriptCanOpenWindowsAutomatically(false);
                config
            };
            builder
                .with_webview_configuration(config)
                .with_allow_link_preview(false)
                .with_bounds(rect)
                .build_as_child(window)
                .context("Cannot attach WKWebView to this window")?
        };
        #[cfg(target_os = "linux")]
        let (view, host) = linux::Host::create(window, _cx, builder, rect)?;
        #[cfg(target_os = "windows")]
        let view = windows::create(window, builder.with_bounds(rect))?;
        let host = Self {
            view,
            agent,
            #[cfg(target_os = "linux")]
            host,
            bounds,
            zoom,
        };
        if zoom != 1.0 || host.is_window() {
            host.apply_zoom()?;
        }
        host.view
            .load_url(url.as_str())
            .context("Cannot open preview URL")?;
        Ok(host)
    }

    fn apply_zoom(&self) -> Result<()> {
        #[cfg(target_os = "linux")]
        return self
            .host
            .zoom(&self.view, f64::from(self.bounds.size.width), self.zoom);
        #[cfg(not(target_os = "linux"))]
        Ok(self.view.zoom(self.zoom)?)
    }

    pub(super) fn layout(&mut self, bounds: Bounds<Pixels>, zoom: f64) -> Result<()> {
        let width_changed = bounds.size.width != self.bounds.size.width;
        if self.bounds != bounds {
            let rect = logical_rect(bounds);
            #[cfg(target_os = "linux")]
            self.host.layout(&self.view, rect)?;
            #[cfg(not(target_os = "linux"))]
            self.view.set_bounds(rect)?;
            self.bounds = bounds;
        }
        if self.zoom != zoom || (width_changed && self.is_window()) {
            self.zoom = zoom;
            self.apply_zoom()?;
        }
        Ok(())
    }

    pub(super) fn agent_shareable(&self) -> bool {
        self.agent.is_some()
    }

    pub(super) fn agent_command(&self, command: Command, reply: oneshot::Sender<Result<Value>>) {
        if reply.is_closed() {
            return;
        }
        match &self.agent {
            Some(page) => page.command(&self.view, command, reply),
            None => {
                let _ = reply.send(Err(anyhow::anyhow!("Only a local preview can be shared")));
            }
        }
    }

    pub(super) fn reload(&self) -> Result<()> {
        #[cfg(target_os = "linux")]
        self.host.present_companion();
        if let Some(page) = &self.agent {
            return page.request_reload(&self.view);
        }
        Ok(self.view.reload()?)
    }

    pub(super) fn set_covered(&mut self, covered: bool) -> Result<()> {
        if covered {
            self.focus_parent()?;
        }
        #[cfg(target_os = "linux")]
        return self.host.set_covered(&self.view, covered);
        #[cfg(not(target_os = "linux"))]
        Ok(self.view.set_visible(!covered)?)
    }

    pub(super) fn focus_parent(&self) -> Result<()> {
        #[cfg(target_os = "linux")]
        return self.host.focus_parent();
        #[cfg(not(target_os = "linux"))]
        Ok(self.view.focus_parent()?)
    }

    pub(super) fn is_window(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.host.is_companion();
        #[cfg(not(target_os = "linux"))]
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_is_an_http_origin_not_a_prefix_or_inherited_origin() {
        let origin = Url::parse("https://app.test:443/start").unwrap().origin();
        assert!(allows(&origin, "https://APP.TEST/redirect?q=1#result"));
        for target in [
            "http://app.test/path",
            "https://app.test:444/path",
            "https://app.test.example/",
            "https://app.test@another.test/",
            "https://user:secret@app.test/",
            "blob:https://app.test/id",
            "file:///tmp/preview",
            "mailto:app@app.test",
        ] {
            assert!(!allows(&origin, target), "{target}");
        }
    }
}
