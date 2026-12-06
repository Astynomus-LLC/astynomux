use gtk::{gdk, prelude::*};

use super::*;

pub(super) fn work_area() -> Option<Rect> {
    // GPUI's wl_output list is still empty before its event loop starts. GDK already
    // ships with the Linux shell and can synchronously query the same compositor.
    if !gtk::is_initialized() {
        gdk::set_allowed_backends("wayland");
        gtk::init().ok()?;
    }
    let display = gdk::Display::default()?;
    // xdg-shell won't let a client pick a monitor or top-level position. Make the
    // requested logical size fit on any output; the compositor chooses final bounds.
    let size = (0..display.n_monitors())
        .filter_map(|i| display.monitor(i))
        .map(|m| m.workarea())
        .filter(|r| r.width() > 0 && r.height() > 0)
        .map(|r| size(px(r.width() as f32), px(r.height() as f32)))
        .reduce(|a, b| a.min(&b))?;
    Some(Rect::new(Point::default(), size))
}
