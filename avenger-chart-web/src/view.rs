//! The JavaScript interface: `addFonts`, and `ChartView`, which runs the app of a chart in a
//! canvas, takes the canvas's DOM events, and draws through the page's one WebGPU device.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, VecDeque},
    rc::{Rc, Weak},
    sync::{Arc, Mutex},
};

use arrow::array::ArrayRef;
use avenger_app::app::{AvengerApp, Changes};
use avenger_chart::{events, ChangeMessage, Chart};
use avenger_chart_app::{
    Carry, ChartApp, ChartAppState, ChartChange, ChartUpdate, ChartUpdates, Fit, Reports,
    ScaleIdentity, SelectionFocus, TooltipReply, TooltipRequest, Views,
};
use avenger_common::{canvas::CanvasDimensions, time::Instant};
use avenger_eventstream::scene::ModifiersState;
use avenger_eventstream::window::{ElementState, WindowEvent, WindowResizeEvent};
use avenger_image::{ImageCache, ImageCacheOptions};
use avenger_selection::Clause;
use avenger_style::{ColorScheme, Sheet};
use avenger_typst_label::{LabelEngine, RegisteredFont};
use avenger_wgpu::{
    canvas::CanvasConfig,
    html_canvas::{BrowserGpu, HtmlCanvasCanvas},
};
use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use serde::Deserialize;
use serde_wasm_bindgen::{from_value, to_value};
use wasm_bindgen::{closure::Closure, prelude::*, JsCast};
use wasm_bindgen_futures::{future_to_promise, spawn_local, JsFuture};
use web_sys::{
    AddEventListenerOptions, ClipboardEvent, Event, EventTarget, FocusEvent, FocusOptions,
    HtmlCanvasElement, KeyboardEvent, MouseEvent, Node, PointerEvent, ResizeObserver,
    ResizeObserverEntry, TouchEvent, WheelEvent,
};

use crate::{
    events::frame_bytes,
    fonts::{label_engine, read_fonts},
    input::{self, Touches, Wheel},
    styles::{cascade, load, LoadedStyles, ProjectStyles},
    tooltip::params_bytes,
};

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r#"
/** The options of `ChartView.create`. */
export interface ViewOptions {
  /** Directory URL for relative image paths, resolved against document.baseURI. */
  imageBaseUrl?: string;
  /** Set to false to prevent image marks and raster tiles from making requests. */
  fetchImages?: boolean;
  /** The project's stylesheets, which style the chart after the base stylesheet. */
  styles?: ProjectStyles;
  /** The reader's color scheme, which sets the chart's background and its scheme's styles. */
  colorScheme?: "light" | "dark";
  /** Whether the canvas and the chart's own background are transparent, so the page shows
   * through, or filled with the scheme's background. */
  transparent?: boolean;
  /** When wheel events reach the chart: while its canvas has the focus, or always. */
  wheel?: "focus" | "always";
  /** Hears each change of the chart by its reader, after the view applies it. */
  onChange?: (change: ChartChange) => void;
  /** Which changes `onChange` hears: each one, such as each move of a brush's drag, or the
   * changes when a gesture settles, with the selections that the gesture wrote and the
   * variables that it set before it. */
  reports?: "every" | "settled";
  /** Hears the focus of the chart: the selection that is about to move, where the pointer rests
   * or presses, and no selection when the pointer rests elsewhere or leaves. A page that runs
   * the chart's queries gives it to their graph, which then answers the moves of the selection
   * from cells. */
  onFocus?: (focus: ChartFocus) => void;
  /** Hears the events of the chart, and starts their capture: after each input of the canvas,
   * the rows of the events that the chart captured, as the bytes of an Arrow IPC stream of one
   * batch, with the columns of the events of a document. A page that runs the chart's queries
   * gives each frame to their graph, when the graph reads the events. An input without a row
   * gives no frame. */
  onEvents?: (frame: Uint8Array) => void;
  /** Hears deferred custom tooltip requests (`null` cancels any pending request). */
  onTooltipRequest?: (request: TooltipRequest | null) => void;
  /** Whether the page leaves the height of the canvas free. The chart then lays out at the
   * width of the canvas and at the height that it needs at that width, and `onLayout` hears the
   * size, so that the page can give the canvas that height. By default, the chart lays out at
   * the width and the height of the canvas. */
  freeHeight?: boolean;
  /** Hears what the layout of the chart asks of its canvas, just before the first frame of the
   * layout draws: the height that the chart needs at the width of its canvas, and the width
   * that a chart wider than its canvas needs, so that an element can size the canvas by them.
   * The frame draws at the size that the canvas has after the call. */
  onLayout?: (layout: ChartLayout) => void;
}

/** A change of a chart by its reader: the bytes of its change message, which a server reads
 * with avenger-chart's `ChangeMessage` and `setState` applies, the names of the selections that
 * it wrote, the names of the variables that it set, whose values the bytes hold, the modes that
 * are on when it holds the modes, and whether its gesture ended. */
export interface ChartChange {
  bytes: Uint8Array;
  selections: string[];
  variables: string[];
  modes: string[] | null;
  settled: boolean;
}

/** The focus of a chart: the bytes of its focus message, which avenger-chart's `FocusMessage`
 * reads and a graph of avenger-query-web takes, and the name of the selection that is about to
 * move, or `null` when none is. */
export interface ChartFocus {
  bytes: Uint8Array;
  selection: string | null;
}

/** A deferred custom tooltip request emitted by the chart's tooltip presenter. */
export interface TooltipRequest {
  generation: number;
  slot: number;
  params?: Uint8Array;
}

/** What the layout of a chart asks of its canvas, in CSS pixels. */
export interface ChartLayout {
  /** The width of the canvas, with `height`. */
  width?: number;
  /** The height that the chart needs at the width of its canvas, whatever the height of the
   * canvas: of every chart with `freeHeight`, and otherwise of a chart of widgets alone. Absent
   * for a chart that takes the height of its canvas. */
  height?: number;
  /** The smallest width at which the chart lays out inside its canvas, while the canvas is
   * narrower than it or within a few pixels of it, as for a plot of a fixed width on a narrow
   * page. A page gives the canvas at least this width, in a container that scrolls sideways.
   * Absent while the chart fits with room. */
  minWidth?: number;
}

/** The parts of a chart's state that `state` writes. Each is `true` by default. */
export interface StateParts {
  /** The clauses of every selection. */
  selections?: boolean;
  /** The value of every variable. */
  variables?: boolean;
  /** The modes that are on, for a chart that declares modes. */
  modes?: boolean;
  /** The domains of the scales that a pan or a zoom moved. */
  views?: boolean;
}

/** The parts of a change message that `setState` applies, each `true` by default. `selections`
 * and `variables` also take the names of the selections and of the variables to apply. */
export interface ApplyParts {
  selections?: boolean | string[];
  variables?: boolean | string[];
  modes?: boolean;
  views?: boolean;
}

/** What a new chart of `setChart` carries over from the chart that it replaces. */
export interface UpdateOptions {
  /** The domains of the scales: fitted to the new rows, the old ones, or both. */
  fit?: "refit" | "keep" | "extend";
  /** The views of pans and zooms: kept, or dropped for the fitted domains. */
  views?: "keep" | "drop";
  /** The clauses of the selections: kept, or reset to the new chart's initial clauses. */
  selections?: "keep" | "reset";
  /**
   * The layout: held, so no strip around the plots is smaller than it was and the plots stay
   * where they are unless a strip needs more room, or refitted, so each strip takes the size of
   * its content, as for a new version of the chart.
   */
  layout?: "hold" | "refit";
}

/** A module-level or component-level default stylesheet carried in `ProjectStyles`. */
export interface ComponentStyle {
  module: string | null;
  component: string | null;
  isTool?: boolean;
  entry: string;
}

/** A project's stylesheets: the path of the entry stylesheet, optional component default
 * stylesheets, and the text of each stylesheet by its path relative to the project's root. */
export interface ProjectStyles {
  entry: string;
  components?: ComponentStyle[];
  files: Record<string, string>;
}

/** A diagnostic of a project's stylesheet, at a line and a column of its file, both from 1. */
export interface StyleDiagnostic {
  severity: "error" | "warning";
  message: string;
  file: string;
  line: number;
  column: number;
}
"#;

/// The options of `ChartView.create`, as `ViewOptions` declares them. Each is optional, so an
/// option that is missing, `undefined`, or `null` takes its default.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ViewOptions {
    image_base_url: Option<String>,
    fetch_images: Option<bool>,
    styles: Option<ProjectStyles>,
    color_scheme: Option<Scheme>,
    transparent: Option<bool>,
    wheel: Option<Wheel>,
    #[serde(with = "serde_wasm_bindgen::preserve")]
    on_change: JsValue,
    #[serde(with = "serde_wasm_bindgen::preserve")]
    on_focus: JsValue,
    #[serde(with = "serde_wasm_bindgen::preserve")]
    on_events: JsValue,
    #[serde(with = "serde_wasm_bindgen::preserve")]
    on_tooltip_request: JsValue,
    reports: Option<ReportsOption>,
    free_height: Option<bool>,
    #[serde(with = "serde_wasm_bindgen::preserve")]
    on_layout: JsValue,
    viewport_subscription: Option<ViewportSubscriptionOption>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ViewportSubscriptionOption {
    all: bool,
    ids: Vec<String>,
}

