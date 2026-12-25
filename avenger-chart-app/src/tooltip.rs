//! Chart-backed tooltip presenter that evaluates detached passive `Element::Tooltip` charts.

use avenger_app_tools::tooltips::{
    AvengerTooltipError, TooltipCard, TooltipContent, TooltipHit, TooltipPresenter, TooltipSurface,
    TooltipText,
};
use avenger_chart::{
    proto::{Layout, NodeBuilder, TextBox, TextSyntax},
    Chart,
};
use avenger_chart_eval::ChartEvaluator;
use avenger_common::types::TextSyntaxMode;
use avenger_style::HostInputs;

use crate::state::ChartAppState;

/// Renders default tooltip bodies as ordinary `layout` and `text_box` nodes rooted at
/// `Element::Tooltip`, so CSS styles default and future custom tooltips uniformly.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ChartTooltipPresenter;

impl TooltipPresenter<ChartAppState> for ChartTooltipPresenter {
    fn present(
        &self,
        state: &ChartAppState,
        hit: &TooltipHit<'_>,
    ) -> Result<Option<TooltipCard>, AvengerTooltipError> {
        let content = hit.content()?;
        let Some(chart) = default_chart(&content) else {
            return Ok(None);
        };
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
        Ok(Some(TooltipCard {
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
        }))
    }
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
