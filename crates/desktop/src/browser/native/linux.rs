use std::{cell::Cell, rc::Rc, time::Duration};

use anyhow::{Context as _, Result, bail, ensure};
use gpui::{App, Task, Window};
use gtk::{gdk, glib, prelude::*};
use webkit2gtk::{FileChooserRequestExt, SettingsExt, WebViewExt};
use wry::{
    Rect, WebView, WebViewBuilder, WebViewBuilderExtUnix, WebViewExtUnix, raw_window_handle,
};
use x11rb::{
    CURRENT_TIME,
    connection::Connection,
    errors::ReplyError,
    protocol::{
        ErrorKind,
        xproto::{AtomEnum, ConnectionExt, InputFocus},
    },
    rust_connection::RustConnection,
};

pub(super) struct Host {
    presentation: Presentation,
    _pump: Task<()>,
}

enum Presentation {
    X11 {
        connection: Rc<RustConnection>,
        parent: u32,
        scale: f64,
    },
    Companion {
        window: gtk::Window,
        css_width: Rc<Cell<f64>>,
        restore_visible: bool,
    },
}

// Wayland's compositor chooses the actual widget allocation, including on
// restore, maximize and user resize. Size the page from that, not the dock.
fn fit_companion(widget: &webkit2gtk::WebView, width: i32, css_width: f64) {
    let zoom = f64::from(width) / css_width;
    if width > 0 && widget.zoom_level() != zoom {
        widget.set_zoom_level(zoom);
    }
}

impl Host {
    pub(super) fn create(
        window: &mut Window,
        cx: &App,
        builder: WebViewBuilder<'_>,
        rect: Rect,
    ) -> Result<(WebView, Self)> {
        let backend = match cx.compositor_name() {
            "X11" => "x11",
            "Wayland" => "wayland",
            name => bail!("No native browser display for {name}"),
        };
        if !gtk::is_initialized() {
            // GPUI may be using XWayland even when both displays are available.
            gdk::set_allowed_backends(backend);
            gtk::init().context("Cannot initialize GTK on the session display")?;
        }
        let (view, presentation) = if backend == "x11" {
            let display = gdk::Display::default().context("No GTK display")?;
            ensure!(
                display.is::<gdkx11::X11Display>(),
                "GTK is not using GPUI's X11 backend"
            );
            let (connection, screen) = x11rb::connect(Some(display.name().as_str()))?;
            let connection = Rc::new(connection);
            let parent = parent_xid(window, &connection, screen)?;
            let scale = f64::from(window.scale_factor());
            // This is a live XID on GTK's server for the borrowed GPUI window,
            // not an XCB connection pointer cast to an Xlib Display.
            let handle = unsafe {
                raw_window_handle::WindowHandle::borrow_raw(
                    raw_window_handle::XlibWindowHandle::new(parent.into()).into(),
                )
            };
            let view = builder
                .with_bounds(physical_rect(rect, scale))
                .build_as_child(&handle)?;
            // GTK's logical focus and the X server's input focus are distinct
            // because the shell is not a GtkWindow or an XEmbed socket.
            let child = view
                .webview()
                .toplevel()
                .and_then(|w| w.window())
                .and_then(|w| w.downcast::<gdkx11::X11Window>().ok())
                .context("Missing native WebKitGTK child")?
                .xid() as u32;
            let focus = connection.clone();
            view.webview()
                .connect_button_press_event(move |widget, event| {
                    if let Ok(cookie) =
                        focus.set_input_focus(InputFocus::PARENT, child, event.time())
                    {
                        let _ = cookie.check();
                    }
                    widget.grab_focus();
                    glib::Propagation::Proceed
                });
            (
                view,
                Presentation::X11 {
                    connection,
                    parent,
                    scale,
                },
            )
        } else {
            // A wl_surface on GPUI's connection cannot parent a GTK surface on
            // a different connection. This is still our webview, not an external browser.
            let companion = gtk::Window::new(gtk::WindowType::Toplevel);
            companion.set_title("Astynomux — Browser preview");
            let size = rect.size.to_logical::<i32>(1.0);
            companion.set_default_size(size.width, size.height);
            companion.connect_delete_event(|window, _| window.hide_on_delete());
            let view = builder.build_gtk(&companion)?;
            let css_width = Rc::new(Cell::new(f64::from(size.width)));
            let target = Rc::clone(&css_width);
            view.webview()
                .connect_size_allocate(move |widget, allocation| {
                    fit_companion(widget, allocation.width(), target.get());
                });
            companion.show_all();
            (
                view,
                Presentation::Companion {
                    window: companion,
                    css_width,
                    restore_visible: false,
                },
            )
        };
        let widget = view.webview();
        widget.connect_context_menu(|_, _, _, _| true);
        widget.connect_run_file_chooser(|_, request| {
            request.cancel();
            true
        });
        if let Some(settings) = WebViewExt::settings(&widget) {
            settings.set_allow_top_navigation_to_data_urls(false);
            settings.set_allow_universal_access_from_file_urls(false);
            settings.set_allow_file_access_from_file_urls(false);
        }
        // GPUI owns the main thread. Service GTK without gtk::main(), a second
        // thread, or an unbounded drain that could starve terminal input.
        let timer = cx.background_executor().clone();
        let pump = cx.foreground_executor().spawn(async move {
            loop {
                for _ in 0..32 {
                    if !gtk::events_pending() {
                        break;
                    }
                    gtk::main_iteration_do(false);
                }
                timer.timer(Duration::from_millis(12)).await;
            }
        });
        Ok((
            view,
            Self {
                presentation,
                _pump: pump,
            },
        ))
    }

