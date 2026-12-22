//! Turn one frame of a script line into the window events the chart normally receives.

use super::script::{Action, Input};
use avenger_eventstream::{scene::ModifiersState, window::*};

#[derive(Default)]
pub(super) struct Driver {
    pub position: Option<[f32; 2]>,
    pub held: Vec<Key>,
    pub modifiers: Vec<NamedKey>,
    pub clicks: Vec<[f32; 2]>,
    pub presses: Vec<Key>,
    start: Option<[f32; 2]>,
}

impl Driver {
    pub fn begin(&mut self) {
        self.modifiers.clear();
        self.clicks.clear();
        self.presses.clear();
    }

    fn position(&mut self, next: [f32; 2], size: [f32; 2], events: &mut Vec<WindowEvent>) {
        if self.position == Some(next) {
            return;
        }
        let inside = |p: [f32; 2]| (0..2).all(|i| (0.0..size[i]).contains(&p[i]));
        if inside(next) {
            if !self.position.is_some_and(inside) {
                events.push(WindowEvent::CursorEntered);
            }
            events.push(WindowEvent::CursorMoved(WindowCursorMoved {
                position: next,
            }));
        } else if self.position.is_none_or(inside) {
            events.push(WindowEvent::CursorLeft);
        }
        self.position = Some(next);
    }

    pub fn events(
        &mut self,
        input: &Input,
        frame: u64,
        frames: u64,
        size: [f32; 2],
    ) -> (ModifiersState, Vec<WindowEvent>) {
        let mut events = Vec::new();
        self.modifiers.extend(&input.modifiers);
        let active = |key| self.held.contains(&Key::Named(key)) || input.modifiers.contains(&key);
        let modifiers = ModifiersState {
            shift: active(NamedKey::Shift),
            control: active(NamedKey::Control),
            alt: active(NamedKey::Alt),
            meta: active(NamedKey::Super),
        };
        let pressed = |down| {
            if down {
                ElementState::Pressed
            } else {
                ElementState::Released
            }
        };
        let mouse = |button, down| {
            WindowEvent::MouseInput(WindowMouseInput {
                button,
                state: pressed(down),
            })
        };
        match &input.action {
            Action::Wait => {}
            Action::Leave => {
                self.position = None;
                events.push(WindowEvent::CursorLeft);
            }
            Action::Resize(size) => {
                events.push(WindowEvent::WindowResize(WindowResizeEvent { size: *size }))
            }
            Action::Move(to) => self.position(*to, size, &mut events),
            Action::TimedMove(to) => {
                if frame == 0 {
                    self.start = self.position;
                }
                let start = self.start.expect("validated pointer position");
                let t = (frame + 1) as f32 / frames as f32;
                let pos = if frame + 1 == frames {
                    *to
                } else {
                    std::array::from_fn(|i| start[i] + (to[i] - start[i]) * t)
                };
                self.position(pos, size, &mut events);
            }
            Action::Button(button, down) => {
                if *down {
                    self.clicks
                        .push(self.position.expect("validated pointer position"));
                }
                events.push(mouse(*button, *down));
            }
            Action::Click(pos, button) => {
                self.position(*pos, size, &mut events);
                let down = frame.is_multiple_of(2);
                if down {
                    self.clicks.push(*pos);
                }
                events.push(mouse(*button, down));
            }
            Action::Scroll(pos, [dx, dy]) => {
                self.position(*pos, size, &mut events);
                events.push(WindowEvent::MouseWheel(WindowMouseWheel {
                    delta: MouseScrollDelta::LineDelta(dx / frames as f32, dy / frames as f32),
                }));
            }
            action @ (Action::Key(..) | Action::Type(_)) => {
                let (key, down, typed) = match action {
                    Action::Key(key, down) => (*key, *down && frame == 0, false),
                    Action::Type(chars) => {
                        let key = match chars[frame as usize / 2] {
                            '\n' => Key::Named(NamedKey::Enter),
                            ' ' => Key::Named(NamedKey::Space),
                            c => Key::Character(c),
                        };
                        (key, frame.is_multiple_of(2), true)
                    }
                    _ => unreachable!(),
                };
                if !typed {
                    if down {
                        self.presses.push(key);
                        if !self.held.contains(&key) {
                            self.held.push(key);
                        }
                    } else {
                        self.held.retain(|k| *k != key);
                    }
                }
                let text = if down && (typed || !(modifiers.control || modifiers.meta)) {
                    match key {
                        Key::Character(c) => Some(c.to_string()),
                        Key::Named(NamedKey::Space) => Some(" ".into()),
                        Key::Named(NamedKey::Enter) => Some("\n".into()),
                        _ => None,
                    }
                } else {
                    None
                };
                events.push(WindowEvent::KeyboardInput(WindowKeyboardInput {
                    physical: None,
                    repeat: false,
                    key,
                    state: pressed(down),
                    text,
                }));
            }
        }
        (modifiers, events)
    }
}
