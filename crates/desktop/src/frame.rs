//! Desktop window state is local to a config, not a daemon layout or a user preference.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use gpui::{
    App, AppContext as _, Bounds, DisplayId, Pixels, PlatformDisplay, Point, Window, point, px,
    size,
};
use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(windows)]
mod win;
#[cfg(target_os = "linux")]
mod x11;

type Rect = Bounds<Pixels>;

struct Screen {
    id: DisplayId,
    key: Option<String>,
    work: Rect,
    // GPUI 0.2.2's constructor and bounds getter use slightly different origins on some backends.
    open_offset: Point<Pixels>,
    #[cfg(windows)]
    scale: f32,
}

impl Screen {
    fn from_display(d: &dyn PlatformDisplay) -> Self {
        Self {
            id: d.id(),
            key: d.uuid().ok().map(|id| id.to_string()),
            work: d.bounds(),
            open_offset: Point::default(),
            #[cfg(windows)]
            scale: 1.,
        }
    }
}

// The primary monitor is the fallback when the saved monitor has gone away.
fn screens(cx: &App, _window_scale: Option<f32>) -> Vec<Screen> {
    let primary = cx.primary_display();
    #[cfg(target_os = "linux")]
    if cx.compositor_name() == "X11"
        && let Some(d) = &primary
        && let Ok(monitors) = x11::screens(d.as_ref(), _window_scale)
    {
        return monitors;
    }
    let mut screens: Vec<_> = cx
        .displays()
        .into_iter()
        .map(|d| Screen::from_display(d.as_ref()))
        .collect();
    #[cfg(target_os = "macos")]
    mac::work_areas(&mut screens);
    #[cfg(windows)]
    win::work_areas(&mut screens);
    screens.retain(|s| valid(s.work));
    if let Some(i) = primary.and_then(|d| screens.iter().position(|s| s.id == d.id())) {
        screens.swap(0, i);
    }
    screens
}

#[derive(Debug, Deserialize, Serialize)]
struct Saved {
    display: Option<String>,
    // Work-area-relative, logical (not backing pixel) coordinates.
    bounds: Rect,
}

fn valid(b: Rect) -> bool {
    [b.origin.x, b.origin.y, b.size.width, b.size.height]
        .into_iter()
        .all(|v| f32::from(v).is_finite())
        && b.size.width >= px(1.)
        && b.size.height >= px(1.)
}

fn fit(saved: Option<&Saved>, work: Rect) -> Rect {
    let saved = saved.filter(|s| valid(s.bounds));
    let extent = saved
        .map_or(size(px(980.), px(620.)), |s| s.bounds.size)
        .min(&work.size);
    let room = point(
        work.size.width - extent.width,
        work.size.height - extent.height,
    );
    let offset = saved.map_or_else(
        || point(room.x / 2., room.y / 2.),
        |s| {
            point(
                s.bounds.origin.x.clamp(px(0.), room.x),
                s.bounds.origin.y.clamp(px(0.), room.y),
            )
        },
    );
    Rect::new(work.origin + offset, extent)
}

pub(super) struct Placement {
    pub display_id: Option<DisplayId>,
    pub bounds: Rect,
    #[cfg(target_os = "linux")]
    x11_client_origin: Option<Point<Pixels>>,
    #[cfg(windows)]
    scale: f32,
}

impl Placement {
    fn restore(saved: Option<&Saved>, screens: &[Screen]) -> Self {
        let screen = saved
            .and_then(|s| s.display.as_ref())
            .and_then(|key| screens.iter().find(|s| s.key.as_ref() == Some(key)))
            .or_else(|| screens.first());
        let mut bounds = fit(
            saved,
            screen.map_or_else(
                || Rect::new(Point::default(), size(px(980.), px(620.))),
                |s| s.work,
            ),
        );
        #[cfg(target_os = "linux")]
        let x11_client_origin = saved
            .filter(|s| valid(s.bounds) && screen.is_some())
            .map(|_| bounds.origin);
        if let Some(s) = screen {
            bounds.origin += s.open_offset;
        }
        Self {
            bounds,
            display_id: screen.map(|s| s.id),
            #[cfg(target_os = "linux")]
            x11_client_origin,
            #[cfg(windows)]
            scale: screen.map_or(1., |s| s.scale),
        }
    }
}

pub(super) struct Store(PathBuf);

impl Store {
    pub(super) fn new(config: PathBuf) -> Self {
        let mut path = config.into_os_string();
        path.push(".window.json");
        Self(path.into())
    }

