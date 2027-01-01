//! Layer state and name scoping belong to an attachment, not to its geometry.

use std::collections::HashMap;
use std::sync::Arc;

use crate::document::HeaderVariables;
use crate::tables::{Layer, LineType};
use crate::CadDocument;

use super::xref::{attachment_layer_name, is_shared_layer, retain_layer_state, retained_layer, XrefSet};

pub(super) struct AttachmentLayers(HashMap<String, Layer>);

impl AttachmentLayers {
    pub(super) fn new(root: &CadDocument, doc: &CadDocument, block: &str) -> Self {
        Self(doc.layers.iter().filter(|layer| !is_shared_layer(&layer.name)).map(|layer| {
            let mut projected = layer.clone();
            let name = attachment_layer_name(block, &layer.name);
            if name != layer.name {
                projected.name = name.into_owned();
            }
            retain_layer_state(&mut projected, root);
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

/// The tables that own a line type and its complex marks.
#[derive(Clone, Copy, Debug)]
pub(super) enum LinetypeScope {
    Host,
    Attachment(usize),
    Legacy(usize),
}

/// The tables a graphical property is read from. Scope zero is the root (or
/// the current prepared drawing for legacy compilation); a positive scope
/// identifies the attachment in which an inherited name was resolved.
#[derive(Clone, Copy)]
pub(super) struct Look<'a> {
    pub root: &'a CadDocument,
    pub display: &'a CadDocument,
    pub scopes: &'a [AttachmentScope<'a>],
    pub legacy: Option<(&'a XrefSet, usize)>,
}

impl<'a> Look<'a> {
    pub(super) fn scope(self) -> usize {
        self.scopes.len()
    }

    pub(super) fn header(self) -> &'a HeaderVariables {
        &self.display.header
    }

    pub(super) fn layer(self, scope: usize, name: &str) -> Option<&'a Layer> {
        if scope == 0 || is_shared_layer(name) {
            return self.root.layers.get(name);
        }
        self.scopes[scope - 1].layers.get(name).or_else(|| self.root.layers.get(name))
    }

    pub(super) fn linetype_scope(self, scope: usize) -> LinetypeScope {
        match (self.legacy, scope) {
            (Some((_, id)), _) if id != 0 => LinetypeScope::Legacy(id),
            (_, 0) => LinetypeScope::Host,
            (_, id) => LinetypeScope::Attachment(id),
        }
    }

    pub(super) fn layer_linetype(self, scope: usize, name: &str) -> (LinetypeScope, &'a str) {
        let Some(layer) = self.layer(scope, name) else { return (LinetypeScope::Host, "Continuous"); };
        let scope = if is_shared_layer(name) || retained_layer(self.display, &layer.name).is_some() {
            LinetypeScope::Host
        } else {
            self.linetype_scope(scope)
        };
        (scope, &layer.line_type)
    }

    pub(super) fn linetype_doc(self, scope: LinetypeScope) -> &'a CadDocument {
        match scope {
            LinetypeScope::Host => self.display,
            LinetypeScope::Attachment(id) => self.scopes[id - 1].doc,
            LinetypeScope::Legacy(id) => self.legacy.expect("legacy linetype scope").0.doc(id),
        }
    }

    pub(super) fn line_type(self, scope: LinetypeScope, name: &str) -> Option<(LinetypeScope, &'a LineType)> {
        self.linetype_doc(scope).line_types.get(name).map(|row| (scope, row))
            .or_else(|| self.display.line_types.get(name).map(|row| (LinetypeScope::Host, row)))
    }
}

