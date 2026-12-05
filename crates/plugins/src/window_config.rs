//! Versioned desktop window documents. These describe native surfaces; they
//! cannot open a session, navigate the browser, or execute plugin commands.

mod disk;
#[cfg(test)]
mod tests;

use std::{borrow::Cow, collections::BTreeSet, fmt, marker::PhantomData};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{
        DeserializeOwned, Error as _, MapAccess, Visitor,
        value::{MapAccessDeserializer, StrDeserializer},
    },
};

use crate::api::valid_id;
pub use disk::is_shipped_mod;
pub(crate) use disk::{ConfigFiles, ModScan, open_root, write_generated};

const DEFAULT: &str = "default";
pub(crate) const DEFAULT_JSON: &str = include_str!("window_config/default.json");
const MAX_PANELS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TabEdge {
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Flow {
    Row,
    Column,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Slot {
    Grid,
    Panels,
    Browser,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneGrid {
    #[serde(deserialize_with = "word")]
    pub axis: Flow,
    /// Each native surface appears exactly once. Empty optional slots collapse.
    #[serde(deserialize_with = "slot_order")]
    #[schemars(extend("uniqueItems" = true))]
    pub order: [Slot; 3],
}

/// Complete window arrangement, independent of the current session or harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WindowLayout {
    #[serde(deserialize_with = "version_one")]
    #[schemars(extend("const" = 1))]
    pub version: u32,
    #[serde(deserialize_with = "word")]
    pub sidebar: Side,
    #[serde(deserialize_with = "word")]
    pub tabs: TabEdge,
    #[serde(deserialize_with = "object")]
    pub pane_grid: PaneGrid,
    /// Ordered owner.panel references. Prefix mod owners with `mod:`; `*`
    /// expands remaining enabled mod panels. Unavailable references are inert.
    #[serde(deserialize_with = "panel_list")]
    #[schemars(schema_with = "panels_schema")]
    pub panels: Vec<String>,
}

// Serde structs also accept positional tuples and unit enums accept tagged
// objects. An editor's JSON Schema describes *objects* and *strings*, so do
// not accept those alternate encodings in window documents or selectors.
fn object<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Fields<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
        type Value = T;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object with named fields")
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Fields(PhantomData))
}

fn parse_document<T: DeserializeOwned>(text: &str) -> serde_json::Result<T> {
    let mut d = serde_json::Deserializer::from_str(text);
    let value = object(&mut d)?;
    d.end()?;
    Ok(value)
}

fn word<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<T, D::Error> {
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct Word<'a>(#[serde(borrow)] Cow<'a, str>);
    let word = Word::deserialize(d)?;
    T::deserialize(StrDeserializer::new(&word.0))
}

fn version_one<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let version = serde_json::Number::deserialize(d)?;
    // JSON Schema's const 1 includes equivalent JSON numbers such as 1.0.
    if version.as_f64() != Some(1.0) {
        return Err(D::Error::custom(format!(
            "unsupported window layout version {version}; expected 1"
        )));
    }
    Ok(1)
}

fn slot_order<'de, D: Deserializer<'de>>(d: D) -> Result<[Slot; 3], D::Error> {
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct NamedSlot(#[serde(deserialize_with = "word")] Slot);
    let order = <[NamedSlot; 3]>::deserialize(d)?.map(|slot| slot.0);
    if order[0] == order[1] || order[0] == order[2] || order[1] == order[2] {
        return Err(D::Error::custom(
            "pane_grid.order must contain grid, panels and browser once each",
        ));
    }
    Ok(order)
}

fn panel_list<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let panels = Vec::<String>::deserialize(d)?;
    if panels.len() > MAX_PANELS {
        return Err(D::Error::custom(format!(
            "panels exceeds {MAX_PANELS} selectors"
        )));
    }
    let mut seen = BTreeSet::new();
    for selector in &panels {
        if selector != "*"
            && !selector.split_once('.').is_some_and(|(owner, panel)| {
                valid_id(owner.strip_prefix("mod:").unwrap_or(owner)) && valid_id(panel)
            })
        {
            return Err(D::Error::custom(
                "expected a portable owner.panel, mod:owner.panel or * selector",
            ));
        }
        if !seen.insert(selector) {
            return Err(D::Error::custom(format!(
                "duplicate panel selector '{selector}'"
            )));
        }
    }
    Ok(panels)
}

fn panels_schema(_: &mut SchemaGenerator) -> Schema {
    // Use plain ECMA patterns + `not`, rather than lookaround (unsupported by
    // some editor regex engines). A device name is illegal on either side.
    let slug = "[a-z][a-z0-9-]{0,47}";
    let device = "(con|prn|aux|nul|com[1-9]|lpt[1-9])";
    json_schema!({
        "type": "array", "maxItems": MAX_PANELS, "uniqueItems": true,
        "items": {"anyOf": [
            {"const": "*"},
            {"type": "string", "pattern": format!(r"^(mod:)?{slug}\.{slug}$"),
             "not": {"pattern": format!(r"^(mod:)?{device}\.|\.{device}$|[^a-z0-9.:\-]")}}
        ]}
    })
}

impl Default for WindowLayout {
    fn default() -> Self {
        parse_document(DEFAULT_JSON).expect("embedded default layout must be valid")
    }
}

/// One committed catalog and presentation cut. No half-parsed layout reaches
/// the UI; an authored selector can be repaired while the previous cut paints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowLayouts {
    pub active: String,
    pub layout: WindowLayout,
    pub names: Vec<String>,
    pub shipped: Vec<String>,
}

impl Default for WindowLayouts {
    fn default() -> Self {
        Self {
            active: DEFAULT.into(),
            layout: WindowLayout::default(),
            names: vec![DEFAULT.into()],
            shipped: vec![DEFAULT.into()],
        }
    }
}
