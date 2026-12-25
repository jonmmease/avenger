//! Chart-backed tooltip presenter that evaluates detached passive `Element::Tooltip` charts.

use arrow::array::ArrayRef;
use avenger_app_tools::tooltips::{
    AvengerTooltipError, HitKey, TooltipCard, TooltipContent, TooltipHit, TooltipPresenter,
    TooltipSurface, TooltipText,
};
use avenger_chart::{
    proto::{self, Layout, NodeBuilder, TextBox, TextSyntax},
    Chart,
};
use avenger_chart_eval::ChartEvaluator;
use avenger_common::types::TextSyntaxMode;
use avenger_style::HostInputs;

use crate::state::ChartAppState;

/// Request emitted to the host when the pointer enters a mark instance with a deferred
/// `tooltip(content => hit -> ...)` tool.
#[derive(Clone, Debug)]
pub struct TooltipRequest {
    pub generation: u64,
    pub slot: u32,
    pub params: Vec<(String, ArrayRef)>,
}

/// Reply delivered by the host through [`ChartUpdates::send_tooltip`](crate::ChartUpdates::send_tooltip).
#[derive(Clone, Debug)]
pub struct TooltipReply {
    pub generation: u64,
    pub slot: u32,
    pub result: Result<Option<Chart>, String>,
}

/// Host callback receiving custom tooltip requests (`None` clears/cancels any pending request).
pub(crate) type OnTooltipRequest = std::sync::Arc<dyn Fn(Option<TooltipRequest>) + Send + Sync>;

/// Compiled metadata for one custom tooltip attached to a chart declaration.
#[derive(Clone, Debug)]
pub(crate) struct CustomTooltipSpec {
    pub(crate) content: proto::TooltipContent,
}

/// Shared async state between `ChartBuild`, `Tooltips::update`, and `ChartTooltipPresenter`.
#[derive(Debug, Default)]
pub(crate) struct TooltipAsyncState {
    pub(crate) generation: u64,
    pub(crate) active_key: Option<HitKey>,
    pub(crate) ready: Option<TooltipReply>,
    pub(crate) dirty: bool,
    pub(crate) data_revision: u64,
    pub(crate) requested: bool,
}

/// Renders default and deferred custom tooltip bodies as ordinary `layout` and `text_box` nodes
/// rooted at `Element::Tooltip`, so CSS styles default and custom tooltips uniformly.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ChartTooltipPresenter;

impl TooltipPresenter<ChartAppState> for ChartTooltipPresenter {
    fn present(
        &self,
        state: &ChartAppState,
        hit: &TooltipHit<'_>,
    ) -> Result<Option<TooltipCard>, AvengerTooltipError> {
        if let Some(tag) = hit.target.tag() {
            let Some(spec) = state.custom_tooltips.get(tag) else {
                return Ok(None);
            };
            let (emit, ready_chart) = {
                let mut async_state = state
                    .tooltip_async
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if async_state.active_key.as_ref() == Some(&hit.key) {
                    if let Some(reply) = &async_state.ready {
                        if reply.generation == async_state.generation {
                            (None, Some(reply.result.clone()))
                        } else {
                            (None, None)
                        }
                    } else {
                        (None, None)
                    }
                } else {
                    async_state.generation += 1;
                    let generation = async_state.generation;
                    async_state.active_key = Some(hit.key.clone());
                    async_state.ready = None;
                    async_state.requested = true;
                    let params = extract_captures(state, &spec.content, hit);
                    (
                        Some(TooltipRequest {
                            generation,
                            slot: spec.content.slot,
                            params,
                        }),
                        None,
                    )
                }
            };
            if let Some(req) = emit {
                if let Some(cb) = &state.on_tooltip_request {
                    cb(Some(req));
                }
                return Ok(None);
            }
            return match ready_chart {
                Some(Ok(Some(chart))) => evaluate_chart(state, chart, hit).map(Some),
                Some(Ok(None)) => Ok(None),
                Some(Err(err)) => Err(AvengerTooltipError::Presenter(err)),
                None => Ok(None),
            };
        }
        let content = hit.content()?;
        let Some(chart) = default_chart(&content) else {
            return Ok(None);
        };
        evaluate_chart(state, chart, hit).map(Some)
    }
}

