use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const API_VERSION: u32 = 1;
const MAX_ENTRIES: usize = 128;

#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    Exec,
    Network,
}

impl Permission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exec => "exec",
            Self::Network => "network",
        }
    }
}

pub(crate) fn valid_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= 48
        && bytes
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !matches!(id, "con" | "prn" | "aux" | "nul")
        && !matches!(
            bytes,
            [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
        )
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum View {
    Text {
        text: String,
    },
    Button {
        label: String,
        command: String,
        #[serde(default)]
        args: Value,
    },
    Row {
        children: Vec<View>,
    },
    Column {
        children: Vec<View>,
    },
    List {
        children: Vec<View>,
    },
    StatusChip {
        state: astynomux_client::AgentState,
    },
    #[serde(skip_deserializing)]
    RenderError {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Surface {
    pub title: String,
    pub view: View,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub title: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub title: String,
    pub colors: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    #[serde(skip)]
    pub title: String,
    pub pane: Option<String>,
    pub panels: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommandMenu {
    pub title: String,
    pub commands: Vec<String>,
}

/// An immutable cut for GPUI. References in a contribution are local names, never
/// action names, URLs, commands to spawn, or IDs in the daemon's pane tree.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Contributions {
    pub commands: BTreeMap<String, String>,
    pub keys: BTreeMap<String, String>,
    pub menus: BTreeMap<String, CommandMenu>,
    pub panels: BTreeMap<String, Surface>,
    pub panes: BTreeMap<String, Surface>,
    pub status: BTreeMap<String, Status>,
    pub themes: BTreeMap<String, Theme>,
    pub layouts: BTreeMap<String, Layout>,
}

fn title(s: &str) -> Result<()> {
    ensure!(
        !s.trim().is_empty() && s.len() <= 160 && !s.chars().any(char::is_control),
        "expected a nonblank, single-line title of at most 160 bytes"
    );
    Ok(())
}

fn insert<T>(map: &mut BTreeMap<String, T>, id: &str, v: T) -> Result<()> {
    ensure!(!map.contains_key(id), "already registered: {id}");
    map.insert(id.into(), v);
    Ok(())
}

impl View {
    fn check(&self, commands: Option<&BTreeMap<String, String>>) -> Result<()> {
        match self {
            Self::Text { text } => ensure!(text.len() <= 16384, "view text exceeds 16 KiB"),
            Self::Button { label, command, .. } => {
                title(label)?;
                ensure!(
                    valid_id(command) && commands.is_none_or(|cmds| cmds.contains_key(command)),
                    "unknown local button command: {command}"
                );
            }
            Self::StatusChip { .. } | Self::RenderError { .. } => {}
            Self::Row { children } | Self::Column { children } | Self::List { children } => {
                for child in children {
                    child.check(commands)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn from_value(
        value: Value,
        commands: Option<&BTreeMap<String, String>>,
    ) -> Result<Self> {
        // Bound the tree before recursive typed deserialization. Serde's enum/struct
        // visitors also accept positional arrays or externally tagged unit variants;
        // those aren't the documented JSON node and status shapes.
        fn shape(value: &Value, depth: usize, nodes: &mut usize) -> Result<()> {
            *nodes += 1;
            ensure!(
                depth <= 16 && *nodes <= 256,
                "view exceeds 16 levels or 256 nodes"
            );
            let kind = value.get("type").and_then(Value::as_str);
            ensure!(kind.is_some(), "expected a View object with a string type");
            if kind == Some("status_chip") {
                ensure!(
                    value.get("state").is_some_and(Value::is_string),
                    "expected a normalized agent state string"
                );
            }
            if let Some(children) = value.get("children").and_then(Value::as_array) {
                for child in children {
                    shape(child, depth + 1, nodes)?;
                }
            }
            Ok(())
        }
        shape(&value, 1, &mut 0)?;
        let view: Self = serde_json::from_value(value)?;
        view.check(commands)?;
        Ok(view)
    }
}

fn status_text(value: Value) -> Result<String> {
    let Value::String(text) = value else {
        bail!("expected status text")
    };
    ensure!(
        text.len() <= 512 && !text.chars().any(char::is_control),
        "status must be one line of at most 512 bytes"
    );
    Ok(text)
}

pub(super) const FRAME_ROLES: &[&str] = &[
    "canvas",
    "strip",
    "surface",
    "selected",
    "edge",
    "ink",
    "muted",
    "focus",
    "faint",
    "accent",
    "teal",
    "working",
    "attention",
    "done",
    "blocked",
    "error",
];

impl Contributions {
    pub(crate) fn register(
        &mut self,
        kind: &str,
        id: &str,
        label: &str,
        value: Value,
    ) -> Result<()> {
        ensure!(valid_id(id), "invalid local id: {id}");
        title(label)?;
        ensure!(
            self.commands.len()
                + self.menus.len()
                + self.panels.len()
                + self.panes.len()
                + self.status.len()
                + self.themes.len()
                + self.layouts.len()
                < MAX_ENTRIES,
            "too many contributions"
        );
        match kind {
            "command" => insert(&mut self.commands, id, label.to_owned()),
            "menu" => {
                ensure!(
                    value
                        .as_array()
                        .is_some_and(|v| (1..=MAX_ENTRIES).contains(&v.len())),
                    "expected an array of 1 to {MAX_ENTRIES} menu commands"
                );
                let commands = serde_json::from_value(value)?;
                insert(
                    &mut self.menus,
                    id,
                    CommandMenu {
                        title: label.into(),
                        commands,
                    },
                )
            }
            "panel" | "pane" | "renderer" => {
                let surface = Surface {
                    title: label.into(),
                    // Reserve the pane ID during registration. The instance replaces this
                    // initial tree before its first immutable snapshot is published.
                    view: if kind == "renderer" {
                        View::List { children: vec![] }
                    } else {
                        View::from_value(value, None)?
                    },
                };
                insert(
                    if kind == "panel" {
                        &mut self.panels
                    } else {
                        &mut self.panes
                    },
                    id,
                    surface,
                )
            }
            "status" => insert(
                &mut self.status,
                id,
                Status {
                    title: label.into(),
                    text: status_text(value)?,
                },
            ),
            "theme" => {
                let colors: BTreeMap<String, String> = serde_json::from_value(value)?;
                for (role, color) in &colors {
                    ensure!(
                        FRAME_ROLES.contains(&role.as_str()),
                        "unknown frame color: {role}"
                    );
                    ensure!(
                        color.len() == 7
                            && color.starts_with('#')
                            && color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit),
                        "expected #rrggbb for {role}"
                    );
                }
                insert(
                    &mut self.themes,
                    id,
                    Theme {
                        title: label.into(),
                        colors,
                    },
                )
            }
            "layout" => {
                let mut layout: Layout = serde_json::from_value(value)?;
                ensure!(layout.panels.len() <= MAX_ENTRIES, "too many layout panels");
                layout.title = label.into();
                insert(&mut self.layouts, id, layout)
            }
            _ => bail!("unknown contribution: {kind}"),
        }
    }

    pub(crate) fn bind(&mut self, chord: &str, command: &str) -> Result<()> {
        ensure!(
            matches!(
                chord.strip_prefix("ctrl-alt-").map(str::as_bytes),
                Some([b'a'..=b'v' | b'x'..=b'z' | b'0'..=b'9'])
            ),
            "expected an available ctrl-alt-LETTER or ctrl-alt-DIGIT shortcut"
        );
        ensure!(valid_id(command), "invalid local command id");
        insert(&mut self.keys, chord, command.into())
    }

    pub(crate) fn set(&mut self, kind: &str, id: &str, value: Value) -> Result<()> {
        match kind {
            "panel" | "pane" => {
                let surfaces = if kind == "panel" {
                    &mut self.panels
                } else {
                    &mut self.panes
                };
                let Some(surface) = surfaces.get_mut(id) else {
                    bail!("unknown {kind}: {id}")
                };
                surface.view = View::from_value(value, Some(&self.commands))?;
            }
            "status" => {
                let Some(status) = self.status.get_mut(id) else {
                    bail!("unknown status: {id}")
                };
                status.text = status_text(value)?;
            }
            _ => bail!("cannot publish to {kind}"),
        }
        Ok(())
    }

    /// Resolve forward references once after activation; never search another package.
    pub(crate) fn validate(&self) -> Result<()> {
        for command in self.keys.values() {
            ensure!(
                self.commands.contains_key(command),
                "unknown shortcut command: {command}"
            );
        }
        for menu in self.menus.values() {
            let mut seen = BTreeSet::new();
            for command in &menu.commands {
                ensure!(
                    self.commands.contains_key(command) && seen.insert(command),
                    "unknown or duplicate local menu command: {command}"
                );
            }
        }
        for surface in self.panels.values().chain(self.panes.values()) {
            surface.view.check(Some(&self.commands))?;
        }
        for layout in self.layouts.values() {
            ensure!(
                layout
                    .pane
                    .as_ref()
                    .is_none_or(|p| self.panes.contains_key(p)),
                "unknown layout pane"
            );
            let mut seen = BTreeSet::new();
            for panel in &layout.panels {
                ensure!(
                    self.panels.contains_key(panel) && seen.insert(panel),
                    "unknown or duplicate layout panel: {panel}"
                );
            }
        }
        Ok(())
    }
}
