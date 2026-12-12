//! Sample the last completed tick at each presentation time. The input
//! history advances even on ticks between samples, so a quick tap is visible.
use super::{cursor::Cursor, encoder::Encoder, host::Host, input::Driver, Video};
use avenger_color::ColorOrGradient::Color;
use avenger_common::{
    canvas::CanvasDimensions,
    cursor::CursorIcon,
    types::{TextAlign, TextBaseline},
};
use avenger_eventstream::window::{Key, NamedKey};
use avenger_scenegraph::{
    marks::{mark::SceneMark, rect::SceneRectMark, symbol::SceneSymbolMark, text::SceneTextMark},
    scene_graph::SceneGraph,
};
use avenger_style::ColorScheme;
use avenger_wgpu::canvas::{Canvas, CanvasConfig, PngCanvas};
use std::{
    collections::{hash_map::Entry, HashMap},
    sync::Arc,
};

#[derive(Default)]
struct History {
    rings: Vec<([f32; 2], f64)>,
    chord: Vec<Key>,
    released: Option<f64>,
}

#[derive(PartialEq, Debug)]
struct Cues {
    pointer: Option<([f32; 2], CursorIcon)>,
    rings: Vec<([f32; 2], f32)>,
    chord: Option<(String, f32)>,
}

impl History {
    fn update(&mut self, driver: &Driver, time: f64) {
        self.rings.retain(|(_, at)| time - *at < 0.35);
        self.rings.extend(driver.clicks.iter().map(|p| (*p, time)));
        let mut keys = Vec::new();
        for key in driver
            .modifiers
            .iter()
            .copied()
            .map(Key::Named)
            .chain(driver.held.iter().chain(&driver.presses).copied())
        {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        if !keys.is_empty() {
            // The release of a key can still carry its line modifier.
            if self.released.is_some()
                || !driver.presses.is_empty()
                || !driver.clicks.is_empty()
                || keys.iter().any(|key| !self.chord.contains(key))
            {
                self.chord = keys;
            }
            self.released = None;
        } else if !self.chord.is_empty() {
            let at = self.released.get_or_insert(time);
            if time - *at >= 0.65 {
                self.chord.clear();
            }
        }
    }

    fn sample(&self, time: f64, pointer: Option<([f32; 2], CursorIcon)>) -> Cues {
        let rings = self
            .rings
            .iter()
            .filter_map(|(position, at)| {
                let t = ((time - at) / 0.35) as f32;
                (t < 1.).then_some((*position, t))
            })
            .collect();
        let alpha = self
            .released
            .map_or(1., |at| ((at + 0.65 - time) / 0.15).clamp(0., 1.) as f32);
        let chord = (!self.chord.is_empty() && alpha > 0.).then(|| {
            let label = self
                .chord
                .iter()
                .map(|key| match key {
                    Key::Named(NamedKey::Super) => "Meta".to_string(),
                    Key::Named(k) => format!("{k:?}"),
                    Key::Character(c) => c.to_string(),
                })
                .collect::<Vec<_>>()
                .join(" + ");
            (label, alpha)
        });
        Cues {
            pointer,
            rings,
            chord,
        }
    }
}

impl Cues {
    fn decorate(&self, scene: &mut SceneGraph) {
        for &([x, y], t) in &self.rings {
            let radius = 20. - 16. * (1. - t).powi(2);
            for (gray, width, opacity) in [(1., 3., 0.50), (0., 1.3, 0.42)] {
                scene.marks.push(SceneMark::Symbol(SceneSymbolMark {
                    x: x.into(),
                    y: y.into(),
                    size: (4. * radius * radius).into(),
                    stroke_width: width.into(),
                    stroke: Color([gray, gray, gray, opacity * (1. - t)]).into(),
                    ..Default::default()
                }));
            }
        }
        if let Some((label, a)) = &self.chord {
            let w = label.chars().count() as f32 * 8. + 22.;
            let x = scene.width / 2.;
            let y = scene.height - 27.;
            scene.marks.push(SceneMark::Rect(SceneRectMark {
                x: (x - w / 2.).into(),
                y: (y - 12.).into(),
                width: Some(w.into()),
                height: Some(24.0.into()),
                corner_radius: 6.0.into(),
                fill: Color([0.065, 0.075, 0.1, 0.78 * a]).into(),
                stroke: Color([1., 1., 1., 0.35 * a]).into(),
                stroke_width: 1.0.into(),
                ..Default::default()
            }));
            scene.marks.push(SceneMark::Text(Arc::new(SceneTextMark {
                x: x.into(),
                y: y.into(),
                text: label.clone().into(),
                font_size: 13.0.into(),
                baseline: TextBaseline::Middle.into(),
                align: TextAlign::Center.into(),
                color: [1., 1., 1., *a].into(),
                ..Default::default()
            })));
        }
    }
}

struct Sample {
    scenes: Vec<Arc<SceneGraph>>,
    cues: Cues,
    image: image::RgbaImage,
}

impl Sample {
    fn matches(&self, scenes: &[Arc<SceneGraph>], cues: &Cues) -> bool {
        self.cues == *cues
            && self.scenes.len() == scenes.len()
            && self
                .scenes
                .iter()
                .zip(scenes)
                .all(|(a, b)| Arc::ptr_eq(a, b))
    }
}

pub(super) struct Recorder {
    canvas: PngCanvas,
    encoder: Encoder,
    history: History,
    cursors: HashMap<CursorIcon, Cursor>,
    scheme: ColorScheme,
    last: Option<Sample>,
    scale: f32,
    rate: u32,
    pub count: u64,
}

fn samples(tick: u64, fps: u32, rate: u32) -> u64 {
    ((tick as u128 + 1) * rate as u128).div_ceil(fps as u128) as u64
}

impl Recorder {
    pub async fn open(host: &Host, video: &Video, scheme: ColorScheme) -> Result<Self, String> {
        let rate = video.video_fps;
        let scale = video.video_scale;
        let dimensions = CanvasDimensions {
            size: host.target().app.size(),
            scale,
        };
        let (w, h) = (
            dimensions.to_physical_width(),
            dimensions.to_physical_height(),
        );
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return Err(format!("invalid recording size {w}x{h}"));
        }
        let config = CanvasConfig {
            images: Some(Arc::new(host.renderer.images.clone())),
            ..Default::default()
        };
        let mut canvas = PngCanvas::new(dimensions, config)
            .await
            .map_err(|e| format!("recording requires a GPU: {e}"))?;
        canvas.set_background(scheme.background_rgba());
        let encoder = Encoder::open(video, w, h)?;
        Ok(Self {
            canvas,
            encoder,
            history: History::default(),
            cursors: HashMap::new(),
            scheme,
            last: None,
            scale,
            rate,
            count: 0,
        })
    }

