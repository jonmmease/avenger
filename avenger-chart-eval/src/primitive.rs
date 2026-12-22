//! Shared internal host-primitive contract for evaluated interactive controls (`action`,
//! `listbox`, `text_input`).

use avenger_scenegraph::marks::mark::SceneMark;
use avenger_typst_label::LabelEngine;

use crate::{EvaluatedBox, Select, TextField};

/// The kind of host primitive attached to an [`EvaluatedBox`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimitiveKind {
    Action,
    Listbox,
    TextInput,
}

/// Shared evaluation-time metadata and static painting contract for host primitives.
pub(crate) trait HostPrimitive {
    fn disabled(&self) -> bool;
    fn paint_static(&self, engine: &LabelEngine) -> Vec<SceneMark>;
}

impl HostPrimitive for Select {
    fn disabled(&self) -> bool {
        self.disabled
    }

    fn paint_static(&self, _engine: &LabelEngine) -> Vec<SceneMark> {
        self.paint(
            self.rect,
            self.initial_scroll(self.rect[3]),
            usize::MAX,
            None,
            false,
        )
    }
}

impl HostPrimitive for TextField {
    fn disabled(&self) -> bool {
        self.disabled
    }

    fn paint_static(&self, engine: &LabelEngine) -> Vec<SceneMark> {
        self.paint_static(engine).unwrap_or_default()
    }
}

impl EvaluatedBox {
    /// Returns the host primitive kind carried by this box, if any.
    pub fn primitive_kind(&self) -> Option<PrimitiveKind> {
        if self.text_input.is_some() {
            Some(PrimitiveKind::TextInput)
        } else if self.listbox.is_some() {
            Some(PrimitiveKind::Listbox)
        } else if self.action.is_some() {
            Some(PrimitiveKind::Action)
        } else {
            None
        }
    }

    /// Returns whether the box's host primitive is disabled.
    pub fn is_disabled(&self) -> bool {
        if let Some(f) = &self.text_input {
            f.disabled()
        } else if let Some(l) = &self.listbox {
            l.disabled()
        } else if let Some(a) = &self.action {
            a.disabled
        } else {
            false
        }
    }
}
