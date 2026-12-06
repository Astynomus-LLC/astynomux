use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        randr::ConnectionExt as _,
        xproto::{
            AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, Gravity,
            WindowClass,
        },
    },
    rust_connection::RustConnection,
};

use super::*;

pub(super) fn screens(
    root_display: &dyn PlatformDisplay,
    window_scale: Option<f32>,
) -> Result<Vec<Screen>> {
    let (conn, n) = x11rb::connect(None)?;
    let root = &conn.setup().roots[n];
    let scale = window_scale.unwrap_or_else(|| {
        f32::from(root.width_in_pixels) / f32::from(root_display.bounds().size.width)
    });
    let work = desktop_work(&conn, root.root, scale);
    let [left, right, top, bottom] = frame_extents(&conn, root.root)
        .unwrap_or_default()
        .map(|n| px(n as f32 / scale));
    let make_screen = |key, bounds| {
        let area = work.map_or(bounds, |w| w.intersect(&bounds));
        let area = if valid(area) { area } else { bounds };
        let inner = Rect::from_corners(
            area.origin + point(left, top),
            area.bottom_right() - point(right, bottom),
        );
        Screen {
            id: root_display.id(),
            key,
            work: if valid(inner) { inner } else { area },
            // With ICCCM's default NorthWest gravity the initial position refers to the
            // decorated frame. GPUI also adds two physical pixels in X11Window::new.
            open_offset: point(-left - px(2. / scale), -top),
        }
    };
    let monitors = conn
        .randr_get_monitors(root.root, true)
        .ok()
        .and_then(|request| request.reply().ok())
        .map(|r| r.monitors)
        .unwrap_or_default();
    if monitors.is_empty() {
        // A pre-RandR-1.5 server still has a root screen and may publish a work area.
        return Ok(vec![make_screen(None, root_display.bounds())]);
    }
    let mut screens = Vec::with_capacity(monitors.len());
    for m in monitors {
        let bounds = Rect::new(
            point(px(f32::from(m.x) / scale), px(f32::from(m.y) / scale)),
            size(
                px(f32::from(m.width) / scale),
                px(f32::from(m.height) / scale),
            ),
        );
        let name = conn.get_atom_name(m.name)?.reply()?.name;
        screens.push(make_screen(Some(String::from_utf8(name)?), bounds));
        if m.primary {
            let i = screens.len() - 1;
            screens.swap(0, i);
        }
    }
    Ok(screens)
}

fn desktop_work(conn: &RustConnection, root: u32, scale: f32) -> Option<Rect> {
    let atom = |name: &[u8]| {
        conn.intern_atom(true, name)
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
    };
    let read = |key, offset, count| {
        conn.get_property(false, root, key, AtomEnum::CARDINAL, offset, count)
            .ok()?
            .reply()
            .ok()
    };
    let desk = read(atom(b"_NET_CURRENT_DESKTOP")?, 0, 1)?
        .value32()?
        .next()?;
    let property = read(atom(b"_NET_WORKAREA")?, desk.checked_mul(4)?, 4)?;
    let mut words = property.value32()?;
    Some(Rect::new(
        point(
            px(words.next()? as i32 as f32 / scale),
            px(words.next()? as i32 as f32 / scale),
        ),
        size(
            px(words.next()? as f32 / scale),
            px(words.next()? as f32 / scale),
        ),
    ))
}

fn supported(conn: &RustConnection, root: u32, name: &[u8]) -> Result<Option<u32>> {
    let atom = conn.intern_atom(true, name)?.reply()?.atom;
    let supported = conn.intern_atom(true, b"_NET_SUPPORTED")?.reply()?.atom;
    if atom == 0 || supported == 0 {
        return Ok(None);
    }
    let property = conn
        .get_property(false, root, supported, AtomEnum::ATOM, 0, u32::MAX)?
        .reply()?;
    Ok(property
        .value32()
        .is_some_and(|mut atoms| atoms.any(|a| a == atom))
        .then_some(atom))
}

pub(super) fn request_position(window: &mut Window, origin: Point<Pixels>) -> Result<()> {
    // GPUI maps the X11 window before invoking the root builder, even with show:false.
    // Its map request doesn't set USPosition. Give the WM one position-only request
    // now, before the first GPUI draw; don't reapply it during user moves or resizes.
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let Some(request) = supported(&conn, root, b"_NET_MOVERESIZE_WINDOW")? else {
        return Ok(());
    };
    let id = crate::x11_window::xid(window, &conn, screen)?;
    // EWMH StaticGravity addresses the client origin, not the decoration origin.
    // Bits 8/9 select x/y; source indication 1 means an ordinary application.
    let flags = u32::from(Gravity::STATIC) | (1 << 8) | (1 << 9) | (1 << 12);
    let scale = window.scale_factor();
    let physical = |p: Pixels| (f32::from(p) * scale).round() as i32 as u32;
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ClientMessageEvent::new(
            32,
            id,
            request,
            [flags, physical(origin.x), physical(origin.y), 0, 0],
        ),
    )?
    .check()?;
    Ok(())
}

// EWMH provides a pre-map decoration estimate specifically for fitting a window
// before it appears. This normal, unmapped probe is destroyed with our connection.
fn frame_extents(conn: &RustConnection, root: u32) -> Option<[u32; 4]> {
    let atom = |name: &[u8]| {
        conn.intern_atom(true, name)
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
    };
    let request = supported(conn, root, b"_NET_REQUEST_FRAME_EXTENTS").ok()??;
    let extents = atom(b"_NET_FRAME_EXTENTS")?;
    let probe = conn.generate_id().ok()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        probe,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .ok()?
    .check()
    .ok()?;
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ClientMessageEvent::new(32, probe, request, [0u32; 5]),
    )
    .ok()?
    .check()
    .ok()?;
    let deadline = Instant::now() + Duration::from_millis(75);
    let mut fds = [PollFd::new(conn.stream(), PollFlags::IN)];
    loop {
        while let Some(event) = conn.poll_for_event().ok()? {
            if let Event::PropertyNotify(p) = event
                && p.window == probe
                && p.atom == extents
            {
                let value = conn
                    .get_property(false, probe, extents, AtomEnum::CARDINAL, 0, 4)
                    .ok()?
                    .reply()
                    .ok()?;
                let mut words = value.value32()?;
                return Some([words.next()?, words.next()?, words.next()?, words.next()?]);
            }
        }
        let wait = deadline
            .checked_duration_since(Instant::now())?
            .try_into()
            .ok()?;
        if poll(&mut fds, Some(&wait)).ok()? == 0 {
            return None;
        }
    }
}
