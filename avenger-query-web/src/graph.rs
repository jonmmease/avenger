//! The graph of a document's queries in a page, which builds its charts and follows the reader's
//! selections, widgets, and events without a server: [`WorkerGraph`] reads the file of a baked
//! graph, takes the selections and the variables of the changes that its views report, the focus
//! of each view, the frames of the views' events, and the ticks of the document's statements on
//! a schedule, and runs the graph for them.

use std::{cell::RefCell, rc::Rc};

use avenger_sql_wasm_functions_browser::Registration as WasmRegistration;
use js_sys::{Array, Promise, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

use crate::session::{GraphSession, RunError};

const MAX_JS_DESCRIPTORS: usize = 32 << 20;
const MAX_WASM_DESCRIPTORS: usize = 8 << 20;

fn run_error(error: RunError) -> JsValue {
    let message = js_sys::Error::new(&error.to_string());
    if matches!(error, RunError::Guest(_)) {
        message.set_name("AvengerJavaScriptError");
    } else if matches!(error, RunError::Wasm) {
        message.set_name("AvengerWasmError");
    }
    message.into()
}

/// A document's graph, as `avenger render` and the Quarto engine write its file, which runs the
/// document's queries for the clauses of its selections and the values of the variables that
/// its widgets set.
#[wasm_bindgen(skip_typescript)]
pub struct WorkerGraph {
    session: Rc<RefCell<GraphSession>>,
    _owner: Option<crate::browser::Registration>,
    _wasm: Option<WasmRegistration>,
}

#[wasm_bindgen]
impl WorkerGraph {
    /// Reads the file `bytes` of a baked graph, and compiles its plans in a baked graph's session.
    /// Throws for bytes of no file, or of a file whose plans name a function or a node that the
    /// library lacks.
    #[wasm_bindgen(constructor)]
    pub fn new(bytes: &[u8]) -> Result<WorkerGraph, JsError> {
        if !js_sys::global().is_instance_of::<web_sys::DedicatedWorkerGlobalScope>() {
            return Err(JsError::new("Graphs run in a dedicated worker"));
        }
        let session = GraphSession::new(bytes).map_err(|error| JsError::new(&error))?;
        Ok(WorkerGraph {
            session: Rc::new(RefCell::new(session)),
            _owner: None,
            _wasm: None,
        })
    }

    /// Check identities and signatures before importing any published module.
    #[wasm_bindgen(js_name=checkBindings)]
    pub fn check_bindings(js: &str, wasm: &str) -> Result<String, JsError> {
        let bad = || JsError::new("Invalid function definitions");
        if js.len() > MAX_JS_DESCRIPTORS || wasm.len() > MAX_WASM_DESCRIPTORS {
            return Err(bad());
        }
        let javascript: std::collections::BTreeMap<String, avenger_sql_js_functions::Definition> =
            serde_json::from_str(js).map_err(|_| bad())?;
        let mut readers = std::collections::BTreeMap::new();
        for (id, def) in javascript {
            if !matches!(def.source, avenger_sql_js_functions::Body::Published { .. })
                || id != def.id()
            {
                return Err(bad());
            }
            def.validate().map_err(|_| bad())?;
            if def.table.is_some() {
                if def.layouts.is_empty() {
                    return Err(bad());
                }
                readers.insert(id, def.descriptor());
            }
        }
        let components: std::collections::BTreeMap<String, avenger_sql_wasm_functions::Definition> =
            serde_json::from_str(wasm).map_err(|_| bad())?;
        for (id, def) in components {
            def.validate().map_err(|_| bad())?;
            if id != def.id() {
                return Err(bad());
            }
        }
        serde_json::to_string(&readers).map_err(|_| bad())
    }

    #[wasm_bindgen(js_name=functionIds)]
    pub fn function_ids(bytes: &[u8]) -> Result<String, JsError> {
        let f = avenger_query_graph::proto::ChartGraphFile::from_bytes(bytes)
            .map_err(|_| JsError::new("Invalid graph"))?;
        Ok(serde_json::json!({"javascript":f.javascript,"wasm":f.wasm}).to_string())
    }

    /// Internal entry for trusted functions in the query worker. No module
    /// bytes from the graph are parsed or evaluated as JavaScript.
    #[wasm_bindgen(js_name=openPublished)]
    pub fn open_published(
        bytes: &[u8],
        descriptors: &str,
        callbacks: js_sys::Map,
        wasm_descriptors: &str,
        factories: js_sys::Map,
    ) -> Result<WorkerGraph, JsError> {
        use avenger_query_graph::{chart_graph, javascript};
        let invalid = || JsError::new("Invalid JavaScript publication");
        if !js_sys::global().is_instance_of::<web_sys::DedicatedWorkerGlobalScope>()
            || descriptors.len() > MAX_JS_DESCRIPTORS
            || wasm_descriptors.len() > MAX_WASM_DESCRIPTORS
        {
            return Err(invalid());
        }
        let defs: std::collections::BTreeMap<String, avenger_sql_js_functions::Definition> =
            serde_json::from_str(descriptors).map_err(|_| invalid())?;
        let mut modules = javascript::Modules::new();
        let mut functions = std::collections::BTreeMap::new();
        for (id, def) in defs {
            if !matches!(def.source, avenger_sql_js_functions::Body::Published { .. }) {
                return Err(invalid());
            }
            functions.insert(
                id.clone(),
                callbacks
                    .get(&JsValue::from_str(&id))
                    .dyn_into::<js_sys::Function>()
                    .map_err(|_| invalid())?,
            );
            modules.insert(id, std::sync::Arc::new(def));
        }
        let ctx = avenger_sql::bake::baked_session().map_err(|_| invalid())?;
        let mut state = ctx.state();
        let owner = if !modules.is_empty() {
            let (owner, policy) =
                crate::browser::Registration::new(functions).map_err(|_| invalid())?;
            javascript::install_published(&mut state, modules, policy).map_err(|_| invalid())?;
            Some(owner)
        } else {
            None
        };
        let invalid = || JsError::new("Invalid Wasm publication");
        let defs: std::collections::BTreeMap<String, avenger_sql_wasm_functions::Definition> =
            serde_json::from_str(wasm_descriptors).map_err(|_| invalid())?;
        let mut modules = avenger_query_graph::wasm::Modules::new();
        let mut functions = std::collections::BTreeMap::new();

        for (id, def) in defs {
            let key = JsValue::from_str(&id);
            let factory = factories
                .get(&key)
                .dyn_into::<js_sys::Function>()
                .map_err(|_| invalid())?;
            if def.id() != id {
                return Err(invalid());
            }
            modules.insert(id.clone(), std::sync::Arc::new(def));
            functions.insert(id, factory);
        }
        let wasm = if modules.is_empty() {
            None
        } else {
            let (owner, policy) = WasmRegistration::new(functions);
            avenger_query_graph::wasm::install_published(&mut state, modules, policy)
                .map_err(|_| invalid())?;
            Some(owner)
        };
        let invalid = || JsError::new("Invalid published graph");
        let graph = chart_graph::ChartGraph::decode(bytes, &state).map_err(|_| invalid())?;
        let session = GraphSession::from_graph(graph).map_err(|_| invalid())?;
        Ok(Self {
            session: Rc::new(RefCell::new(session)),
            _owner: owner,
            _wasm: wasm,
        })
    }

    /// Whether a query of the graph reads the events of the document. A page then creates the
    /// graph's views with `onEvents`, and gives each frame to `push`.
    #[wasm_bindgen(getter, js_name = readsEvents)]
    pub fn reads_events(&self) -> bool {
        self.session.borrow().reads_events()
    }

    /// Whether the graph contains deferred custom tooltip plans.
    #[wasm_bindgen(getter, js_name = hasTooltips)]
    pub fn has_tooltips(&self) -> bool {
        self.session.borrow().has_tooltips()
    }

    /// Evaluates the deferred custom tooltip plan for `(chart, slot)` with an optional 1-row
    /// Arrow IPC stream of captured hit parameters.
    pub fn tooltip(&self, chart: u32, slot: u32, params: Option<Vec<u8>>) -> Promise {
        let run = self
            .session
            .borrow()
            .tooltip(chart as usize, slot, params.as_deref());
        future_to_promise(async move {
            let run = run.map_err(|error| JsError::new(&error))?;
            match run.run().await.map_err(run_error)? {
                Some(bytes) => Ok(Uint8Array::from(bytes.as_slice()).into()),
                None => Ok(JsValue::NULL),
            }
        })
    }

    /// Submit frames, current inputs and an optional clock as one operation.
    pub fn update(&self, frames: Vec<Uint8Array>, at: Option<f64>, input: bool) -> Promise {
        let frames: Vec<_> = frames.iter().map(Uint8Array::to_vec).collect();
        let update = self
            .session
            .borrow()
            .update(frames.iter().map(Vec::as_slice), at, input);
        future_to_promise(async move {
            let update = update.map_err(|e| JsError::new(&e))?;
            Ok(JsValue::from_bool(update.run().await.map_err(run_error)?))
        })
    }

    /// Persistent producer diagnostics remain visible after a quiet update.
    #[wasm_bindgen(getter,js_name=streamErrors)]
    pub fn stream_errors(&self) -> Vec<String> {
        self.session.borrow().stream_errors().into_iter().collect()
    }

    /// Whether input batches advance held SQL state.
    #[wasm_bindgen(getter,js_name=hasInputStatements)]
    pub fn has_input_statements(&self) -> bool {
        self.session.borrow().has_input_statements()
    }

    /// Whether the graph contains any `STREAM_DEBOUNCE` streams.
    #[wasm_bindgen(getter,js_name=hasDebouncedStreams)]
    pub fn has_debounced_streams(&self) -> bool {
        self.session.borrow().has_debounced_streams()
    }

    /// Finish a batch of changes and event rows, optionally at a clock tick.
    pub fn advance(&self, at: Option<f64>) -> Promise {
        let tick = self.session.borrow().advance(at, true);
        future_to_promise(async move {
            let changed = tick.run().await.map_err(run_error)?;
            Ok(JsValue::from_bool(changed))
        })
    }

    /// Whether the graph wants a tick at each frame that the page draws, as it does for a
    /// statement on a schedule, a `SET` or a temporary table with `OPTIONS (every = ...)`, of
    /// each frame. A page asks again after each tick.
    #[wasm_bindgen(getter, js_name = ticksEachFrame)]
    pub fn ticks_each_frame(&self) -> bool {
        self.session.borrow().ticks_each_frame()
    }

    /// The time where the graph next wants a tick, in milliseconds on the clock of the times
    /// that the page gives `tick`, for a graph that wants no tick at each frame: the earliest
    /// end of a period of its statements on a schedule. A time that passed, as 0 is before
    /// the first tick, asks for a tick at once. `undefined` for a graph that wants a tick at
    /// each frame, and for one without a statement on a schedule. A page asks again after
    /// each tick.
    #[wasm_bindgen(getter, js_name = nextTick)]
    pub fn next_tick(&self) -> Option<f64> {
        self.session.borrow().next_tick()
    }

    /// A tick of the graph at the time `at`, in milliseconds on a clock of the page that does
    /// not go back, as `performance.now()` is: runs the statements on a schedule that are due
    /// at that time, in the order of the document, each with the values of that time, and
    /// resolves to whether one gave its variable another value or its table other rows, so
    /// the page runs the graph now. Each tick is a frame, so each statement of each frame is
    /// due, and a statement with a period of milliseconds is due when the time reaches the
    /// start of its period plus the period. A page gives the graph the frames of events that
    /// it holds before a tick, and waits for a tick before the next one. The first run or
    /// the first tick of a graph runs each statement of each frame and each statement with
    /// `immediate`, a statement of a period without it first runs when its first period ends,
    /// and a run for another reason runs none.
    pub fn tick(&self, at: f64) -> Promise {
        let tick = self.session.borrow().tick(at);
        future_to_promise(async move {
            let changed = tick.run().await.map_err(run_error)?;
            Ok(JsValue::from_bool(changed))
        })
    }

    /// Takes the clauses of the selections that the change message `bytes`, as a view's
    /// `onChange` gives it, writes, and the values of the variables that it sets. Returns
    /// whether a selection or a variable that the graph reads changed.
    ///
    /// A change holds one value for each variable that it sets, as a window reads it, and the call
    /// fails for a change that holds another count. The graph checks each value against the type
    /// of its variable when it runs: a value of another type is no value of the run, which then
    /// takes the first value of the variable.
    pub fn change(&self, bytes: Vec<u8>, view: Option<u32>) -> Result<bool, JsError> {
        (self
            .session
            .borrow_mut()
            .change_from(view.unwrap_or_default(), bytes))
        .map_err(|error| JsError::new(&error))
    }

    /// Takes the focus of the view `view`, a number that the page gives each of its views: the
    /// bytes of the focus message that the view's `onFocus` gave, or `undefined` for a view
    /// that went away. A message without a focus clears the focus only when that view holds it.
    /// Returns whether the page runs the graph now: the latest focus is new, and the graph reads
    /// its selection. The run aggregates the rows that the queries filter by the selection into
    /// cells, which the next runs read, and changes no chart.
    pub fn focus(&self, view: u32, bytes: Option<Vec<u8>>) -> Result<bool, JsError> {
        (self.session.borrow_mut().focused(view, bytes)).map_err(|error| JsError::new(&error))
    }

    /// Names of selections whose authoritative lists come with a run.
    #[wasm_bindgen(getter)]
    pub fn writes(&self) -> Vec<String> {
        self.session.borrow().writes().into_iter().collect()
    }

    pub fn warm(&self) -> Promise {
        let inputs = self.session.borrow().inputs();
        future_to_promise(async move {
            inputs.warm().await.map_err(run_error)?;
            Ok(JsValue::UNDEFINED)
        })
    }

    /// Runs the graph with the clauses and the values that it took, and with the latest focus of
    /// its views, and resolves to the chart of each of its outputs, in order: the bytes of the
    /// first chart of the output's first row, or `null` for an output without a chart.
    /// The array carries an optional `state` message. A stale run resolves to null.
    pub fn run(&self) -> Promise {
        let session = self.session.clone();
        let inputs = self.session.borrow().inputs();
        future_to_promise(async move {
            let outputs = inputs.run().await.map_err(run_error)?;
            if !session.borrow_mut().accept(&outputs) {
                return Ok(JsValue::NULL);
            }
            let charts = Array::new();
            if let Some(state) = outputs.state {
                js_sys::Reflect::set(
                    &charts,
                    &"state".into(),
                    &Uint8Array::from(state.as_slice()),
                )?;
            }
            for chart in outputs.charts {
                match chart {
                    Some(bytes) => charts.push(&Uint8Array::from(bytes.as_slice())),
                    None => charts.push(&JsValue::NULL),
                };
            }
            Ok(charts.into())
        })
    }
}

#[cfg(test)]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_dedicated_worker);

#[cfg(test)]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn the_worker_bridge_discards_a_superseded_promise_and_attaches_state_to_the_retry() {
    use arrow::array::Int64Array;
    use avenger_chart_app::ChartChange;
    use avenger_selection::{Clause, Condition};
    use js_sys::{Array, Reflect, Uint8Array};
    use std::sync::Arc;
    use wasm_bindgen_futures::JsFuture;
    let graph = WorkerGraph::new(include_bytes!(
        "../../avenger-query-graph/tests/baselines/chart_graph/restyle.graph"
    ))
    .unwrap();
    assert_eq!(graph.writes(), ["b"]);
    let pending = graph.run();
    let clause = Clause::new("left").condition(Condition::values(
        "x",
        None,
        Arc::new(Int64Array::from(vec![2])),
    ));
    let change = ChartChange {
        selections: vec![("b".into(), vec![clause])],
        ..Default::default()
    };
    let bytes = change.to_message().unwrap().to_bytes().unwrap().to_vec();
    assert!(graph.change(bytes.clone(), Some(1)).unwrap());
    assert!(JsFuture::from(pending).await.unwrap().is_null());
    let charts = JsFuture::from(graph.run()).await.unwrap();
    assert_eq!(Array::from(&charts).length(), 3);
    let state = Uint8Array::new(&Reflect::get(&charts, &"state".into()).unwrap()).to_vec();
    let message = avenger_chart::ChangeMessage::from_bytes(state).unwrap();
    let delivery = ChartChange::from_message(&message).unwrap();
    assert!(delivery
        .selection("b")
        .unwrap()
        .iter()
        .any(|c| c.owner == "pick"));
    assert!(!graph.change(bytes, Some(1)).unwrap());
}