/// Which changes a view reports, as the page names them.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ReportsOption {
    Every,
    Settled,
}

/// The parts of `state`, as `StateParts` declares them.
#[derive(Deserialize)]
#[serde(default)]
struct StateParts {
    selections: bool,
    variables: bool,
    modes: bool,
    views: bool,
}

impl Default for StateParts {
    fn default() -> Self {
        Self {
            selections: true,
            variables: true,
            modes: true,
            views: true,
        }
    }
}

/// The parts of `setState`, as `ApplyParts` declares them.
#[derive(Deserialize)]
#[serde(default)]
struct ApplyParts {
    selections: NamedPart,
    variables: NamedPart,
    modes: bool,
    views: bool,
}

impl Default for ApplyParts {
    fn default() -> Self {
        Self {
            selections: NamedPart::All(true),
            variables: NamedPart::All(true),
            modes: true,
            views: true,
        }
    }
}

/// The selections or the variables that `setState` applies: all of them or none, or those of the
/// names.
#[derive(Deserialize)]
#[serde(untagged)]
enum NamedPart {
    All(bool),
    Names(Vec<String>),
}

impl NamedPart {
    fn takes(&self, name: &str) -> bool {
        match self {
            NamedPart::All(all) => *all,
            NamedPart::Names(names) => names.iter().any(|own| own == name),
        }
    }
}

