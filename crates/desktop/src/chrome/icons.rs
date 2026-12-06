//! A single mask per icon and device scale in GPUI's sprite atlas. No icon
//! font, platform-specific glyph substitution, file lookup or remote assets.
use std::borrow::Cow;

use gpui::{AssetSource, SharedString, Svg, prelude::*, rgb, svg};

macro_rules! icons {
    ($($name:ident => $path:literal),+ $(,)?) => {
        #[derive(Clone, Copy)]
        pub(crate) enum Icon { $($name),+ }

        impl Icon {
            const fn key(self) -> &'static str {
                match self { $(Self::$name => concat!("icons/", stringify!($name), ".svg")),+ }
            }
        }

        const MASKS: &[(&str, &[u8])] = &[$((Icon::$name.key(), concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16"><path fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" d=""#,
            $path, r#""/></svg>"#
        ).as_bytes())),+];
    };
}

icons! {
    App => "M2 12.5 6.9 2.8h2.2L14 12.5M5 10h6M3.8 12.5h8.4",
    Terminal => "m2.5 4.5 3.5 3.5-3.5 3.5M8 11.5h4.5",
    Agent => "M2.5 5h11M5.7 5v7m4.6-7v7",
    Folder => "M1.5 4a1 1 0 0 1 1-1h3l2 2h6a1 1 0 0 1 1 1v6a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1z",
    File => "M3 2h6l4 4v8H3zM9 2v4h4",
    Copy => "M10 4V2H2v9h2m2-6h8v9H6z",
    Edit => "m2 13.7.8-3.8L10.7 2a1 1 0 0 1 1.4 0l1.9 1.9a1 1 0 0 1 0 1.4l-7.9 7.9zM9.4 3.3l3.3 3.3",
    Branch => "M5 5v5a3 3 0 0 0 3 3h2M5 1.5a1.7 1.7 0 1 1 0 3.4 1.7 1.7 0 1 1 0-3.4zM12 11.3a1.7 1.7 0 1 1 0 3.4 1.7 1.7 0 1 1 0-3.4z",
    Clock => "M8 1.8a6.2 6.2 0 1 0 0 12.4A6.2 6.2 0 0 0 8 1.8zM8 4v4l2.5 1.5",
    Settings => "m6.7 2 .4-1h1.8l.4 1 1.4.8 1.1-.2.9 1.5-.7.9.1 1.6 1.1.6v1.8l-1.1.5-.3 1.4.6 1-1.1 1.3-1.1-.3-1 .5-.4 1.1H7l-.5-1.1-1.3-.6-1.1.3-1-1.5.6-1-.5-1.2-1.1-.4V7.2l1.2-.6.3-1.3-.6-1 1.1-1.4 1.1.3zM8 5.7a2.3 2.3 0 1 0 0 4.6 2.3 2.3 0 0 0 0-4.6z",
    Plus => "M8 3v10M3 8h10",
    Search => "M7 2.3a4.7 4.7 0 1 0 0 9.4 4.7 4.7 0 1 0 0-9.4zM10.5 10.5l3.5 3.5",
    Monitor => "M1.5 3.5h13v8.2h-13zM8 12v2m-2.5 0h5",
    Browser => "M1.5 3h13v10h-13zM1.8 6h12.4M4 4.5h.3M6 4.5h.3",
    Close => "M4.5 4.5l7 7m0-7-7 7",
    ChevronDown => "m4 6 4 4 4-4",
    Users => "M6 2.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5zM1.5 13v-.8a4.5 4.5 0 0 1 9 0v.8M10.5 2.8a2.6 2.6 0 0 1 0 5M12 9a3.7 3.7 0 0 1 2.5 3.5v.5",
    Lightbulb => "M5.7 10.8c0-1.5-2-2.2-2-4.8a4.3 4.3 0 0 1 8.6 0c0 2.6-2 3.3-2 4.8zM6 13h4m-3 1.5h2",
}

pub(crate) struct IconAssets;

impl AssetSource for IconAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(MASKS
            .iter()
            .find(|(key, _)| *key == path)
            .map(|(_, data)| Cow::Borrowed(*data)))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(MASKS
            .iter()
            .filter(|(key, _)| key.starts_with(path))
            .map(|(key, _)| (*key).into())
            .collect())
    }
}

pub(crate) fn icon(glyph: Icon, color: u32) -> Svg {
    svg()
        .path(glyph.key())
        .size(super::ICON)
        .flex_none()
        .text_color(rgb(color))
}
