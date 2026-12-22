//! The keyboard focus of a [`Widgets`](crate::Widgets) tool, which the tool keeps itself, or
//! which its app keeps for one focus among the tool's widgets and the app's other parts.

use avenger_eventstream::window::{Key, KeyId, NamedKey};

/// The focus of a widget of a tool: the widget's index in the tool, and whether the focus shows,
/// so the widget draws its focus ring: the Tab key gave it, or a key was pressed while it held
/// it, as [`shows_focus`] tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WidgetFocus {
    pub widget: usize,
    pub visible: bool,
}

/// What holds the focus of an app, as its [`FocusHost`] tells the widgets tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostFocus {
    /// Nothing has the focus.
    Nothing,
    /// A widget of the tool has the focus.
    Widget(WidgetFocus),
    /// A part of the app outside the tool has the focus, so the tool passes on the keys.
    Elsewhere,
}

impl HostFocus {
    /// The focus of the widget that has the focus, if a widget of the tool has it.
    pub fn widget(self) -> Option<WidgetFocus> {
        match self {
            HostFocus::Widget(focus) => Some(focus),
            HostFocus::Nothing | HostFocus::Elsewhere => None,
        }
    }
}

/// An app that keeps the focus of its widgets tool, beside the focus of its other parts. The
/// tool reads the focus from the app, and asks the app to move it.
pub trait FocusHost<State>: Send + Sync {
    /// What holds the focus of `app`.
    fn focus(&self, app: &State) -> HostFocus;
    /// Gives the focus to a widget of the tool, or takes it from the tool's widgets with
    /// `None`.
    fn set(&self, app: &mut State, focus: Option<WidgetFocus>);
    /// Index of the destination widget, or None to leave the widget list.
    fn tab_widget(&self, app: &State, forward: bool) -> Option<usize>;

    /// The current owner did not receive the press for this repeat or release.
    fn canceled_key(&self, app: &State, key: &KeyId) -> bool;
}

/// Whether a press of `key` shows the keyboard focus that a press of the pointer gave, as the
/// `:focus-visible` of a browser shows it: every key but a modifier.
pub fn shows_focus(key: &Key) -> bool {
    use NamedKey::*;
    !matches!(key, Key::Named(Alt | CapsLock | Control | Shift | Super))
}
