//! The editor and runtime consume the same schema. Source spans only supply
//! locations: the JSONC parser is never the authority on accepted JSON syntax.
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use jsonc_parser::{ast::Value as Node, common::Ranged};
use jsonschema::{Validator, error::ValidationErrorKind as Kind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Diagnostic;
use crate::window_config::{
    LAYOUT_SCHEMA, MAX_LAYOUT, WindowLayout, parse_document, valid_reference,
};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Providers {
    pub(crate) panes: BTreeSet<String>,
    pub(crate) panels: BTreeSet<String>,
    /// Owning installation and exact executable generation of the last cut.
    #[serde(default)]
    pub(crate) sources: BTreeMap<String, (PathBuf, String)>,
}

static VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    jsonschema::validator_for(LAYOUT_SCHEMA.as_value())
        .expect("generated window layout schema must compile")
});

// Pointers here originate in the layout schema, not arbitrary object keys:
// additionalProperties points to its parent object and lists the keys separately.
fn node_at<'n, 't>(root: &'n Node<'t>, pointer: &str) -> Option<&'n Node<'t>> {
    let mut node = root;
    for segment in pointer.split('/').skip(1) {
        node = match node {
            Node::Object(object) => {
                &object
                    .properties
                    .iter()
                    .rev()
                    .find(|p| p.name.as_str() == segment)?
                    .value
            }
            Node::Array(array) => array.elements.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(node)
}

fn duplicate_fields(node: &Node<'_>, report: &mut impl FnMut(usize, String)) {
    match node {
        Node::Object(object) => {
            let mut seen = HashSet::new();
            for field in &object.properties {
                let name = field.name.as_str();
                if !seen.insert(name) {
                    report(
                        field.start(),
                        format!("Field {name:?} occurs more than once."),
                    );
                }
                duplicate_fields(&field.value, report);
            }
        }
        Node::Array(array) => {
            for value in &array.elements {
                duplicate_fields(value, report);
            }
        }
        _ => (),
    }
}

pub(crate) fn validate(
    path: &Path,
    text: &str,
    providers: &Providers,
) -> Result<WindowLayout, Vec<Diagnostic>> {
    validate_document(path, text, Some(providers))
}

/// A recovery copy was accepted when its providers were available. Recheck
/// its grammar, but not the volatile registry, before painting the fallback.
pub(crate) fn from_checkpoint(path: &Path, text: &str) -> Result<WindowLayout, Vec<Diagnostic>> {
    validate_document(path, text, None)
}

fn validate_document(
    path: &Path,
    text: &str,
    providers: Option<&Providers>,
) -> Result<WindowLayout, Vec<Diagnostic>> {
    if text.len() > MAX_LAYOUT {
        let line = 1 + text.as_bytes()[..MAX_LAYOUT]
            .iter()
            .filter(|b| **b == b'\n')
            .count();
        return Err(vec![Diagnostic::new(
            path,
            line,
            format!("Layout exceeds the {MAX_LAYOUT}-byte limit."),
        )]);
    }
    let value: Value = serde_json::from_str(text).map_err(|e| {
        vec![Diagnostic::new(
            path,
            e.line().max(1),
            format!("Invalid JSON: {e}"),
        )]
    })?;
    let errors: Vec<_> = VALIDATOR.iter_errors(&value).collect();
    let mut missing = Vec::new();
    if let Some(providers) = providers {
        for (field, kind, known) in [
            ("/pane_grid/panes", "pane", &providers.panes),
            ("/panels", "panel", &providers.panels),
        ] {
            if let Some(list) = value.pointer(field).and_then(Value::as_array) {
                for (i, item) in list.iter().enumerate() {
                    if let Some(name) = item
                        .as_str()
                        .filter(|s| valid_reference(s) && !known.contains(*s))
                    {
                        missing.push((field, i, kind, name));
                    }
                }
            }
        }
    }
    // Deserialize the authored bytes, not `value`: JSON objects in a Value
    // collapse repeated keys, but the real window document rejects them.
    let typed = parse_document::<WindowLayout>(text);
    if errors.is_empty()
        && missing.is_empty()
        && let Ok(layout) = typed
    {
        return Ok(layout);
    }

    let ast = jsonc_parser::parse_to_ast(text, &Default::default(), &Default::default())
        .map_err(|e| vec![Diagnostic::new(path, e.line_display(), e.to_string())])?
        .value
        .expect("nonempty JSON already parsed by serde");
    let newlines: Vec<_> = text.match_indices('\n').map(|(offset, _)| offset).collect();
    let mut findings = Vec::new();
    let mut report = |offset, message| {
        findings.push((1 + newlines.partition_point(|n| *n < offset), message));
    };
    duplicate_fields(&ast, &mut report);
    for error in errors {
        let pointer = error.instance_path().as_str();
        let node = node_at(&ast, pointer).unwrap_or(&ast);
        match error.kind() {
            Kind::AdditionalProperties { unexpected } => {
                for name in unexpected {
                    let offset = node
                        .as_object()
                        .and_then(|o| o.get(name))
                        .map_or(node.start(), Ranged::start);
                    report(
                        offset,
                        format!(
                            "Unknown field {name:?} in {}.",
                            if pointer.is_empty() {
                                "window layout"
                            } else {
                                pointer
                            }
                        ),
                    );
                }
            }
            Kind::UniqueItems => {
                let mut seen = HashSet::new();
                if let Some(items) = error.instance().as_array()
                    && let Some(array) = node.as_array()
                {
                    for (i, (item, location)) in items.iter().zip(&array.elements).enumerate() {
                        if !seen.insert(item) {
                            report(
                                location.start(),
                                format!("Duplicate entry {item} at {pointer}/{i}."),
                            );
                        }
                    }
                }
            }
            Kind::MaxItems { limit } => {
                let first_extra = node
                    .as_array()
                    .and_then(|a| a.elements.get(*limit as usize));
                report(
                    first_extra.map_or(node.start(), Ranged::start),
                    format!("{pointer} allows at most {limit} entries."),
                );
            }
            Kind::Required { property } => report(
                node.start(),
                format!(
                    "Missing required field {property} in {}.",
                    if pointer.is_empty() {
                        "window layout"
                    } else {
                        pointer
                    }
                ),
            ),
            Kind::AnyOf { .. } | Kind::Pattern { .. } | Kind::Not { .. }
                if pointer.starts_with("/panels/") || pointer.starts_with("/pane_grid/panes/") =>
            {
                let wildcard = if pointer.starts_with("/panels/") {
                    " or '*'"
                } else {
                    ""
                };
                report(
                    node.start(),
                    format!(
                        "Invalid surface reference in {pointer}; expected a portable owner.name{wildcard}."
                    ),
                );
            }
            _ => report(
                node.start(),
                format!(
                    "{}: {error}.",
                    if pointer.is_empty() {
                        "Window layout"
                    } else {
                        pointer
                    }
                ),
            ),
        }
    }
    for (field, index, kind, name) in missing {
        let node = node_at(&ast, field)
            .and_then(Node::as_array)
            .map(|a| &a.elements[index]);
        report(
            node.map_or(ast.start(), Ranged::start),
            format!("No active provider registers the {kind} {name:?} used at {field}/{index}."),
        );
    }
    if findings.is_empty()
        && let Err(e) = typed
    {
        findings.push((e.line().max(1), e.to_string()));
    }
    findings.sort_unstable();
    findings.dedup();
    Err(findings
        .into_iter()
        .map(|(line, message)| Diagnostic::new(path, line, message))
        .collect())
}