    fn read(&self) -> Result<Option<Saved>> {
        match fs::File::open(&self.0) {
            Ok(file) => Ok(Some(serde_json::from_reader(file)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn placement(&self, cx: &App) -> Placement {
        let saved = self.read().unwrap_or_else(|e| {
            eprintln!(
                "Ignoring unreadable window frame {}: {e:#}",
                self.0.display()
            );
            None
        });
        #[cfg(target_os = "linux")]
        if cx.compositor_name() == "Wayland"
            && let Some(work) = wayland::work_area()
        {
            return Placement {
                display_id: None,
                bounds: fit(saved.as_ref(), work),
                x11_client_origin: None,
            };
        }
        Placement::restore(saved.as_ref(), &screens(cx, None))
    }

    pub(super) fn attach(self, _placement: Placement, window: &mut Window, cx: &mut App) {
        // MacWindow::open orders the window front *before* its final setFrameTopLeftPoint.
        // Open it hidden and order it front only after GPUI has finished positioning it.
        #[cfg(target_os = "macos")]
        window.activate_window();
        #[cfg(windows)]
        if let Err(e) = win::show(window, cx, &_placement) {
            eprintln!("Could not position native window: {e:#}");
            window.activate_window();
        }
        #[cfg(target_os = "linux")]
        if cx.compositor_name() == "X11"
            && let Some(origin) = _placement.x11_client_origin
            && let Err(e) = x11::request_position(window, origin)
        {
            eprintln!("Cannot request saved X11 window position: {e:#}");
        }
        // A native close may destroy the window before on_app_quit. Remember the last normal
        // frame independently of the root view (switching hosts replaces that view). No disk
        // writes, serialization or work-area queries on the resize path.
        let sample = cx.new(|cx| {
            cx.observe_window_bounds(window, |latest: &mut Option<Sample>, w, cx| {
                if let Some(sample) = Sample::take(w, cx) {
                    *latest = Some(sample);
                }
            })
            .detach();
            Sample::take(window, cx)
        });
        cx.on_app_quit(move |cx| {
            if let Some(sample) = sample.read(cx)
                && let Some(saved) = sample.resolve(cx)
                && let Err(e) = write(&self.0, &saved)
            {
                eprintln!("Cannot save window frame {}: {e:#}", self.0.display());
            }
            std::future::ready(())
        })
        .detach();
    }
}

struct Sample {
    display: Option<DisplayId>,
    bounds: Rect,
    scale: f32,
}

impl Sample {
    fn take(w: &Window, cx: &App) -> Option<Self> {
        if w.is_fullscreen() || (!cfg!(target_os = "macos") && w.is_maximized()) {
            return None;
        }
        #[cfg(windows)]
        let bounds = win::frame(w)?;
        #[cfg(not(windows))]
        let bounds = w.bounds();
        if !valid(bounds) {
            return None;
        }
        // X11's PlatformDisplay describes the entire root, not an individual RandR monitor.
        // Don't re-enter GPUI's X11 client while it's delivering a configure event.
        let display = match cx.compositor_name() {
            "Wayland" | "X11" => None,
            _ => Some(w.display(cx)?.id()),
        };
        Some(Self {
            display,
            bounds,
            scale: w.scale_factor(),
        })
    }

    fn resolve(&self, cx: &App) -> Option<Saved> {
        if cx.compositor_name() == "Wayland" {
            // xdg-shell does not expose the window's global position or control its output.
            return Some(Saved {
                display: None,
                bounds: Rect::new(Point::default(), self.bounds.size),
            });
        }
        let screens = screens(cx, Some(self.scale));
        let screen = self
            .display
            .and_then(|id| screens.iter().find(|s| s.id == id))
            .or_else(|| {
                // The primary screen wins ties (including a disconnected, non-overlapping frame).
                screens.iter().rev().max_by_key(|s| {
                    let overlap = self.bounds.intersect(&s.work).size;
                    (f32::from(overlap.width).max(0.) * f32::from(overlap.height).max(0.)).to_bits()
                })
            })?;
        Some(Saved {
            display: screen.key.clone(),
            bounds: self.bounds - screen.work.origin,
        })
    }
}

fn write(path: &Path, saved: &Saved) -> Result<()> {
    let dir = path.parent().context("window frame path has no parent")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(tmp.as_file_mut(), saved)?;
    tmp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn saved_frame_round_trips_without_a_minimum_or_a_stale_screen_origin() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("work.toml"));
        let saved = Saved {
            display: Some("external".into()),
            bounds: rect(40., 30., 418., 230.),
        };
        write(&store.0, &saved)?;
        let read = store.read()?.unwrap();
        assert_eq!(read.display, saved.display);
        let new_work = rect(-1200., 25., 1150., 650.);
        assert_eq!(fit(Some(&read), new_work), rect(-1160., 55., 418., 230.));
        Ok(())
    }

    #[gpui::test]
    fn follows_monitor_identity_then_uses_primary_if_unplugged(cx: &mut gpui::TestAppContext) {
        let id = cx.update(|cx| cx.primary_display().unwrap().id());
        let screen = |key: &str, work| Screen {
            id,
            key: Some(key.to_owned()),
            work,
            open_offset: Point::default(),
            #[cfg(windows)]
            scale: 1.,
        };
        let screens = [
            screen("laptop", rect(0., 25., 900., 620.)),
            screen("external", rect(-2100., 0., 2100., 1200.)),
        ];
        let saved = Saved {
            display: Some("external".into()),
            bounds: rect(1500., 90., 550., 320.),
        };
        assert_eq!(
            Placement::restore(Some(&saved), &screens).bounds,
            rect(-600., 90., 550., 320.)
        );
        assert_eq!(
            Placement::restore(Some(&saved), &screens[..1]).bounds,
            rect(350., 115., 550., 320.)
        );
    }

    #[test]
    fn clips_oversized_dimensions_and_offscreen_edges_independently() {
        let work = rect(70., 32., 680., 460.);
        let restore = |bounds| {
            fit(
                Some(&Saved {
                    display: None,
                    bounds,
                }),
                work,
            )
        };
        assert_eq!(
            restore(rect(3000., -500., 5000., 380.)),
            rect(70., 32., 680., 380.)
        );
        assert_eq!(
            restore(rect(-40., 900., 200., 180.)),
            rect(70., 312., 200., 180.)
        );
        assert_eq!(restore(rect(0., 0., 5000., 2000.)), work);
        assert_eq!(fit(None, work), work);
    }
}
