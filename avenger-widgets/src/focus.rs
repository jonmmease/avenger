//! The keyboard focus of a [`Widgets`](crate::Widgets) tool, which the tool keeps itself, or
//! which its app keeps for one focus among the tool's widgets and the app's other parts.

/// The focus of a widget of a tool: the widget's index in the tool, and whether the focus came
/// from the keyboard, so the widget draws its focus ring.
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
    /// Whether the Tab key, while nothing has the focus, enters a cycle of the app's other
    /// parts before the cycle of the widgets, so the tool passes it on.
    fn tab_elsewhere(&self, app: &State) -> bool;
}
