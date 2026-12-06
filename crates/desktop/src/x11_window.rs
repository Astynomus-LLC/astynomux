//! GPUI 0.2.2's public X11 window_handle() panics. Stamp the exact window via GPUI's
//! checked WM_CLASS write instead of inferring its identity from title, focus or geometry.
use anyhow::{Result, bail};
use gpui::Window;
use x11rb::{
    connection::Connection,
    errors::ReplyError,
    protocol::{
        ErrorKind,
        xproto::{AtomEnum, ConnectionExt},
    },
    rust_connection::RustConnection,
};

pub(super) fn xid(window: &mut Window, conn: &RustConnection, screen: usize) -> Result<u32> {
    let marker = format!(
        "astynomux-{}-{}",
        std::process::id(),
        window.window_handle().window_id().as_u64()
    );
    window.set_app_id(&marker);
    let result = find(conn, conn.setup().roots[screen].root, &marker);
    window.set_app_id("Astynomux");
    result
}

fn find(conn: &RustConnection, root: u32, marker: &str) -> Result<u32> {
    let clients = conn.intern_atom(false, b"_NET_CLIENT_LIST")?.reply()?.atom;
    let pid_atom = conn.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
    let list = conn
        .get_property(false, root, clients, AtomEnum::WINDOW, 0, u32::MAX)?
        .reply()?;
    let mut pending: Vec<_> = list.value32().into_iter().flatten().collect();
    let mut tree = false;
    loop {
        let Some(id) = pending.pop() else {
            if tree {
                bail!("Could not identify the GPUI window on the X display");
            }
            // Bare X servers have no client list. At launch even a live WM's list
            // can be populated but not yet contain this just-created window.
            pending = conn.query_tree(root)?.reply()?.children;
            tree = true;
            continue;
        };
        let class = conn
            .get_property(false, id, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 128)?
            .reply();
        let class = match class {
            Err(ReplyError::X11Error(error)) if error.error_kind == ErrorKind::Window => continue,
            reply => reply?,
        };
        if class.value.split(|&b| b == 0).next() == Some(marker.as_bytes()) {
            let pid = conn
                .get_property(false, id, pid_atom, AtomEnum::CARDINAL, 0, 1)?
                .reply()?;
            if pid.value32().and_then(|mut values| values.next()) == Some(std::process::id()) {
                return Ok(id);
            }
        }
        if tree {
            match conn.query_tree(id)?.reply() {
                Err(ReplyError::X11Error(error)) if error.error_kind == ErrorKind::Window => (),
                reply => pending.extend(reply?.children),
            }
        }
    }
}