    pub(super) fn layout(&self, view: &WebView, rect: Rect) -> Result<()> {
        if let Presentation::X11 { scale, .. } = &self.presentation {
            view.set_bounds(physical_rect(rect, *scale))?;
        }
        Ok(())
    }

    pub(super) fn zoom(&self, view: &WebView, dock_width: f64, zoom: f64) -> Result<()> {
        if let Presentation::Companion { css_width, .. } = &self.presentation {
            let width = dock_width / zoom;
            css_width.set(width);
            let widget = view.webview();
            fit_companion(&widget, widget.allocated_width(), width);
        } else {
            view.zoom(zoom)?;
        }
        Ok(())
    }

    pub(super) fn focus_parent(&self) -> Result<()> {
        if let Presentation::X11 {
            ref connection,
            parent,
            ..
        } = self.presentation
        {
            connection
                .set_input_focus(InputFocus::PARENT, parent, CURRENT_TIME)?
                .check()?;
        }
        // On Wayland the click in the shell already transferred keyboard focus
        // between toplevels; an application cannot force the compositor's focus.
        Ok(())
    }

    pub(super) fn set_covered(&mut self, view: &WebView, covered: bool) -> Result<()> {
        match &mut self.presentation {
            Presentation::X11 { .. } => view.set_visible(!covered)?,
            Presentation::Companion {
                window,
                restore_visible,
                ..
            } => {
                if covered {
                    // Don't reopen a companion that the user had already closed.
                    *restore_visible = window.is_visible();
                    window.hide();
                } else if *restore_visible {
                    window.show();
                }
            }
        }
        Ok(())
    }

    pub(super) fn present_companion(&self) {
        if let Presentation::Companion { window, .. } = &self.presentation {
            window.present();
        }
    }

    pub(super) fn is_companion(&self) -> bool {
        matches!(self.presentation, Presentation::Companion { .. })
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Presentation::Companion { window, .. } = &self.presentation {
            // The window manager's close hides for Reload; releasing the pane
            // must instead destroy our GTK toplevel. No further widget use.
            unsafe { window.destroy() };
        }
        // Wry has just queued XDestroyWindow (or we destroyed a Wayland
        // toplevel above). This host's GTK pump is about to stop: don't leave
        // the old session's native surface in the display connection's buffer.
        if let Some(display) = gdk::Display::default() {
            display.flush();
        }
    }
}

fn physical_rect(rect: Rect, scale: f64) -> Rect {
    Rect {
        position: rect.position.to_physical::<i32>(scale).into(),
        size: rect.size.to_physical::<u32>(scale).into(),
    }
}

// GPUI 0.2.2 implements HasWindowHandle for its private X11 renderer only;
// its public X11Window::window_handle() panics. Stamp this exact window via
// GPUI's checked WM_CLASS write rather than guessing from title, geometry, or focus.
fn parent_xid(window: &mut Window, connection: &RustConnection, screen: usize) -> Result<u32> {
    let marker = format!(
        "astynomux-{}-{}",
        std::process::id(),
        window.window_handle().window_id().as_u64()
    );
    window.set_app_id(&marker);
    let result = find_marked_window(connection, connection.setup().roots[screen].root, &marker);
    window.set_app_id("Astynomux");
    result
}

fn find_marked_window(connection: &RustConnection, root: u32, marker: &str) -> Result<u32> {
    let clients = connection
        .intern_atom(false, b"_NET_CLIENT_LIST")?
        .reply()?
        .atom;
    let pid_atom = connection.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
    let list = connection
        .get_property(false, root, clients, AtomEnum::WINDOW, 0, u32::MAX)?
        .reply()?;
    // EWMH lists client XIDs even under a reparenting WM. Bare X servers
    // (including Xvfb) have no list, so traverse the actual window tree.
    let listed = list.value32().is_some_and(|mut ids| ids.next().is_some());
    let mut pending = if listed {
        list.value32().into_iter().flatten().collect()
    } else {
        connection.query_tree(root)?.reply()?.children
    };
    while let Some(id) = pending.pop() {
        let class = connection
            .get_property(false, id, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 128)?
            .reply();
        let class = match class {
            Err(ReplyError::X11Error(error)) if error.error_kind == ErrorKind::Window => continue,
            reply => reply?,
        };
        if class.value.split(|&b| b == 0).next() == Some(marker.as_bytes()) {
            let pid = connection
                .get_property(false, id, pid_atom, AtomEnum::CARDINAL, 0, 1)?
                .reply()?;
            if pid.value32().and_then(|mut values| values.next()) == Some(std::process::id()) {
                return Ok(id);
            }
        }
        if !listed {
            match connection.query_tree(id)?.reply() {
                Err(ReplyError::X11Error(error)) if error.error_kind == ErrorKind::Window => (),
                reply => pending.extend(reply?.children),
            }
        }
    }
    bail!("Could not identify the GPUI window on GTK's X display")
}
