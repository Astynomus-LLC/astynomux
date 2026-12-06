//! Built-in client frame palettes. Colors are opaque sRGB (`0xRRGGBB`),
//! independent of the rendering toolkit and of terminal content colors.
use crate::AgentState;
use serde::{Deserialize, Serialize};

macro_rules! frame_palette {
    ($($role:ident => $field:ident: $light:literal, $dark:literal;)+) => {
        #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
        #[serde(rename_all = "snake_case")]
        pub enum FrameRole { $($role),+ }

        impl FrameRole {
            pub const ALL: &[Self] = &[$(Self::$role),+];
            pub const NAMES: &[&str] = &[$(stringify!($field)),+];

            pub const fn name(self) -> &'static str {
                match self { $(Self::$role => stringify!($field)),+ }
            }

            pub fn named(name: &str) -> Option<Self> {
                match name { $(stringify!($field) => Some(Self::$role)),+, _ => None }
            }

            pub fn set(self, palette: &mut FramePalette, color: u32) {
                match self { $(Self::$role => palette.$field = color),+ }
            }
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct FramePalette { $(pub $field: u32),+ }

        impl FramePalette {
            pub const LIGHT: Self = Self { $($field: $light),+ };
            pub const DARK: Self = Self { $($field: $dark),+ };
        }
    };
}

//                              Light     Dark
frame_palette! {
    Canvas       => canvas:       0xf4f5f9, 0x171b23;
    Strip        => strip:        0xdde4e8, 0x282f38;
    Surface      => surface:      0xffffff, 0x343c47;
    Selected     => selected:     0xdce2e7, 0x303744;
    Rail         => rail:         0x252830, 0x10141c;
    RailInk      => rail_ink:     0xf9fbff, 0xeaf0f7;
    RailSelected => rail_selected: 0x46505b, 0x38414e;
    Edge         => edge:         0xc3cbd4, 0x525e6e;
    Ink          => ink:          0x20232a, 0xf2f5f8;
    Muted        => muted:        0x505762, 0xc5cdd8;
    Focus        => focus:        0x365992, 0xb3d1fc;
    Faint        => faint:        0x59616b, 0xafbac9;
    Accent       => accent:       0x524c80, 0xc4bdec;
    Teal         => teal:         0x21695e, 0x8ccabd;
    Working      => working:      0x345f8b, 0x94c2ef;
    Attention    => attention:    0x805710, 0xe6c16f;
    Done         => done:         0x30653e, 0x9dcca8;
    Blocked      => blocked:      0x704883, 0xcda8de;
    Error        => error:        0x9c3c40, 0xf3a4a5;
}

impl FramePalette {
    pub fn activity(&self, state: Option<AgentState>) -> (&'static str, u32) {
        match state {
            Some(AgentState::Working) => ("working", self.working),
            Some(AgentState::WaitingForInput) => ("waiting for input", self.attention),
            Some(AgentState::Done) => ("done", self.done),
            Some(AgentState::Blocked) => ("blocked", self.blocked),
            Some(AgentState::Error) => ("error", self.error),
            None => ("idle", self.muted),
        }
    }
}

/// Content defaults for clients painting a VT grid, not frame color overrides.
/// Extended indexed colors and explicit RGB are determined by the wire.
pub mod terminal {
    pub const BACKGROUND: u32 = 0x151d19;
    pub const INK: u32 = 0xcdd7ce;
    pub const CURSOR: u32 = INK;
    pub const ANSI: [u32; 16] = [
        0x29322d, 0xe68f93, 0x48db91, 0xdcbe73, 0x87b4e5, 0xbd85e8, 0x78c1bc, INK, 0x87918c,
        0xffa0a5, 0x60eda7, 0xf5d583, 0xa6cefb, 0xd59dfc, 0x97d9cf, 0xf2f5f3,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: u32) -> f64 {
        let linear = |shift| {
            let srgb = f64::from((color >> shift) & 255_u32) / 255.;
            if srgb <= 0.04045 {
                srgb / 12.92
            } else {
                ((srgb + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
    }

    #[test]
    fn built_in_labels_retain_wcag_aa_contrast_on_their_surfaces() {
        let readable = |fg, bg| {
            let (a, b) = (luminance(fg), luminance(bg));
            let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(contrast >= 4.5, "#{fg:06x} on #{bg:06x}: {contrast:.2}:1");
        };
        for c in [FramePalette::LIGHT, FramePalette::DARK] {
            readable(c.rail_ink, c.rail);
            readable(c.rail_ink, c.rail_selected);
            for bg in [c.canvas, c.strip, c.surface, c.selected] {
                for fg in [
                    c.ink,
                    c.muted,
                    c.faint,
                    c.focus,
                    c.accent,
                    c.teal,
                    c.working,
                    c.attention,
                    c.done,
                    c.blocked,
                    c.error,
                ] {
                    readable(fg, bg);
                }
            }
        }
    }
}
