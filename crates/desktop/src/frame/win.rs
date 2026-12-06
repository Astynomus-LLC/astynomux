use std::mem::size_of;

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
        UI::WindowsAndMessaging::{
            GetWindowRect, IsIconic, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos,
        },
    },
    core::BOOL,
};
use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::*;

pub(super) fn work_areas(screens: &mut [Screen]) {
    // GPUI uses EnumDisplayMonitors enumeration indices as DisplayIds. Convert the native
    // work rectangle with that monitor's scale (a single global DIP scale is incorrect).
    struct State<'a> {
        screens: &'a mut [Screen],
        index: u32,
    }
    unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // EnumDisplayMonitors calls us synchronously while State is live.
        let state = unsafe { &mut *(data.0 as *mut State<'_>) };
        let i = state.index;
        state.index += 1;
        if let Some(screen) = state.screens.iter_mut().find(|s| u32::from(s.id) == i) {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
                let scale = (info.rcMonitor.right - info.rcMonitor.left) as f32
                    / f32::from(screen.work.size.width);
                screen.scale = scale;
                screen.work = logical_rect(info.rcWork, scale);
            }
        }
        BOOL(1)
    }
    let mut state = State { screens, index: 0 };
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(visit),
            LPARAM((&mut state as *mut State<'_>) as isize),
        )
    };
}

fn logical_rect(r: RECT, scale: f32) -> Rect {
    Rect::new(
        point(px(r.left as f32 / scale), px(r.top as f32 / scale)),
        size(
            px((r.right - r.left) as f32 / scale),
            px((r.bottom - r.top) as f32 / scale),
        ),
    )
}

fn hwnd(w: &Window) -> Result<HWND> {
    let RawWindowHandle::Win32(h) = HasWindowHandle::window_handle(w)?.as_raw() else {
        anyhow::bail!("not a Win32 window")
    };
    Ok(HWND(h.hwnd.get() as *mut _))
}

pub(super) fn frame(w: &Window) -> Option<Rect> {
    let hwnd = hwnd(w).ok()?;
    if unsafe { IsIconic(hwnd) }.as_bool() {
        return None;
    }
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some(logical_rect(rect, w.scale_factor()))
}

pub(super) fn show(w: &Window, cx: &App, placement: &Placement) -> Result<()> {
    // GPUI passes client bounds through WINDOWPLACEMENT workspace coordinates at the
    // initial HWND's DPI. On another monitor (or with a top/left taskbar) neither is
    // the global screen frame. Place and show the hidden HWND using its outer frame.
    let b = placement.bounds;
    let physical = |p: Pixels| (f32::from(p) * placement.scale).round() as i32;
    let (x, y) = (physical(b.left()), physical(b.top()));
    let (width, height) = (physical(b.right()) - x, physical(b.bottom()) - y);
    let hwnd = hwnd(w)?;
    let mut window = w.to_async(cx);
    // SetWindowPos synchronously delivers WM_SIZE. Don't re-enter the GPUI App borrow
    // building the root. Cross to the target DPI while hidden, then set the final frame.
    cx.foreground_executor()
        .spawn(async move {
            let place = |flags| unsafe { SetWindowPos(hwnd, None, x, y, width, height, flags) };
            if let Err(e) = place(SWP_NOZORDER).and_then(|()| place(SWP_NOZORDER | SWP_SHOWWINDOW))
            {
                eprintln!("Could not show restored window: {e:#}");
                let _ = window.update(|w, _| w.activate_window());
            }
        })
        .detach();
    Ok(())
}