/// The options of `setChart`, as `UpdateOptions` declares them.
#[derive(Default, Deserialize)]
#[serde(default)]
struct UpdateOptionsJs {
    fit: Option<FitOption>,
    views: Option<ViewsOption>,
    selections: Option<CarryOption>,
    layout: Option<LayoutOption>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum FitOption {
    Refit,
    Keep,
    Extend,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ViewsOption {
    Keep,
    Drop,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum CarryOption {
    Keep,
    Reset,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum LayoutOption {
    Hold,
    Refit,
}

/// A color scheme as the page names it, `"light"` or `"dark"`.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scheme {
    #[default]
    Light,
    Dark,
}

impl From<Scheme> for ColorScheme {
    fn from(scheme: Scheme) -> Self {
        match scheme {
            Scheme::Light => ColorScheme::Light,
            Scheme::Dark => ColorScheme::Dark,
        }
    }
}

#[wasm_bindgen(start)]
fn start() {
    console_error_panic_hook::set_once();
}

/// What the page shares among its views: the fonts that it added, the label engine of the
/// fonts, and the WebGPU device.
#[derive(Default)]
struct Page {
    fonts: RefCell<Vec<RegisteredFont>>,
    /// The engine of the fonts, with the number of fonts that it holds.
    engine: RefCell<Option<(usize, LabelEngine)>>,
    /// The promise of the device, which resolves once it opens, and the device then.
    gpu: RefCell<Option<Promise>>,
    device: RefCell<Option<BrowserGpu>>,
    /// The views by id, for the wakers of their apps, which must be `Send` and so name a view by
    /// its id.
    views: RefCell<HashMap<u32, Weak<View>>>,
    next_id: Cell<u32>,
}

thread_local! {
    static PAGE: Page = Page::default();
}

/// Adds the fonts of `file`, one TrueType, OpenType, or collection font, for the views made after
/// it. The module embeds no fonts, so a page adds the faces that `avenger-fonts` bundles first, in
/// their order, and its own fonts after them.
#[wasm_bindgen(js_name = addFonts)]
pub fn add_fonts(file: &[u8]) -> Result<(), JsError> {
    let fonts = read_fonts(file).map_err(JsError::new)?;
    PAGE.with(|page| page.fonts.borrow_mut().extend(fonts));
    Ok(())
}

/// The engine of the page's fonts, which the views share until the page adds fonts.
fn engine() -> LabelEngine {
    PAGE.with(|page| {
        let fonts = page.fonts.borrow();
        let mut engine = page.engine.borrow_mut();
        match &*engine {
            Some((count, engine)) if *count == fonts.len() => engine.clone(),
            _ => {
                let built = label_engine(fonts.clone());
                *engine = Some((fonts.len(), built.clone()));
                built
            }
        }
    })
}

/// The page's WebGPU device, which the first view opens.
async fn gpu() -> Result<BrowserGpu, JsValue> {
    let opening = PAGE.with(|page| {
        page.gpu
            .borrow_mut()
            .get_or_insert_with(|| {
                future_to_promise(async {
                    let gpu = BrowserGpu::new()
                        .await
                        .map_err(|error| JsError::new(&error.to_string()))?;
                    PAGE.with(|page| *page.device.borrow_mut() = Some(gpu));
                    Ok(JsValue::UNDEFINED)
                })
            })
            .clone()
    });
    JsFuture::from(opening).await?;
    Ok(PAGE.with(|page| page.device.borrow().clone().expect("the device opened")))
}

/// What a view's driver handles, in order.
enum Input {
    Event(WindowEvent),
    /// DOM inputs carry their own modifiers even if the canvas missed a key transition.
    WithModifiers(WindowEvent, ModifiersState),
    /// The app's waker asks for a refresh.
    Refresh,
    /// The canvas has a new size.
    Resize(Observed),
    /// A frame of the browser to draw in.
    Draw,
}

/// The size of a canvas as the page gives it: in CSS pixels, at the display's pixel ratio, and
/// the device pixels of its content box, where the browser tells them.
#[derive(Clone, Copy)]
struct Observed {
    size: [f32; 2],
    scale: f32,
    pixels: Option<[f32; 2]>,
}

impl Observed {
    /// The size of the drawing buffer of the canvas, in CSS pixels at the pixel ratio: the
    /// device pixels of its content box. A size in CSS pixels can round to a device pixel more
    /// or less than that box, where the box stands at a fraction of a pixel, and the browser
    /// then stretches each frame by that pixel, another way at each width.
    fn buffer(&self) -> [f32; 2] {
        match self.pixels {
            // Under display emulation Chromium can report the content box
            // in CSS pixels. Only use device pixels to correct rounding.
            Some(pixels) if (0..2).all(|i| (pixels[i] - self.size[i] * self.scale).abs() <= 1.) => {
                pixels.map(|length| length / self.scale)
            }
            _ => self.size,
        }
    }
}

/// The app of a chart, and the canvas that it draws in.
struct Core {
    app: AvengerApp<ChartAppState>,
    canvas: HtmlCanvasCanvas,
    max_texture: u32,
    /// The size of the canvas, as the page last gave it.
    observed: Observed,
    /// The size in CSS pixels and the pixel ratio of the drawing buffer. A new size clears the
    /// buffer, so the frame that draws into it takes the size.
    buffer: ([f32; 2], f32),
}

struct View {
    id: u32,
    mirror: RefCell<crate::access::Mirror>,
    canvas: HtmlCanvasElement,
    wheel: Wheel,
    updates: ChartUpdates,
    /// The changes that the app reported, which the driver passes to `on_change` after the step
    /// that made them. The app's callback must be `Send`, so it queues them here.
    changes: Arc<Mutex<Vec<ChartChange>>>,
    on_change: Option<Function>,
    /// The foci that the app reported, which the driver passes to `on_focus` before the changes
    /// of the step that made them, so a press tells its focus before its brush writes a clause.
    foci: Arc<Mutex<Vec<Option<SelectionFocus>>>>,
    on_focus: Option<Function>,
    /// The callback that hears the events of the app, and the rows that the app captured in
    /// the driver's last step, which the driver passes to it before the foci and the changes of
    /// the step. The app captures its events only for a view with the callback.
    on_events: Option<Function>,
    events: RefCell<Vec<events::Event>>,
    tooltip_requests: Arc<Mutex<Vec<Option<TooltipRequest>>>>,
    on_tooltip_request: Option<Function>,
    /// The callback that hears the content size and the smallest width of the app, and what it
    /// last heard.
    on_layout: Option<Function>,
    layout: Cell<Layout>,
    /// The state of the app after its last step, which `state()` reads while the driver holds the
    /// app.
    state: RefCell<State>,
    /// The project's stylesheet, loaded once, the color scheme, and whether the view is
    /// transparent, which a change of the stylesheet or of the scheme styles the chart with again.
    sheet: RefCell<Option<LoadedStyles>>,
    scheme: Cell<ColorScheme>,
    transparent: bool,
    /// The app and its canvas, which the driver takes while it awaits the app, and which
    /// `destroy` drops.
    core: RefCell<Option<Core>>,
    queue: RefCell<VecDeque<Input>>,
    driving: Cell<bool>,
    frame_requested: Cell<bool>,
    destroyed: Cell<bool>,
    touches: RefCell<Touches>,
    /// Keyboard entry synthesizes a Tab press. Blur can precede its release.
    entered: Cell<bool>,
    /// Whether a press is focusing the canvas, whose `focus` event is no entry of the Tab key.
    pressing: Cell<bool>,
    pointer_client: Cell<Option<([f64; 2], bool)>>,
    listeners: RefCell<Vec<Listener>>,
    observer: RefCell<Option<Observer>>,
}

/// What `state()` reads of an app: the clauses of each selection, the value of each variable,
/// the modes that are on, or none for a chart that declares no modes, whose state then turns off
/// no toggle of another chart, and the domain of each scale that a pan or a zoom moved, with the
/// layout of the app.
#[derive(Default)]
struct State {
    selections: BTreeMap<String, Vec<Clause>>,
    modes: Option<Vec<String>>,
    views: Vec<(ScaleIdentity, ArrayRef)>,
    layout: Layout,
    /// The keys that the chart keeps from the page, whose action the listener of `keydown`
    /// stops before the key reaches the chart.
    keys: avenger_chart_app::KeptKeys,
    popup: Option<[f32; 4]>,
    selected_text: String,
}

/// What the layout of an app asks of its canvas: the content size of the app, and the smallest
/// width at which its chart fits, while the canvas is narrower than it or near it.
#[derive(Clone, Copy, Default, PartialEq)]
struct Layout {
    size: Option<[f32; 2]>,
    min_width: Option<f32>,
}

impl Layout {
    /// Whether the layout asks its canvas for the size that `other` asks for: the same height
    /// and the same smallest width. The width of a layout is the width of its canvas, which the
    /// page gave, so a change of it asks nothing of the page.
    fn asks_as(&self, other: &Layout) -> bool {
        let height = |layout: &Layout| layout.size.map(|[_, height]| height);
        height(self) == height(other) && self.min_width == other.min_width
    }
}

impl State {
    fn of(view: &AvengerApp<ChartAppState>) -> Self {
        let app = view.state();
        Self {
            selections: (app.evaluator().selections().iter())
                .map(|(name, state)| (name.clone(), state.clauses.clone()))
                .collect(),
            layout: Layout {
                size: app.content_size(),
                min_width: app.min_width(),
            },
            modes: (!app.chart().message().modes.is_empty())
                .then(|| app.modes().into_iter().map(str::to_string).collect()),
            views: app.evaluator().scale_views(),
            keys: app.kept_keys(),
            popup: app.popup_bounds(),
            selected_text: view.copy_text().to_owned(),
        }
    }
}

/// The resize observer of a view's canvas, with the callback that it calls.
type Observer = (ResizeObserver, Closure<dyn FnMut(Array)>);

/// Retain the target so release removes listeners from the canvas and the document.
type Listener = (EventTarget, &'static str, Closure<dyn FnMut(Event)>);

/// A chart in a canvas, with the tools that the chart declares. `free()` removes the view's
/// listeners and its resize observer, and frees its GPU resources.
#[wasm_bindgen]
pub struct ChartView {
    view: Rc<View>,
    diagnostics: JsValue,
}

#[wasm_bindgen]
impl ChartView {
    /// Decodes the chart message `bytes`, builds its app at the canvas's CSS size and the
    /// display's pixel ratio, and draws it into `canvas`, with the fonts that the page added.
    /// `options` gives the project's `styles`, the `colorScheme`, light by default, whether the
    /// view is `transparent`, and `wheel`, `"focus"` by default or `"always"`. Rejects with the
    /// decoder's error for an invalid message, and when the browser does not support WebGPU.
    pub async fn create(
        canvas: HtmlCanvasElement,
        bytes: Vec<u8>,
        #[wasm_bindgen(unchecked_optional_param_type = "ViewOptions")] options: Option<Object>,
    ) -> Result<ChartView, JsValue> {
        let chart = Chart::from_bytes(bytes).map_err(|error| JsError::new(&error.to_string()))?;
        let options: ViewOptions = match options {
            Some(options) => from_value(options.into())?,
            None => ViewOptions::default(),
        };
        let scheme = ColorScheme::from(options.color_scheme.unwrap_or_default());
        let transparent = options.transparent.unwrap_or_default();
        let (sheet, diagnostics) = match &options.styles {
            Some(project) => {
                let (sheet, diagnostics) = load(project);
                (Some(sheet), diagnostics)
            }
            None => (None, Vec::new()),
        };
        let engine = engine();
        let gpu = gpu().await?;
        let styles = cascade(sheet.as_ref(), scheme, transparent);

        let size = css_size(&canvas);
        let dimensions = fit(size, pixel_ratio(), gpu.max_texture_dimension());
        let updates = ChartUpdates::new();
        updates.set_preferences(scheme.preferences());
        let on_events = options.on_events.dyn_into::<Function>().ok();
        updates.capture_events(on_events.is_some());
        let viewport_subscription = match options.viewport_subscription {
            Some(opt) if opt.all => avenger_chart::events::ViewportSubscription::All,
            Some(opt) if !opt.ids.is_empty() => {
                avenger_chart::events::ViewportSubscription::Ids(opt.ids.into_iter().collect())
            }
            _ => avenger_chart::events::ViewportSubscription::None,
        };
        updates.set_viewport_subscription(viewport_subscription.clone());
        let changes = Arc::new(Mutex::new(Vec::new()));
        let heard = changes.clone();
        let foci = Arc::new(Mutex::new(Vec::new()));
        let focused = foci.clone();
        let tooltip_requests = Arc::new(Mutex::new(Vec::new()));
        let tooltip_requested = tooltip_requests.clone();
        let reports = match options.reports {
            Some(ReportsOption::Settled) => Reports::Settled,
            Some(ReportsOption::Every) | None => Reports::Every,
        };
        // The images of marks and the raster tiles of geo plots load through a cache of the
        // view, with the browser's `fetch`, so the browser's own cache keeps them for the page's
        // other views.
        let image_base_url = match options.image_base_url {
            None => None,
            Some(base) => {
                let document = canvas
                    .base_uri()?
                    .ok_or_else(|| JsError::new("missing document base URI"))?;
                let url = web_sys::Url::new_with_base(&base, &document)?;
                let path = url.pathname();
                if !path.ends_with('/') {
                    url.set_pathname(&format!("{path}/"));
                }
                url.set_search("");
                url.set_hash("");
                Some(url.href())
            }
        };
        let app = ChartApp::new(chart, styles, engine)
            .size(size)
            .pixel_ratio(pixel_ratio())
            .viewport_subscription(viewport_subscription)
            .free_height(options.free_height.unwrap_or_default());
        let app = if options.fetch_images.unwrap_or(true) {
            app.images(ImageCache::with_options(ImageCacheOptions {
                image_base_url,
                ..Default::default()
            }))
        } else {
            app
        };
        let app = app
            .updates(&updates)
            .reports(reports)
            .on_change(move |change| {
                if let Ok(mut changes) = heard.lock() {
                    changes.push(change.clone());
                }
            })
            .on_focus(move |focus| {
                if let Ok(mut foci) = focused.lock() {
                    foci.push(focus.cloned());
                }
            })
            .on_tooltip_request(move |request| {
                if let Ok(mut pending) = tooltip_requested.lock() {
                    pending.push(request);
                }
            })
            .build()
            .await
            .map_err(|error| JsError::new(&error.to_string()))?;
        let config = CanvasConfig {
            images: app.images(),
            ..Default::default()
        };
        let html_canvas = HtmlCanvasCanvas::new(&gpu, canvas.clone(), dimensions, config)
            .map_err(|error| JsError::new(&error.to_string()))?;

        let id = PAGE.with(|page| {
            let id = page.next_id.get();
            page.next_id.set(id + 1);
            id
        });
        let view = Rc::new(View {
            id,
            mirror: RefCell::default(),
            canvas: canvas.clone(),
            wheel: options.wheel.unwrap_or_default(),
            updates,
            changes,
            on_change: options.on_change.dyn_into::<Function>().ok(),
            foci,
            on_focus: options.on_focus.dyn_into::<Function>().ok(),
            on_events,
            events: RefCell::default(),
            tooltip_requests,
            on_tooltip_request: options.on_tooltip_request.dyn_into::<Function>().ok(),
            on_layout: options.on_layout.dyn_into::<Function>().ok(),
            layout: Cell::new(Layout::default()),
            state: RefCell::new(State::of(&app)),
            sheet: RefCell::new(sheet),
            scheme: Cell::new(scheme),
            transparent,
            core: RefCell::new(Some(Core {
                app,
                canvas: html_canvas,
                max_texture: gpu.max_texture_dimension(),
                observed: Observed {
                    size,
                    scale: dimensions.scale,
                    pixels: None,
                },
                buffer: (dimensions.size, dimensions.scale),
            })),
            queue: RefCell::default(),
            driving: Cell::new(false),
            frame_requested: Cell::new(false),
            destroyed: Cell::new(false),
            touches: RefCell::default(),
            entered: Cell::new(false),
            pressing: Cell::new(false),
            pointer_client: Cell::new(None),
            listeners: RefCell::default(),
            observer: RefCell::default(),
        });
        PAGE.with(|page| page.views.borrow_mut().insert(id, Rc::downgrade(&view)));
        if let Some(core) = &mut *view.core.borrow_mut() {
            core.app.waker().set_notify(move || wake(id));
            let changes = Changes {
                scenes: (0..core.app.scenes().len()).collect(),
                ..Default::default()
            };
            if install(&view, core, changes) {
                request_frame(&view);
            }
        }
        prepare_canvas(&canvas)?;
        listen(&view)?;
        observe(&view)?;
        // A refresh that the app asked for while it built waits without a notice.
        push(&view, Input::Refresh);
        Ok(ChartView {
            view,
            diagnostics: to_value(&diagnostics)?,
        })
    }

    /// The diagnostics of the project's stylesheets: objects with `severity`, `message`, `file`,
    /// `line`, and `column`.
    #[wasm_bindgen(getter, unchecked_return_type = "StyleDiagnostic[]")]
    pub fn diagnostics(&self) -> JsValue {
        self.diagnostics.clone()
    }

    /// Replaces the chart with the chart message `bytes`. By default it fits each scale to the
    /// new rows, keeps the views of the scales and the selections where the new chart has the
    /// same structure, and holds the layout; `options` says otherwise, with `fit`, `views`,
    /// `selections`, and `layout`. Throws the decoder's error for an invalid message.
    #[wasm_bindgen(js_name = setChart)]
    pub fn set_chart(
        &self,
        bytes: Vec<u8>,
        #[wasm_bindgen(unchecked_optional_param_type = "UpdateOptions")] options: Option<Object>,
    ) -> Result<(), JsValue> {
        let chart = Chart::from_bytes(bytes).map_err(|error| JsError::new(&error.to_string()))?;
        let options: UpdateOptionsJs = match options {
            Some(options) => from_value(options.into())?,
            None => UpdateOptionsJs::default(),
        };
        let mut update = ChartUpdate::new(chart);
        if let Some(fit) = options.fit {
            update = update.fit(match fit {
                FitOption::Refit => Fit::Refit,
                FitOption::Keep => Fit::Keep,
                FitOption::Extend => Fit::Extend,
            });
        }
        if let Some(views) = options.views {
            update = update.views(match views {
                ViewsOption::Keep => Views::Keep,
                ViewsOption::Drop => Views::Drop,
            });
        }
        if let Some(carry) = options.selections {
            update = update.selections(match carry {
                CarryOption::Keep => Carry::Keep,
                CarryOption::Reset => Carry::Reset,
            });
        }
        if let Some(layout) = options.layout {
            update = update.layout(match layout {
                LayoutOption::Hold => avenger_chart_app::Layout::Hold,
                LayoutOption::Refit => avenger_chart_app::Layout::Refit,
            });
        }
        self.view.updates.send(update);
        Ok(())
    }

    /// The bytes of a change message of the chart's state: the clauses of each of its selections,
    /// the value of each of its variables, the modes that are on, and the domain of each scale
    /// that a pan or a zoom moved, or the parts of `parts`. `setState` applies it, such as to the view of the same chart after a
    /// reload. A chart that declares no modes gives no modes. It reads the state after the view's
    /// last step, so a call that changes the state shows in it once the view has applied it.
    pub fn state(
        &self,
        #[wasm_bindgen(unchecked_optional_param_type = "StateParts")] parts: Option<Object>,
    ) -> Result<Uint8Array, JsValue> {
        let parts: StateParts = match parts {
            Some(parts) => from_value(parts.into())?,
            None => StateParts::default(),
        };
        let state = self.view.state.borrow();
        let change = ChartChange {
            selections: match parts.selections {
                true => (state.selections.iter())
                    .map(|(name, clauses)| (name.clone(), clauses.clone()))
                    .collect(),
                false => Vec::new(),
            },
            modes: state.modes.clone().filter(|_| parts.modes),
            domains: match parts.views {
                true => state.views.clone(),
                false => Vec::new(),
            },
            settled: true,
            ..ChartChange::default()
        };
        let bytes = (change.to_message())
            .and_then(|message| Ok(message.to_bytes()?))
            .map_err(|error| JsError::new(&error.to_string()))?;
        Ok(Uint8Array::from(&bytes[..]))
    }

    /// Applies a change message, such as `state()` or an `onChange` change, or the parts of it
    /// that `parts` names. Each selection that it holds takes its clauses, with the resolution that
    /// the chart gives the selection, and one without clauses clears. Each variable that it holds
    /// takes its value, when the value has the type of the variable. Its modes, when it holds
    /// them, turn on and turn off the chart's other toggles. Each scale whose domain it holds shows
    /// that domain, as a pan or a zoom leaves it. What the message does not hold stays as it is,
    /// and a selection, a variable, a mode, or a scale that the chart does not declare is left
    /// out, so a page can send one chart's changes to another. Throws for bytes that are not a change message of
    /// this format version.
    #[wasm_bindgen(js_name = setState)]
    pub fn set_state(
        &self,
        bytes: Vec<u8>,
        #[wasm_bindgen(unchecked_optional_param_type = "ApplyParts")] parts: Option<Object>,
    ) -> Result<(), JsValue> {
        let parts: ApplyParts = match parts {
            Some(parts) => from_value(parts.into())?,
            None => ApplyParts::default(),
        };
        let error = |error: String| JsValue::from(JsError::new(&error));
        let message = ChangeMessage::from_bytes(bytes).map_err(|e| error(e.to_string()))?;
        let change = ChartChange::from_message(&message).map_err(|e| error(e.to_string()))?;
        for (name, clauses) in change.selections {
            if parts.selections.takes(&name) {
                self.view.updates.set_clauses(&name, clauses);
            }
        }
        if let (Some(on), true) = (change.modes, parts.modes) {
            self.view.updates.set_modes_on(on);
        }
        if parts.views && !change.domains.is_empty() {
            self.view.updates.set_views(change.domains);
        }
        Ok(())
    }

    /// Updates which laid-out elements emit `type = 'viewport'` rows via `onEvents`.
    #[wasm_bindgen(js_name = setViewportSubscription)]
    pub fn set_viewport_subscription(&self, all: bool, ids: Option<Vec<String>>) {
        let subscription = if all {
            avenger_chart::events::ViewportSubscription::All
        } else if let Some(ids) = ids.filter(|ids| !ids.is_empty()) {
            avenger_chart::events::ViewportSubscription::Ids(ids.into_iter().collect())
        } else {
            avenger_chart::events::ViewportSubscription::None
        };
        self.view.updates.set_viewport_subscription(subscription);
    }

    /// Clears the selection `name`, as a click outside a brush does.
    #[wasm_bindgen(js_name = clearSelection)]
    pub fn clear_selection(&self, name: String) {
        self.view.updates.set_clauses(&name, Vec::new());
    }

    /// Returns every scale to its fit, as a double click does.
    #[wasm_bindgen(js_name = resetViews)]
    pub fn reset_views(&self) {
        self.view.updates.reset_views();
    }

    /// Refits the layout: each strip around the plots takes the size of its content. Between
    /// refits the view holds its layout, so its plots stay still while the content around them
    /// changes. The view refits by itself when its canvas changes its size, when its style inputs
    /// change, and when a double click returns its last plot home.
    #[wasm_bindgen(js_name = refitLayout)]
    pub fn refit_layout(&self) {
        self.view.updates.refit_layout();
    }

    /// Turns the chart's mode `name` on or off, as a mode widget does.
    #[wasm_bindgen(js_name = setMode)]
    pub fn set_mode(&self, name: String, on: bool) {
        self.view.updates.set_mode(name, on);
    }

    /// Delivers a deferred custom tooltip reply without rebuilding the base chart layer.
    #[wasm_bindgen(js_name = setTooltipReply)]
    pub fn set_tooltip_reply(
        &self,
        generation: f64,
        slot: u32,
        chart: Option<Vec<u8>>,
        error: Option<String>,
    ) {
        if !generation.is_finite() || generation < 0.0 {
            return;
        }
        let result = match chart {
            Some(bytes) => Chart::from_bytes(bytes)
                .map(Some)
                .map_err(|error| error.to_string()),
            None => match error {
                Some(message) => Err(message),
                None => Ok(None),
            },
        };
        self.view.updates.send_tooltip(TooltipReply {
            generation: generation as u64,
            slot,
            result,
        });
    }

    /// Styles the chart with the project's stylesheets `styles`, or with the base stylesheet
    /// alone for `null`, and keeps its views and selections. Returns the diagnostics of the
    /// stylesheets.
    #[wasm_bindgen(js_name = setStyles, unchecked_return_type = "StyleDiagnostic[]")]
    pub fn set_styles(
        &self,
        #[wasm_bindgen(unchecked_param_type = "ProjectStyles | null")] styles: JsValue,
    ) -> Result<JsValue, JsValue> {
        let (sheet, diagnostics) = match from_value::<Option<ProjectStyles>>(styles)? {
            Some(project) => {
                let (sheet, diagnostics) = load(&project);
                (Some(sheet), diagnostics)
            }
            None => (None, Vec::new()),
        };
        *self.view.sheet.borrow_mut() = sheet;
        self.view.restyle();
        Ok(to_value(&diagnostics)?)
    }

    /// Draws the chart for a reader who prefers the color scheme `scheme`, `"light"` or `"dark"`:
    /// its background and the styles of the scheme. Keeps its views and selections.
    #[wasm_bindgen(js_name = setColorScheme)]
    pub fn set_color_scheme(
        &self,
        #[wasm_bindgen(unchecked_param_type = "\"light\" | \"dark\"")] scheme: JsValue,
    ) -> Result<(), JsValue> {
        let scheme = ColorScheme::from(from_value::<Scheme>(scheme)?);
        if scheme != self.view.scheme.replace(scheme) {
            self.view.updates.set_preferences(scheme.preferences());
            self.view.restyle();
        }
        Ok(())
    }
}

/// A view that JavaScript frees releases its canvas, so the canvas calls no freed listener.
impl Drop for ChartView {
    fn drop(&mut self) {
        self.view.release();
    }
}

impl View {
    /// Removes the listeners and the resize observer, and drops the app and its GPU resources.
    fn release(&self) {
        if self.destroyed.replace(true) {
            return;
        }
        self.mirror.borrow_mut().clear(&self.canvas);
        for (target, kind, callback) in self.listeners.take() {
            let _ = target.remove_event_listener_with_callback_and_bool(
                kind,
                callback.as_ref().unchecked_ref(),
                kind == "scroll",
            );
        }
        if let Some((observer, _)) = self.observer.take() {
            observer.disconnect();
        }
        self.queue.borrow_mut().clear();
        // A driver that awaits the app holds the core, and drops it when it returns.
        drop(self.core.take());
        PAGE.with(|page| page.views.borrow_mut().remove(&self.id));
    }

    /// Styles the chart again with its stylesheet, its scheme, and its transparency.
    fn restyle(&self) {
        let sheet = self.sheet.borrow();
        let cascade = cascade(sheet.as_ref(), self.scheme.get(), self.transparent);
        self.updates.send(ChartUpdate::styles(cascade));
    }
}

/// The color that a view's canvas clears to: none for a transparent view, so the page shows
/// through, and the background of `scheme` otherwise, as the CLI's images of one scheme have.
fn canvas_background(scheme: ColorScheme, transparent: bool) -> [f32; 4] {
    match transparent {
        true => [0.0; 4],
        false => scheme.background_rgba(),
    }
}

/// The canvas's size in its own CSS pixels, which a CSS transform of the page does not change, or
/// the default size of a canvas before the page lays it out.
fn css_size(canvas: &HtmlCanvasElement) -> [f32; 2] {
    shown_size(canvas).unwrap_or([300.0, 150.0])
}

/// The canvas's size in its own CSS pixels as the page lays it out now, or none for a canvas
/// that the page does not lay out.
fn shown_size(canvas: &HtmlCanvasElement) -> Option<[f32; 2]> {
    let size = [canvas.client_width() as f32, canvas.client_height() as f32];
    size.iter().all(|&length| length >= 1.0).then_some(size)
}

fn pixel_ratio() -> f32 {
    web_sys::window().map_or(1.0, |window| window.device_pixel_ratio() as f32)
}

/// The dimensions of `size` CSS pixels at `scale`, at a lower scale when the device's largest
/// texture would not hold them.
fn fit(size: [f32; 2], scale: f32, max_texture: u32) -> CanvasDimensions {
    let longest = size[0].max(size[1]);
    let scale = if longest * scale > max_texture as f32 {
        (max_texture - 1) as f32 / longest
    } else {
        scale
    };
    CanvasDimensions { size, scale }
}

/// Lets the canvas take the focus and keeps one finger's drag for the page's scroll.
fn prepare_canvas(canvas: &HtmlCanvasElement) -> Result<(), JsValue> {
    if !canvas.has_attribute("tabindex") {
        canvas.set_attribute("tabindex", "0")?;
    }
    canvas.style().set_property("touch-action", "pan-x pan-y")?;
    Ok(())
}

/// Asks the view `id` to refresh its app, from the app's waker.
fn wake(id: u32) {
    let view = PAGE.with(|page| page.views.borrow().get(&id).and_then(Weak::upgrade));
    if let Some(view) = view {
        push(&view, Input::Refresh);
    }
}

/// Queues `input` and starts the driver when it is not running. A move replaces a move that
/// still waits, so the app does not fall behind the pointer.
fn push(view: &Rc<View>, input: Input) {
    if view.destroyed.get() {
        return;
    }
    {
        let mut queue = view.queue.borrow_mut();
        let replaces = matches!(
            (&input, queue.back()),
            (
                Input::WithModifiers(WindowEvent::CursorMoved(_), _),
                Some(Input::WithModifiers(WindowEvent::CursorMoved(_), _))
            ) | (Input::Refresh, Some(Input::Refresh))
                | (Input::Resize(..), Some(Input::Resize(..)))
        );
        if replaces {
            queue.pop_back();
        }
        input.predict(&mut view.state.borrow_mut().keys);
        queue.push_back(input);
    }
    if !view.driving.replace(true) {
        spawn_local(drive(view.clone()));
    }
}

/// Handles the view's inputs in order until none waits. The app's updates are asynchronous, so
/// the driver takes the core while it awaits one, and the inputs that arrive meanwhile wait.
async fn drive(view: Rc<View>) {
    loop {
        let input = view.queue.borrow_mut().pop_front();
        let Some(input) = input else {
            break;
        };
        let Some(mut core) = view.core.take() else {
            break;
        };
        // The canvas can remain the active element while its page is in the background.
        core.app.state_mut().set_host_focused(
            focused(&view.canvas)
                && view
                    .canvas
                    .owner_document()
                    .is_some_and(|doc| doc.has_focus().unwrap_or(false)),
        );
        // A resize draws its frame in its own step, which the browser runs before it paints
        // the canvas at its new size, so the canvas does not show its last frame stretched to
        // that size. The other inputs draw in a frame of the browser.
        if matches!(input, Input::Refresh | Input::Resize(_)) {
            if let Some((client, _)) = view.pointer_client.get() {
                let at = local_in_bounds(&view.canvas, client);
                view.pointer_client.set(Some((client, at.is_some())));
                core.app.state_mut().set_style_pointer(at);
            }
        }
        let (changes, mut draws) = match input {
            Input::WithModifiers(event, modifiers) => {
                core.app.set_modifiers(modifiers);
                (Some(core.app.update(&event, Instant::now()).await), false)
            }
            Input::Event(event) => {
                // Unfocused pointer events can occur between blur and keyboard entry.
                if matches!(event, WindowEvent::WindowFocused(_)) {
                    core.app.set_modifiers(ModifiersState::default());
                }
                (Some(core.app.update(&event, Instant::now()).await), false)
            }
            Input::Refresh => (Some(core.app.refresh().await), false),
            Input::Resize(observed) => {
                if (observed.scale - core.observed.scale).abs() > f32::EPSILON {
                    view.updates.set_pixel_ratio(observed.scale);
                }
                core.observed = observed;
                let size = observed.size;
                let resize = WindowEvent::WindowResize(WindowResizeEvent { size });
                (Some(core.app.update(&resize, Instant::now()).await), true)
            }
            Input::Draw => (None, true),
        };
        if let Some(changes) = changes {
            if view.on_events.is_some() {
                let rows = core.app.state_mut().take_events();
                view.events.borrow_mut().extend(rows);
            }
            let changed = install(&view, &mut core, changes);
            let _ = view.mirror.borrow_mut().sync(
                &view.canvas,
                view.id,
                core.app.state().focused_dropdown(),
            );
            let mut state = State::of(&core.app);
            // Browser defaults are synchronous. Include every Tab queued while
            // the app awaited this input, even if two arrived in one frame.
            for pending in view.queue.borrow().iter() {
                pending.predict(&mut state.keys);
            }
            *view.state.borrow_mut() = state;
            // A resize that changes what the layout asks of the canvas draws in a frame of the
            // browser too: the page gives the canvas another size when it hears the layout,
            // which it cannot do in the step of a resize.
            draws = draws && view.state.borrow().layout.asks_as(&view.layout.get());
            if !draws && changed {
                request_frame(&view);
            }
        }
        if view.destroyed.get() {
            break;
        }
        if draws {
            let Some(drawn) = draw(&view, core) else {
                break;
            };
            core = drawn;
        }
        *view.core.borrow_mut() = Some(core);
        report(&view);
    }
    view.driving.set(false);
}

/// Passes the layout of the app to the page's `onLayout`, when it differs from the layout that the
/// callback last heard: its content size, and the smallest width of a chart that the canvas does
/// not hold with room, and tells whether it called it. The driver calls it just before the frame
/// that draws the layout.
fn report_layout(view: &Rc<View>) -> bool {
    let Some(on_layout) = (view.on_layout.as_ref()).filter(|_| !view.destroyed.get()) else {
        return false;
    };
    let layout = view.state.borrow().layout;
    if view.layout.get() == layout {
        return false;
    }
    view.layout.set(layout);
    let [width, height] = match layout.size {
        Some([width, height]) => [Some(width), Some(height)],
        None => [None, None],
    };
    let object = Object::new();
    for (key, value) in [
        ("width", width),
        ("height", height),
        ("minWidth", layout.min_width),
    ] {
        let Some(value) = value else {
            continue;
        };
        let _ = Reflect::set(&object, &JsValue::from_str(key), &JsValue::from(value));
    }
    if let Err(error) = on_layout.call1(&JsValue::NULL, &object) {
        web_sys::console::error_2(
            &JsValue::from_str("avenger-chart-web: onLayout threw"),
            &error,
        );
    }
    true
}

/// Passes the foci that the app reported to the page's `onFocus`, after the step that made them:
/// each as the bytes of its focus message, with the name of its selection. A focus that the
/// format does not hold, such as a focus with a grid of a custom scale, is no focus.
fn report_foci(view: &Rc<View>) {
    let foci = match view.foci.lock() {
        Ok(mut foci) => std::mem::take(&mut *foci),
        Err(_) => return,
    };
    let Some(on_focus) = &view.on_focus else {
        return;
    };
    for focus in foci {
        let message = match SelectionFocus::to_message(focus.as_ref()) {
            Ok(message) => message,
            Err(error) => {
                log(&format!(
                    "avenger-chart-web: a focus has no message: {error}"
                ));
                continue;
            }
        };
        let Ok(bytes) = message.to_bytes() else {
            continue;
        };
        let selection = (message.message().focused.as_ref()).map_or(JsValue::NULL, |focused| {
            JsValue::from_str(&focused.selection)
        });
        let object = Object::new();
        let set = |key: &str, value: JsValue| {
            let _ = Reflect::set(&object, &JsValue::from_str(key), &value);
        };
        set("bytes", Uint8Array::from(&bytes[..]).into());
        set("selection", selection);
        if let Err(error) = on_focus.call1(&JsValue::NULL, &object) {
            web_sys::console::error_2(
                &JsValue::from_str("avenger-chart-web: onFocus threw"),
                &error,
            );
        }
        if view.destroyed.get() {
            return;
        }
    }
}

/// Passes the rows of the events that the app captured in the driver's last step to the page's
/// `onEvents`, as one frame: the bytes of an Arrow IPC stream of one batch.
fn report_events(view: &Rc<View>) {
    let rows = std::mem::take(&mut *view.events.borrow_mut());
    let Some(on_events) = (view.on_events.as_ref()).filter(|_| !rows.is_empty()) else {
        return;
    };
    let bytes = match frame_bytes(&rows) {
        Ok(bytes) => bytes,
        Err(error) => {
            log(&format!(
                "avenger-chart-web: a frame of events has no bytes: {error}"
            ));
            return;
        }
    };
    if let Err(error) = on_events.call1(&JsValue::NULL, &Uint8Array::from(&bytes[..])) {
        web_sys::console::error_2(
            &JsValue::from_str("avenger-chart-web: onEvents threw"),
            &error,
        );
    }
}

/// Passes deferred custom tooltip requests that the app emitted to the page's
/// `onTooltipRequest`.
fn report_tooltips(view: &Rc<View>) {
    let requests = match view.tooltip_requests.lock() {
        Ok(mut requests) => std::mem::take(&mut *requests),
        Err(_) => return,
    };
    let Some(on_tooltip_request) = &view.on_tooltip_request else {
        return;
    };
    for request in requests {
        let arg = match request {
            None => JsValue::NULL,
            Some(request) => {
                let params = match params_bytes(&request.params) {
                    Ok(params) => params,
                    Err(error) => {
                        log(&format!(
                            "avenger-chart-web: tooltip params have no bytes: {error}"
                        ));
                        continue;
                    }
                };
                let object = Object::new();
                let set = |key: &str, value: JsValue| {
                    let _ = Reflect::set(&object, &JsValue::from_str(key), &value);
                };
                set("generation", JsValue::from_f64(request.generation as f64));
                set("slot", JsValue::from(request.slot));
                if let Some(bytes) = params {
                    set("params", Uint8Array::from(&bytes[..]).into());
                }
                object.into()
            }
        };
        if let Err(error) = on_tooltip_request.call1(&JsValue::NULL, &arg) {
            web_sys::console::error_2(
                &JsValue::from_str("avenger-chart-web: onTooltipRequest threw"),
                &error,
            );
        }
        if view.destroyed.get() {
            return;
        }
    }
}

/// Passes the events, the foci, the tooltip requests, and the changes that the app reported to
/// the page's `onEvents`, `onFocus`, `onTooltipRequest`, and `onChange`, in that order, after the
/// step that made them, when the view holds its app again, so a callback can call the view.
fn report(view: &Rc<View>) {
    report_events(view);
    if view.destroyed.get() {
        return;
    }
    report_foci(view);
    if view.destroyed.get() {
        return;
    }
    report_tooltips(view);
    if view.destroyed.get() {
        return;
    }
    let changes = match view.changes.lock() {
        Ok(mut changes) => std::mem::take(&mut *changes),
        Err(_) => return,
    };
    let Some(on_change) = &view.on_change else {
        return;
    };
    for change in changes {
        let bytes = match change
            .to_message()
            .and_then(|message| Ok(message.to_bytes()?))
        {
            Ok(bytes) => bytes,
            Err(error) => {
                log(&format!(
                    "avenger-chart-web: a change has no message: {error}"
                ));
                continue;
            }
        };
        let object = Object::new();
        let set = |key: &str, value: JsValue| {
            let _ = Reflect::set(&object, &JsValue::from_str(key), &value);
        };
        set("bytes", Uint8Array::from(&bytes[..]).into());
        let names: Array = (change.selections.iter())
            .map(|(name, _)| JsValue::from_str(name))
            .collect();
        set("selections", names.into());
        set("variables", Array::new().into());
        let modes = (change.modes.as_ref()).map_or(JsValue::NULL, |modes| {
            modes
                .iter()
                .map(|name| JsValue::from_str(name))
                .collect::<Array>()
                .into()
        });
        set("modes", modes);
        set("settled", JsValue::from_bool(change.settled));
        if let Err(error) = on_change.call1(&JsValue::NULL, &object) {
            web_sys::console::error_2(
                &JsValue::from_str("avenger-chart-web: onChange threw"),
                &error,
            );
        }
        if view.destroyed.get() {
            return;
        }
    }
}

/// Installs the changed scenes and shows the cursor, and tells whether the canvas changed, so
/// that it needs a frame.
fn install(view: &Rc<View>, core: &mut Core, changes: Changes) -> bool {
    for &index in &changes.scenes {
        let scene = &core.app.scenes()[index];
        if let Err(error) = core.canvas.set_layer(index, scene, core.app.text_engine()) {
            log(&format!(
                "avenger-chart-web: a scene failed to install: {error}"
            ));
        }
    }
    if let Some(cursor) = changes.cursor {
        let _ = view.canvas.style().set_property("cursor", cursor.name());
    }
    !changes.scenes.is_empty() || changes.redraw
}

/// Draws a frame of `core`, the app of `view`, and gives the app back, or none for a view that
/// the page destroyed meanwhile.
///
/// The page hears the layout of the frame just before the frame draws, and the frame draws at
/// the size that the canvas then has. So a canvas that takes the height of its chart's layout,
/// or the width that a wide chart needs, shows each layout once, at its own size, and never a
/// frame of one layout at the size of another.
fn draw(view: &Rc<View>, core: Core) -> Option<Core> {
    *view.core.borrow_mut() = Some(core);
    let reported = report_layout(view);
    let mut core = view.core.take()?;
    let mut size = core.observed.buffer();
    // A page that heard a layout may have given the canvas another size, which the observer has
    // not seen yet. The frame takes that size in the dimensions that changed, to the whole CSS
    // pixel, and the observer's next size corrects it to the device pixel.
    if let Some(shown) = shown_size(&view.canvas).filter(|_| reported) {
        for dimension in 0..2 {
            if (shown[dimension] - core.observed.size[dimension]).abs() >= 1.0 {
                size[dimension] = shown[dimension];
            }
        }
    }
    let dimensions = fit(size, core.observed.scale, core.max_texture);
    if (dimensions.size, dimensions.scale) != core.buffer {
        core.buffer = (dimensions.size, dimensions.scale);
        core.canvas.resize(dimensions);
    }
    core.canvas
        .set_background(canvas_background(view.scheme.get(), view.transparent));
    if let Err(error) = core.canvas.render() {
        log(&format!(
            "avenger-chart-web: a frame failed to draw: {error}"
        ));
    }
    Some(core)
}

/// Draws in the browser's next frame, once however many changes ask for it.
fn request_frame(view: &Rc<View>) {
    if view.frame_requested.replace(true) {
        return;
    }
    let weak = Rc::downgrade(view);
    let callback = Closure::once_into_js(move || {
        if let Some(view) = weak.upgrade() {
            view.frame_requested.set(false);
            push(&view, Input::Draw);
        }
    });
    if let Some(window) = web_sys::window() {
        let _ = window.request_animation_frame(callback.unchecked_ref());
    }
}

fn log(message: &str) {
    web_sys::console::error_1(&JsValue::from_str(message));
}

/// The position of a pointer, wheel, or mouse event in the CSS pixels of `canvas`'s content, from
/// the event's client coordinates, so that dispatched events place as the browser's do.
fn position(canvas: &HtmlCanvasElement, event: &MouseEvent) -> [f32; 2] {
    local_position(
        canvas,
        [f64::from(event.client_x()), f64::from(event.client_y())],
    )
}

fn local_position(canvas: &HtmlCanvasElement, client: [f64; 2]) -> [f32; 2] {
    let rect = canvas.get_bounding_client_rect();
    input::canvas_position(
        client,
        [rect.left(), rect.top()],
        [rect.width(), rect.height()],
        [
            f64::from(canvas.offset_width()),
            f64::from(canvas.offset_height()),
        ],
        [
            f64::from(canvas.client_left()),
            f64::from(canvas.client_top()),
        ],
    )
}

fn local_in_bounds(canvas: &HtmlCanvasElement, client: [f64; 2]) -> Option<[f32; 2]> {
    let at = local_position(canvas, client);
    let [w, h] = [canvas.client_width() as f32, canvas.client_height() as f32];
    (at[0] >= 0. && at[1] >= 0. && at[0] < w && at[1] < h).then_some(at)
}

fn focused(canvas: &HtmlCanvasElement) -> bool {
    let active = canvas.owner_document().and_then(|doc| doc.active_element());
    active.is_some_and(|active| active == ***canvas)
}

/// Adds the view's DOM listeners.
fn listen(view: &Rc<View>) -> Result<(), JsValue> {
    let on = |kind: &'static str, passive: bool, handle: fn(&Rc<View>, Event)| {
        let weak = Rc::downgrade(view);
        let callback = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
            if let Some(view) = weak.upgrade() {
                handle(&view, event);
            }
        });
        let options = AddEventListenerOptions::new();
        options.set_passive(passive);
        options.set_capture(kind == "scroll");
        // Copy and cut can target selected prose outside the focused canvas.
        let target: EventTarget = match kind {
            "copy" | "cut" | "scroll" => view
                .canvas
                .owner_document()
                .ok_or_else(|| JsError::new("the canvas has no owner document"))?
                .into(),
            _ => view.canvas.clone().into(),
        };
        target.add_event_listener_with_callback_and_add_event_listener_options(
            kind,
            callback.as_ref().unchecked_ref(),
            &options,
        )?;
        view.listeners.borrow_mut().push((target, kind, callback));
        Ok::<(), JsValue>(())
    };
    // Scroll does not bubble. Capture on the document to cover nested scroll containers.
    on("scroll", true, |view, _| {
        if let Some((client, was_inside)) = view.pointer_client.get() {
            let inside = local_in_bounds(&view.canvas, client).is_some();
            if inside || was_inside {
                view.pointer_client.set(Some((client, inside)));
                push(view, Input::Refresh);
            }
        }
    })?;
    on("pointerdown", false, pointer_down)?;
    on("pointermove", true, pointer_move)?;
    on("pointerup", true, pointer_up)?;
    on("pointercancel", true, pointer_cancel)?;
    on("pointerenter", true, |view, event| {
        if !is_touch(&event) {
            if let Some(p) = event.dyn_ref::<MouseEvent>() {
                view.pointer_client
                    .set(Some(([p.client_x() as f64, p.client_y() as f64], true)));
                push(view, Input::Refresh);
            }
            push(view, Input::Event(WindowEvent::CursorEntered));
        }
    })?;
    on("pointerleave", true, |view, event| {
        if !is_touch(&event) {
            view.pointer_client.set(None);
            push(view, Input::Event(WindowEvent::CursorLeft));
        }
    })?;
    on("touchmove", false, |view, event| {
        // Two fingers drag the chart, which the page must not scroll for.
        let touches = event
            .dyn_ref::<TouchEvent>()
            .map_or(0, |event| event.touches().length());
        if touches >= 2 || view.touches.borrow().pinching() || view.touches.borrow().in_popup() {
            event.prevent_default();
        }
    })?;
    on("wheel", false, |view, event| {
        let Some(wheel) = event.dyn_ref::<WheelEvent>() else {
            return;
        };
        if !input::in_list(view.state.borrow().popup, position(&view.canvas, wheel))
            && !view.wheel.reaches(focused(&view.canvas))
        {
            return;
        }
        event.prevent_default();
        let modifiers = modifiers(wheel);
        let moved = input::moved(position(&view.canvas, wheel));
        push(view, Input::WithModifiers(moved, modifiers));
        let delta = input::wheel(wheel.delta_x(), wheel.delta_y(), wheel.delta_mode());
        push(view, Input::WithModifiers(delta, modifiers));
    })?;
    on("keydown", false, |view, event| {
        key(view, event, ElementState::Pressed)
    })?;
    on("keyup", true, |view, event| {
        key(view, event, ElementState::Released)
    })?;
    on("focus", true, |view, event| {
        push(view, Input::Event(WindowEvent::WindowFocused(true)));
        enter(view, &event);
    })?;
    on("blur", true, |view, _| {
        view.pointer_client.set(None);
        // The keys of an entry that the canvas loses before their releases are released.
        if view.entered.take() {
            if let Some(event) = input::key("Tab", ElementState::Released) {
                push(view, Input::Event(event));
            }
        }
        push(view, Input::Event(WindowEvent::WindowFocused(false)))
    })?;
    for kind in ["copy", "cut"] {
        on(kind, false, |view, event| {
            let state = view.state.borrow();
            if !state.keys.text_input
                || state.selected_text.is_empty()
                || event.default_prevented()
                || !focused(&view.canvas)
            {
                return;
            }
            let Some(data) = event
                .dyn_ref::<ClipboardEvent>()
                .and_then(ClipboardEvent::clipboard_data)
            else {
                return;
            };
            if data.set_data("text/plain", &state.selected_text).is_ok() {
                event.prevent_default();
                drop(state);
                // If an earlier input is still pending, it could change the focused
                // field or selection. Copy only, so we never delete different text.
                if event.type_() == "cut" && !view.driving.get() {
                    push(view, Input::Event(WindowEvent::Paste(String::new())));
                }
            }
        })?;
    }
    on("paste", true, |view, event| {
        let text = event
            .dyn_ref::<ClipboardEvent>()
            .and_then(ClipboardEvent::clipboard_data)
            .and_then(|data| data.get_data("text").ok());
        if let Some(text) = text {
            push(view, Input::Event(WindowEvent::Paste(text)));
        }
    })?;
    // The browser shows no menu over a chart, whose right button the chart's tools may use.
    on("contextmenu", false, |_, event| event.prevent_default())?;
    Ok(())
}

fn is_touch(event: &Event) -> bool {
    event
        .dyn_ref::<PointerEvent>()
        .is_some_and(|event| event.pointer_type() == "touch")
}

fn modifiers(event: &MouseEvent) -> ModifiersState {
    ModifiersState {
        shift: event.shift_key(),
        control: event.ctrl_key(),
        alt: event.alt_key(),
        meta: event.meta_key(),
    }
}

/// Handles a pointer event at its position in the canvas: a finger's through the view's touches,
/// with `touch`, and a mouse's or a pen's as the window events of `mouse`.
fn pointer(
    view: &Rc<View>,
    event: &Event,
    touch: impl FnOnce(&mut Touches, i32, [f32; 2]) -> Vec<WindowEvent>,
    mouse: impl FnOnce(&PointerEvent, [f32; 2]) -> Vec<WindowEvent>,
) {
    let Some(pointer) = event.dyn_ref::<PointerEvent>() else {
        return;
    };
    let at = position(&view.canvas, pointer);
    let events = match pointer.pointer_type() == "touch" {
        true => touch(&mut view.touches.borrow_mut(), pointer.pointer_id(), at),
        false => {
            view.pointer_client.set(Some((
                [pointer.client_x() as f64, pointer.client_y() as f64],
                true,
            )));
            mouse(pointer, at)
        }
    };
    let modifiers = modifiers(pointer);
    for event in events {
        push(view, Input::WithModifiers(event, modifiers));
    }
}

fn pointer_down(view: &Rc<View>, event: Event) {
    // A press focuses the canvas, so the wheel and the keys reach the chart after it.
    let options = FocusOptions::new();
    options.set_prevent_scroll(true);
    view.pressing.set(true);
    let _ = view.canvas.focus_with_options(&options);
    view.pressing.set(false);
    pointer(
        view,
        &event,
        |t, id, at| t.start(id, at, view.state.borrow().popup),
        |pointer, at| {
            // The canvas keeps the pointer during a drag that leaves it, and the page selects no text.
            event.prevent_default();
            let _ = view.canvas.set_pointer_capture(pointer.pointer_id());
            let button = input::button(pointer.button());
            vec![
                input::moved(at),
                input::press(button, ElementState::Pressed),
            ]
        },
    );
}

fn pointer_move(view: &Rc<View>, event: Event) {
    pointer(view, &event, Touches::moved, |_, at| vec![input::moved(at)]);
}

fn pointer_up(view: &Rc<View>, event: Event) {
    pointer(view, &event, Touches::up, |pointer, at| {
        let button = input::button(pointer.button());
        vec![
            input::moved(at),
            input::press(button, ElementState::Released),
        ]
    });
}

fn pointer_cancel(view: &Rc<View>, event: Event) {
    pointer(
        view,
        &event,
        |touches, id, _| touches.cancel(id),
        |_, _| vec![WindowEvent::MouseCancel],
    );
}

fn key(view: &Rc<View>, event: Event, state: ElementState) {
    let Some(keyboard) = event.dyn_ref::<KeyboardEvent>() else {
        return;
    };
    let name = keyboard.key();
    if state == ElementState::Released && name == "Tab" {
        view.entered.set(false);
    }
    let modifiers = ModifiersState {
        shift: keyboard.shift_key(),
        control: keyboard.ctrl_key(),
        alt: keyboard.alt_key(),
        meta: keyboard.meta_key(),
    };
    let snapshot = view.state.borrow();
    let keys = &snapshot.keys;
    if keyboard.is_composing() {
        return;
    }
    // Let the clipboard event copy the selection before it deletes anything.
    if keys.text_input
        && (keyboard.meta_key() || (keyboard.ctrl_key() && !keyboard.alt_key()))
        && name.eq_ignore_ascii_case("x")
    {
        return;
    }
    // The chart keeps the Tab key when it moves the focus to an instance or a widget of the
    // chart, and Space and the arrow keys while something in the chart has the focus, as of its
    // last frame.
    if state == ElementState::Pressed {
        let kept = match name.as_str() {
            "Tab" if !modifiers.allows_tab() => false,
            "ArrowDown" | "ArrowUp"
                if keys.dropdown && modifiers.alt && !modifiers.control && !modifiers.meta =>
            {
                name == "ArrowDown" || keys.expanded
            }
            _ if !modifiers.allows_tab() && !keys.text_input => false,
            "Escape" | "PageUp" | "PageDown" if keys.dropdown => keys.expanded,
            "Enter" if keys.dropdown => true,
            "Escape" => keys.focused,
            "Home" | "End" => keys.navigation || keys.text_input,
            "PageUp" | "PageDown" => keys.navigation,
            "Backspace" | "Delete" => keys.text_input,
            "a" | "A" if keyboard.meta_key() || (keyboard.ctrl_key() && !keyboard.alt_key()) => {
                keys.text_input
            }
            "Tab" if keyboard.shift_key() => keys.shift_tab,
            "Tab" => keys.tab,
            " " | "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" => keys.focused,
            _ => false,
        };
        if kept {
            event.prevent_default();
        }
    }
    drop(snapshot);
    if let Some(mut event) = input::key(&name, state) {
        if let WindowEvent::KeyboardInput(k) = &mut event {
            k.repeat = keyboard.repeat();
            let code = keyboard.code();
            if !code.is_empty() && code != "Unidentified" {
                k.physical = Some(code.into());
            }
        }
        push(view, Input::WithModifiers(event, modifiers));
    }
}

/// Gives the chart the press of the Tab key that moved the page's focus to the canvas, which the
/// canvas never hears, since the key moved the focus before it: the browser shows the focus as
/// the keyboard's with `:focus-visible`, which a press does not. The key is Shift and the Tab key
/// when the element that lost the focus follows the canvas in the page. The browser gives the
/// releases of the keys to the canvas after it.
fn enter(view: &Rc<View>, event: &Event) {
    // A press focuses the canvas itself, and the browser can show that focus as the keyboard's
    // when the element before it showed its own.
    if view.pressing.get() || !view.canvas.matches(":focus-visible").unwrap_or(false) {
        return;
    }
    let from = (event.dyn_ref::<FocusEvent>())
        .and_then(FocusEvent::related_target)
        .and_then(|target| target.dyn_into::<Node>().ok());
    let back = from.is_some_and(|from| {
        view.canvas.compare_document_position(&from) & Node::DOCUMENT_POSITION_FOLLOWING != 0
    });
    if let Some(event) = input::key("Tab", ElementState::Pressed) {
        push(
            view,
            Input::WithModifiers(
                event,
                ModifiersState {
                    shift: back,
                    ..Default::default()
                },
            ),
        );
        view.entered.set(true);
    }
}

impl Input {
    fn predict(&self, keys: &mut avenger_chart_app::KeptKeys) {
        use avenger_eventstream::window::{Key, NamedKey};
        match self {
            Input::WithModifiers(WindowEvent::KeyboardInput(k), mods)
                if k.key == Key::Named(NamedKey::Tab)
                    && k.state == ElementState::Pressed
                    && mods.allows_tab() =>
            {
                keys.advance(!mods.shift);
            }
            Input::WithModifiers(WindowEvent::KeyboardInput(k), mods)
                if keys.dropdown
                    && k.state == ElementState::Pressed
                    && !mods.meta
                    && !mods.control =>
            {
                use NamedKey as K;
                match k.key {
                    Key::Named(K::ArrowUp) => keys.expanded = !mods.alt,
                    Key::Named(K::ArrowDown) => keys.expanded = true,
                    Key::Named(K::Enter | K::Space) if !k.repeat && !mods.alt => {
                        keys.expanded = !keys.expanded
                    }
                    Key::Named(K::Escape) => keys.expanded = false,
                    Key::Named(K::Home | K::End) | Key::Character(_) if !mods.alt => {
                        keys.expanded = true
                    }
                    _ => {}
                }
            }
            Input::Event(WindowEvent::WindowFocused(false)) => keys.blur(),
            _ => {}
        }
    }
}

/// The device pixels of the content box of an observer's entry, where the browser gives them.
fn device_pixels(entry: &ResizeObserverEntry) -> Option<[f32; 2]> {
    let number = |object: &JsValue, key: &str| {
        Reflect::get(object, &JsValue::from_str(key))
            .ok()
            .and_then(|value| value.as_f64())
    };
    let sizes = Reflect::get(entry, &JsValue::from_str("devicePixelContentBoxSize")).ok()?;
    let first = Reflect::get_u32(&sizes, 0).ok()?;
    let pixels = [
        number(&first, "inlineSize")? as f32,
        number(&first, "blockSize")? as f32,
    ];
    pixels.iter().all(|&length| length >= 1.0).then_some(pixels)
}

/// Follows the size of the canvas.
fn observe(view: &Rc<View>) -> Result<(), JsValue> {
    let weak = Rc::downgrade(view);
    let callback = Closure::<dyn FnMut(Array)>::new(move |entries: Array| {
        let Some(view) = weak.upgrade() else {
            return;
        };
        let Some(entry) = entries.get(0).dyn_into::<ResizeObserverEntry>().ok() else {
            return;
        };
        let rect = entry.content_rect();
        let size = [rect.width() as f32, rect.height() as f32];
        if size.iter().all(|&length| length >= 1.0) {
            let observed = Observed {
                size,
                scale: pixel_ratio(),
                pixels: device_pixels(&entry),
            };
            push(&view, Input::Resize(observed));
        }
    });
    let observer = ResizeObserver::new(callback.as_ref().unchecked_ref())?;
    // The observer follows the device pixels of the canvas's content box, which change with the
    // place of the canvas too, where the browser observes them, and its CSS size elsewhere.
    let options = Object::new();
    let device = JsValue::from_str("device-pixel-content-box");
    let _ = Reflect::set(&options, &JsValue::from_str("box"), &device);
    let follows = Reflect::get(&observer, &JsValue::from_str("observe"))
        .ok()
        .and_then(|observe| observe.dyn_into::<Function>().ok())
        .is_some_and(|observe| observe.call2(&observer, &view.canvas, &options).is_ok());
    if !follows {
        observer.observe(&view.canvas);
    }
    *view.observer.borrow_mut() = Some((observer, callback));
    Ok(())
}
