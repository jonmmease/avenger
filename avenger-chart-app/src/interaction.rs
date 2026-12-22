//! Visual input never captures or consumes an event. In particular the SQL
//! press owner and the current CSS hover target may be different.
use crate::{
    events::key_name,
    focus::{Instance, KeyboardFocus},
    CHART_SCENE,
};
use avenger_app::app::Scenes;
use avenger_chart_eval::{Hit, InteractionScene};
use avenger_eventstream::{
    scene::SceneGraphEvent as Event,
    window::{Key, KeyId, MouseButton, NamedKey},
};
use avenger_geometry::rtree::SceneGraphRTree;

#[derive(Default)]
pub(crate) struct Interaction {
    bindings: Option<InteractionScene>,
    // Native tools can deliberately keep the pre-gesture dispatch tree.
    // Only those frames need separate picking geometry for visual feedback.
    visual_tree: Option<SceneGraphRTree>,
    pointer: Option<[f32; 2]>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    keys: Vec<(KeyId, String)>,
    pub dirty: bool,
    pub recheck: bool,
}
impl Interaction {
    pub fn install(&mut self, next: Option<InteractionScene>, scenes: &Scenes<'_>) {
        self.visual_tree = (next.is_some() && !scenes.is_current(CHART_SCENE))
            .then(|| scenes.visual_tree(CHART_SCENE));
        let tree = self
            .visual_tree
            .as_ref()
            .unwrap_or_else(|| scenes.tree(CHART_SCENE));
        self.pressed = self
            .pressed
            .as_ref()
            .and_then(|hit| next.as_ref()?.carry(self.bindings.as_ref()?, hit));
        self.hover = self.pointer.and_then(|at| next.as_ref()?.hit(tree, at));
        self.recheck = false;
        self.bindings = next;
        if self.bindings.is_none() {
            self.keys.clear();
        }
        self.dirty = self.hover.is_some() || self.pressed.is_some() || !self.keys.is_empty();
    }
    pub fn reposition(&mut self, at: Option<[f32; 2]>) {
        if self.pointer != at {
            self.pointer = at;
            self.recheck = self.bindings.is_some();
        }
    }

    pub fn blur(&mut self) {
        self.dirty |= !self.keys.is_empty();
        self.keys.clear();
    }
    pub fn input(
        &mut self,
        event: &Event,
        tree: &SceneGraphRTree,
        blocked: bool,
        keyboard: Option<&KeyboardFocus>,
    ) {
        let pointer = match event {
            Event::CursorLeft | Event::WindowFocused(false) => Some(None),
            Event::CursorMoved(_)
            | Event::MouseDown(_)
            | Event::MouseUp(_)
            | Event::MouseWheel(_) => Some(event.position().filter(|_| !blocked)),
            _ => None,
        };
        if let Some(position) = pointer {
            self.pointer = position;
        }
        let Some(css) = &self.bindings else { return };
        if pointer.is_some() {
            self.recheck = false;
            let hit = self
                .pointer
                .and_then(|at| css.hit(self.visual_tree.as_ref().unwrap_or(tree), at));
            self.dirty |= self.hover != hit;
            self.hover = hit;
        }
        match event {
            Event::MouseDown(p) if p.button == MouseButton::Left => {
                self.dirty |= self.pressed != self.hover;
                self.pressed = self.hover.clone();
            }
            Event::MouseUp(p) if p.button == MouseButton::Left => self.release_pointer(),
            Event::MouseCancel(_) => self.release_pointer(),
            Event::WindowFocused(false) => self.cancel(),
            Event::KeyPress(p) if p.key == Key::Named(NamedKey::Escape) => self.cancel(),
            Event::KeyPress(p) if !p.repeat => {
                if let Some(KeyboardFocus::Instance(owner)) = keyboard {
                    let name = key_name(p.key);

                    if css.activates(owner, &name) && !self.keys.iter().any(|(k, _)| *k == p.id) {
                        self.keys.push((p.id.clone(), name));
                        self.dirty = true;
                    }
                }
            }
            Event::KeyRelease(p) => {
                let len = self.keys.len();
                self.keys.retain(|(k, _)| *k != p.id);
                self.dirty |= len != self.keys.len();
            }
            _ => {}
        }
    }
    fn release_pointer(&mut self) {
        self.dirty |= self.pressed.take().is_some();
    }
    fn cancel(&mut self) {
        self.blur();
        self.release_pointer();
    }
    pub fn editor(&self, line: avenger_chart_eval::EditorLine) -> avenger_chart_eval::EditorLine {
        self.bindings
            .as_ref()
            .map_or(line, |scene| scene.editor(line))
    }
    pub fn outline(&self, owner: &Instance) -> Option<[f32; 4]> {
        self.bindings.as_ref()?.outline(owner)
    }
    pub fn paint(&mut self, scenes: &mut Scenes, keyboard: Option<&KeyboardFocus>) {
        if std::mem::take(&mut self.recheck) {
            let next = self.pointer.and_then(|p| {
                self.bindings.as_ref()?.hit(
                    self.visual_tree
                        .as_ref()
                        .unwrap_or_else(|| scenes.tree(CHART_SCENE)),
                    p,
                )
            });
            self.dirty |= self.hover != next;
            self.hover = next;
        }
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let Some(css) = &mut self.bindings else {
            return;
        };
        let owner = match keyboard {
            Some(KeyboardFocus::Instance(id)) => Some(id),
            _ => None,
        };
        css.repaint(
            scenes.paint(CHART_SCENE),
            self.hover.as_ref(),
            self.pressed.as_ref(),
            owner,
            self.keys.iter().map(|(_, name)| name.as_str()),
        );
    }
}
