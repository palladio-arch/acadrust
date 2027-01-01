//! Layer state and name scoping belong to an attachment, not to its geometry.

use std::collections::HashMap;
use std::sync::Arc;

use crate::document::HeaderVariables;
use crate::tables::{Layer, LineType};
use crate::types::Handle;
use crate::CadDocument;

pub(super) struct AttachmentLayers(HashMap<String, Layer>);

impl AttachmentLayers {
    pub(super) fn new(root: &CadDocument, doc: &CadDocument, block: &str) -> Self {
        Self(doc.layers.iter().filter(|layer| !shared_layer(&layer.name)).map(|layer| {
            let mut projected = layer.clone();
            if !layer.name.contains('|') {
                projected.name = format!("{block}|{}", layer.name);
            }
            let retained = root.layers.get(&projected.name)
                .filter(|row| root.header.retain_xref_visibility && row.flags.xref_dependent);
            // If the source replaces the host's layer, the host viewport's
            // freeze of that row no longer applies either.
            projected.handle = retained.map_or(Handle::NULL, |row| row.handle);
            if let Some(row) = retained {
                projected.flags.off = row.flags.off;
                projected.flags.frozen = row.flags.frozen;
                projected.color = row.color;
                projected.line_weight = row.line_weight;
                projected.transparency = row.transparency;
                projected.is_plottable = row.is_plottable;
            }
            (layer.name.to_ascii_lowercase(), projected)
        }).collect())
    }

    fn get(&self, name: &str) -> Option<&Layer> {
        self.0.get(&name.to_ascii_lowercase())
    }
}

pub(super) struct AttachmentScope<'a> {
    pub doc: &'a CadDocument,
    pub layers: Arc<AttachmentLayers>,
}

/// The tables a graphical property is read from. Scope zero is the root (or
/// the current prepared drawing for legacy compilation); a positive scope
/// identifies the attachment in which an inherited name was resolved.
#[derive(Clone, Copy)]
pub(super) struct Look<'a> {
    pub root: &'a CadDocument,
    pub display: &'a CadDocument,
    pub doc: &'a CadDocument,
    pub scopes: &'a [AttachmentScope<'a>],
}

impl<'a> Look<'a> {
    pub(super) fn scope(self) -> usize {
        self.scopes.len()
    }

    pub(super) fn header(self) -> &'a HeaderVariables {
        &self.display.header
    }

    pub(super) fn layer(self, scope: usize, name: &str) -> Option<&'a Layer> {
        if scope == 0 || shared_layer(name) {
            return self.root.layers.get(name);
        }
        self.scopes[scope - 1].layers.get(name).or_else(|| self.root.layers.get(name))
    }

    pub(super) fn line_type(self, scope: usize, name: &str) -> Option<&'a LineType> {
        if scope == 0 || ["ByLayer", "ByBlock", "Continuous"].iter().any(|n| name.eq_ignore_ascii_case(n)) {
            return self.root.line_types.get(name);
        }
        self.scopes[scope - 1].doc.line_types.get(name).or_else(|| self.root.line_types.get(name))
    }
}

fn shared_layer(name: &str) -> bool {
    name == "0" || name.eq_ignore_ascii_case("Defpoints")
}