    pub async fn tick(&mut self, host: &Host, tick: u64, fps: u32) -> Result<(), String> {
        self.history.update(&host.driver, tick as f64 / fps as f64);
        let app = &host.target().app;
        let size = app.size();
        let pointer = host
            .driver
            .position
            .filter(|p| (0..2).all(|i| (0.0..size[i]).contains(&p[i])))
            .map(|p| (p, app.cursor()));
        while self.count < samples(tick, fps, self.rate) {
            let cues = self
                .history
                .sample(self.count as f64 / self.rate as f64, pointer);
            if !self
                .last
                .as_ref()
                .is_some_and(|s| s.matches(app.scenes(), &cues))
            {
                let mut scene = host.scene()?;
                cues.decorate(&mut scene);
                self.canvas
                    .set_scene(&scene, &host.renderer.engine)
                    .map_err(|e| e.to_string())?;
                let mut image = self.canvas.render().await.map_err(|e| e.to_string())?;
                if let Some(([x, y], icon)) = pointer {
                    let cursor = match self.cursors.entry(icon) {
                        Entry::Occupied(entry) => entry.into_mut(),
                        Entry::Vacant(entry) => {
                            entry.insert(Cursor::new(icon, self.scale, self.scheme)?)
                        }
                    };
                    cursor.draw(&mut image, x * self.scale, y * self.scale);
                }
                self.last = Some(Sample {
                    scenes: app.scenes().to_vec(),
                    cues,
                    image,
                });
            }
            self.encoder
                .write(self.last.as_ref().unwrap().image.as_raw())?;
            self.count += 1;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<(), String> {
        self.encoder.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sampling_includes_start_and_preserves_partial_last_frame() {
        assert_eq!(samples(0, 120, 30), 1);
        assert_eq!(samples(3, 120, 30), 1);
        assert_eq!(samples(4, 120, 30), 2);
        assert_eq!(samples(832, 120, 30), 209);
        assert_eq!(samples(2, 30, 60), 6);
    }
    #[test]
    fn a_quick_tap_and_two_pulses_survive_between_samples_and_clear() {
        let mut history = History::default();
        let mut driver = Driver::default();
        driver.modifiers.push(NamedKey::Shift);
        driver.presses.push(Key::Named(NamedKey::Space));
        driver.clicks.push([1., 2.]);
        history.update(&driver, 0.008);
        driver.begin();
        driver.clicks.push([4., 2.]);
        history.update(&driver, 0.016);
        let cues = history.sample(1. / 30., None);
        assert_eq!(cues.chord, Some(("Shift + Space".to_string(), 1.)));
        assert_eq!(cues.rings.len(), 2);
        assert_eq!(cues.rings[0].0, [1., 2.]);
        let fading = history.sample(0.6, None);
        assert!(fading.rings.is_empty());
        assert!(fading.chord.unwrap().1 < 1.);
        let clear = history.sample(0.7, None);
        assert!(clear.chord.is_none());
        let sample = Sample {
            scenes: vec![],
            cues: clear,
            image: image::RgbaImage::new(1, 1),
        };
        assert!(sample.matches(&[], &history.sample(1., None)));
        assert!(!sample.matches(&[], &history.sample(1., Some(([1., 2.], CursorIcon::Grab)))));
    }
}