fn extract_captures(
    state: &ChartAppState,
    content: &proto::TooltipContent,
    hit: &TooltipHit<'_>,
) -> Vec<(String, ArrayRef)> {
    let mut out = Vec::with_capacity(content.captures.len());
    let partition = state
        .declaring()
        .find(|d| d.marks.iter().any(|m| m == hit.mark_name))
        .map(|d| &d.owner.partition);
    for capture in &content.captures {
        let value = hit
            .datum
            .rows
            .column_by_name(&capture.column)
            .map(|col| col.slice(hit.datum.row, 1))
            .or_else(|| partition.and_then(|p| p.get(&capture.column)).cloned());
        if let Some(arr) = value {
            out.push((capture.param.trim_start_matches('$').to_string(), arr));
        }
    }
    out
}

fn evaluate_chart(
    state: &ChartAppState,
    chart: Chart,
    hit: &TooltipHit<'_>,
) -> Result<TooltipCard, AvengerTooltipError> {
    let mut evaluator = ChartEvaluator::new_tooltip(
        chart,
        state.evaluator.cascade().clone(),
        state.evaluator.engine().clone(),
        state.evaluator.registry().clone(),
    )
    .map_err(|e| AvengerTooltipError::Presenter(e.to_string()))?;
    #[cfg(feature = "geo")]
    if let Some(resolver) = state.evaluator.image_resolver() {
        evaluator.set_image_resolver(resolver.clone());
    }
    let max_size = [
        (hit.bounds[2] - 2.0 * hit.style.callout).max(40.0),
        (hit.bounds[3] - 2.0 * hit.style.callout).max(24.0),
    ];
    let host = HostInputs {
        width: None,
        height: None,
        preferences: state.preferences.clone(),
        theme: None,
    };
    let evaluated = evaluator
        .evaluate_tooltip(&host, max_size)
        .map_err(|e| AvengerTooltipError::Presenter(e.to_string()))?;
    Ok(TooltipCard {
        size: evaluated.size,
        interior: evaluated.marks,
        surface: TooltipSurface {
            fill: evaluated.fill,
            stroke: evaluated.stroke,
            stroke_width: evaluated.stroke_width,
            corner_radius: evaluated.corner_radius,
            callout: hit.style.callout,
            callout_width: hit.style.callout_width,
            pointer_offset: hit.style.pointer_offset,
        },
    })
}

fn text_node(value: &TooltipText, class: &str) -> NodeBuilder {
    let syntax = match value.syntax {
        TextSyntaxMode::TypstMarkup => TextSyntax::Typst,
        TextSyntaxMode::Plain | TextSyntaxMode::PlainLines => TextSyntax::PlainLines,
    };
    TextBox::new(value.text.as_str())
        .syntax(syntax)
        .classes([class])
        .into()
}

fn swatch_node(color: [f32; 4]) -> NodeBuilder {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let css = format!(
        "rgba({}, {}, {}, {:.4})",
        byte(color[0]),
        byte(color[1]),
        byte(color[2]),
        color[3].clamp(0.0, 1.0)
    );
    Layout::builder()
        .classes(["tooltip-swatch"])
        .background(css)
        .into()
}

fn default_chart(content: &TooltipContent) -> Option<Chart> {
    if content.title.is_none() && content.rows.is_empty() {
        return None;
    }
    let mut children: Vec<NodeBuilder> = Vec::new();
    if let Some(title) = &content.title {
        let mut header: Vec<NodeBuilder> = Vec::new();
        if let Some(color) = content.swatch {
            header.push(swatch_node(color));
        }
        header.push(text_node(title, "tooltip-title"));
        children.push(
            Layout::builder()
                .classes(["tooltip-header"])
                .children(header)
                .into(),
        );
    }
    if !content.rows.is_empty() {
        let mut cells: Vec<NodeBuilder> = Vec::with_capacity(content.rows.len() * 2);
        for (label, value) in &content.rows {
            cells.push(
                TextBox::new(label.as_str())
                    .syntax(TextSyntax::PlainLines)
                    .classes(["tooltip-label"])
                    .into(),
            );
            cells.push(text_node(value, "tooltip-value"));
        }
        children.push(
            Layout::builder()
                .classes(["tooltip-rows"])
                .children(cells)
                .into(),
        );
    }
    Chart::builder(
        Layout::builder()
            .classes(["tooltip-body"])
            .children(children),
    )
    .build()
    .ok()
}
