use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_foundation::{NSNumber, ns_string};

use super::*;

pub(super) fn work_areas(displays: &mut [Screen]) {
    let mtm = MainThreadMarker::new().expect("GPUI screens are queried on the UI thread");
    for screen in NSScreen::screens(mtm).iter() {
        let desc = screen.deviceDescription();
        let Some(number) = desc.objectForKey(ns_string!("NSScreenNumber")) else {
            continue;
        };
        let Some(id) = number.downcast_ref::<NSNumber>() else {
            continue;
        };
        let Some(d) = displays.iter_mut().find(|d| u32::from(d.id) == id.as_u32()) else {
            continue;
        };
        let frame = screen.frame();
        // The constructor flips y using CoreGraphics' display height; the getter uses AppKit's.
        d.open_offset.y = d.work.size.height - px(frame.size.height as f32);
        d.work = local_work(frame, screen.visibleFrame());
    }
}

fn local_work(frame: objc2_foundation::NSRect, visible: objc2_foundation::NSRect) -> Rect {
    // AppKit's visibleFrame is global, bottom-left. GPUI reads window bounds relative
    // to this display's top-left, even above or left of the primary display.
    Rect::new(
        point(
            px((visible.origin.x - frame.origin.x) as f32),
            px(
                (frame.origin.y + frame.size.height - visible.origin.y - visible.size.height)
                    as f32,
            ),
        ),
        size(
            px(visible.size.width as f32),
            px(visible.size.height as f32),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    #[test]
    fn second_screen_keeps_its_own_menu_and_dock_insets() {
        let screen = NSRect::new(NSPoint::new(-1440., 800.), NSSize::new(1440., 900.));
        let visible = NSRect::new(NSPoint::new(-1376., 800.), NSSize::new(1376., 875.));
        assert_eq!(
            local_work(screen, visible),
            Rect::new(point(px(64.), px(25.)), size(px(1376.), px(875.)))
        );
    }
}
