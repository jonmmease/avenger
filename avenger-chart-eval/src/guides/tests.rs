//! The guides of a chart of one plot: the entries of legends, merged legends, the sides of axes,
//! and the fit of a position scale with room for the reach of its marks.

use std::{collections::BTreeMap, sync::Arc};

use arrow::array::{
    Array, ArrayRef, AsArray, DictionaryArray, Float64Array, Int32Array, LargeStringArray,
    RecordBatch, StringArray, StringViewArray, StructArray,
};
use avenger_chart::{prelude::*, proto::encoding};
use avenger_common::types::SymbolShape;
use avenger_guides::GuideSide;
use avenger_scales::scales::{fitting::FittingScale, ConfiguredScale};
use avenger_style::{
    Cascade, ComputedStyles, Env, HostInputs, ParseOptions, Sheet, SourceId, StyleTable,
};
use avenger_typst_label::LabelEngine;

use super::{entries, guides, GuideInputs, LegendGuide};
use crate::{evaluator::fit_defaults, fit, style::tree, Registry};

/// The kind of fit of each scale group of `resolved`.
fn kinds(resolved: &avenger_chart::resolve::Resolved) -> Vec<avenger_chart::FitKind> {
    (resolved.scales.iter())
        .map(|group| crate::convert::scale::fit_kind(&group.spec, &Registry::new()).unwrap())
        .collect()
}

fn engine() -> LabelEngine {
    avenger_typst_label::bundled_label_engine().with_number_formatting(Arc::new(
        avenger_format_number_d3::D3NumberFormatProvider::new(),
    ))
}

fn styles_of(tree: &avenger_style::StyleTree) -> ComputedStyles {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, diagnostics) = Sheet::load(
        "@import 'std:base.css';",
        None,
        SourceId(1),
        options,
        &mut no_files,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    Cascade::new(&StyleTable::new().with_author(sheet, Env::new()))
        .compute(tree, &HostInputs::sized(400.0, 300.0))
}

fn penguins() -> RecordBatch {
    RecordBatch::try_from_iter([
        (
            "flipper",
            Arc::new(Float64Array::from(vec![181.0, 186.0, 195.0, 210.0])) as ArrayRef,
        ),
        (
            "mass",
            Arc::new(Float64Array::from(vec![3750.0, 3800.0, 3250.0, 4500.0])),
        ),
        (
            "species",
            Arc::new(StringArray::from(vec![
                "Adelie", "Adelie", "Gentoo", "Gentoo",
            ])),
        ),
    ])
    .unwrap()
}

/// The values of each member of `group` from its layer's scaled column.
fn member_values(
    chart: &Chart,
    resolved: &avenger_chart::resolve::Resolved,
    index: usize,
) -> Vec<Option<ArrayRef>> {
    let _ = chart;
    let group = &resolved.scales[index];
    (group.members.iter())
        .map(|member| {
            let layer = &resolved.tree.layers[member.layer];
            match layer.mark.encoding(member.channel)?.kind.as_ref()? {
                encoding::Kind::ScaledField(name) => layer.table.column_by_name(name).cloned(),
                _ => None,
            }
        })
        .collect()
}

/// The guides of `chart`, with each scale fitted from its members' columns.
fn with_guides<T>(
    chart: &Chart,
    check: impl FnOnce(&super::Guides, &[Option<FittingScale>]) -> T,
) -> T {
    let resolved = chart.resolve();
    let (style_tree, nodes, _) = tree::build(chart, &resolved, &kinds(&resolved));
    let styles = styles_of(&style_tree);
    let registry = Registry::new();
    let states = BTreeMap::new();
    let mut warnings = Vec::new();
    let mut positions: Vec<Option<FittingScale>> = Vec::new();
    let mut scales: Vec<Option<ConfiguredScale>> = Vec::new();
    for (index, group) in resolved.scales.iter().enumerate() {
        let values = member_values(chart, &resolved, index);
        let style = &styles[nodes.scales[index]];
        if group.is_position() {
            let values: Vec<_> = values
                .into_iter()
                .map(|values| values.map(|values| (values, None)))
                .collect();
            let inputs = fit::FitInputs {
                chart,
                registry: &registry,
                states: &states,
            };
            let defaults = fit_defaults(&resolved, index, &kinds(&resolved));
            let position =
                fit::position(&inputs, group, defaults, style, &values, None, false).unwrap();
            positions.push(Some(position.fitting));
            scales.push(None);
        } else {
            let inputs = fit::FitInputs {
                chart,
                registry: &registry,
                states: &states,
            };
            let defaults = fit_defaults(&resolved, index, &kinds(&resolved));
            let scale = fit::non_position(
                &inputs,
                group,
                defaults,
                style,
                &styles,
                &values,
                None,
                &mut warnings,
            )
            .unwrap();
            positions.push(None);
            scales.push(Some(scale));
        }
    }
    let engine = engine();
    let kinds = kinds(&resolved);
    let inputs = GuideInputs {
        chart,
        resolved: &resolved,
        nodes: &nodes,
        styles: &styles,
        engine: &engine,
        positions: &positions,
        scales: &scales,
        kinds: &kinds,
        lumps: &vec![None; scales.len()],
    };
    let guides = guides(&inputs).unwrap();
    check(&guides, &positions)
}

/// The labels of a symbol legend.
fn legend_labels(guide: &LegendGuide) -> Vec<String> {
    match guide {
        LegendGuide::Legend(legend) => (legend.marks(400.0).items.iter())
            .map(|item| item.label.clone())
            .collect(),
        LegendGuide::Colorbar(_) => panic!("a symbol legend"),
    }
}

#[test]
fn axes_stand_on_their_sides_and_a_discrete_legend_lists_its_categories() {
    let symbols = CartesianLayer::symbol(
        penguins(),
        SymbolMark::builder()
            .x("flipper")
            .y("mass")
            .color("species"),
    );
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    with_guides(&chart, |guides, _| {
        let sides: Vec<GuideSide> = guides.axes.iter().map(|axis| axis.side).collect();
        assert!(
            sides.contains(&GuideSide::Bottom) && sides.contains(&GuideSide::Left),
            "{sides:?}"
        );
        assert_eq!(guides.legends.len(), 1);
        assert_eq!(guides.legends[0].side, GuideSide::Right);
        assert_eq!(
            legend_labels(&guides.legends[0].guide),
            ["Adelie", "Gentoo"]
        );
    });
}

#[test]
fn legends_of_equal_categories_merge() {
    let symbols = CartesianLayer::symbol(
        penguins(),
        SymbolMark::builder()
            .x("flipper")
            .y("mass")
            .color("species")
            .shape("species"),
    );
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    with_guides(&chart, |guides, _| {
        assert_eq!(guides.legends.len(), 1);
        assert_eq!(
            legend_labels(&guides.legends[0].guide),
            ["Adelie", "Gentoo"]
        );
    });
}

/// Two columns whose categories happen to be equal show two legends, since legends merge by the
/// column that they encode.
#[test]
fn legends_of_different_columns_stay_apart() {
    let table = RecordBatch::try_from_iter([
        (
            "flipper",
            Arc::new(Float64Array::from(vec![181.0, 186.0])) as ArrayRef,
        ),
        ("mass", Arc::new(Float64Array::from(vec![3750.0, 3800.0]))),
        (
            "species",
            Arc::new(StringArray::from(vec!["Adelie", "Gentoo"])),
        ),
        (
            "guess",
            Arc::new(StringArray::from(vec!["Gentoo", "Adelie"])),
        ),
    ])
    .unwrap();
    let symbols = CartesianLayer::symbol(
        table,
        SymbolMark::builder()
            .x("flipper")
            .y("mass")
            .color("species")
            .shape("guess"),
    );
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    with_guides(&chart, |guides, _| assert_eq!(guides.legends.len(), 2));
}

/// A legend of more entries than `max-entries` shows one less and an entry that counts the rest.
#[test]
fn a_legend_past_its_max_entries_counts_the_rest() {
    let names: Vec<String> = (0..40).map(|index| format!("c{index:02}")).collect();
    let table = RecordBatch::try_from_iter([
        (
            "x",
            Arc::new(Float64Array::from_iter_values((0..40).map(f64::from))) as ArrayRef,
        ),
        ("name", Arc::new(StringArray::from(names.clone()))),
    ])
    .unwrap();
    let symbols = CartesianLayer::symbol(table, SymbolMark::builder().x("x").y("x").color("name"));
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    with_guides(&chart, |guides, _| {
        let labels = legend_labels(&guides.legends[0].guide);
        assert_eq!(labels.len(), 30);
        assert_eq!(labels[..29], names[..29]);
        assert_eq!(labels[29], "…11 more");
    });
}

/// An angle scale draws no legend unless its spec has one.
#[test]
fn an_angle_scale_draws_no_legend_by_default() {
    let symbols = |angle: EncodingBuilder| {
        let mark = SymbolMark::builder().x("flipper").y("mass").angle(angle);
        let layer = CartesianLayer::symbol(penguins(), mark);
        Chart::builder(Plot::cartesian([layer])).build().unwrap()
    };
    with_guides(&symbols(Encoding::scaled_field("flipper")), |guides, _| {
        assert!(guides.legends.is_empty())
    });
    let legend = Encoding::scaled_field("flipper").legend(Legend::builder());
    with_guides(&symbols(legend), |guides, _| {
        assert_eq!(guides.legends.len(), 1)
    });
}

#[test]
fn a_continuous_fill_draws_a_colorbar_and_a_size_a_legend_of_ticks() {
    let symbols = CartesianLayer::symbol(
        penguins(),
        SymbolMark::builder()
            .x("flipper")
            .y("mass")
            .fill("mass")
            .size("flipper"),
    );
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    with_guides(&chart, |guides, _| {
        assert_eq!(guides.legends.len(), 2);
        assert!(matches!(guides.legends[0].guide, LegendGuide::Colorbar(_)));
        let labels = legend_labels(&guides.legends[1].guide);
        assert!(labels.len() >= 2, "{labels:?}");
    });
}

#[test]
fn a_threshold_legend_has_an_entry_for_each_bin() {
    let threshold = avenger_scales::scales::threshold::ThresholdScale::configured(
        vec![10.0, 20.0],
        Arc::new(StringArray::from(vec!["a", "b", "c"])),
    );
    let symbols = CartesianLayer::symbol(penguins(), SymbolMark::builder().x("flipper").y("mass"));
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let (values, labels, _) = entries(
        &threshold,
        &Legend::default(),
        Some(5.0),
        &chart,
        &engine(),
        None,
    )
    .unwrap();
    assert_eq!(values.len(), 3);
    assert_eq!(labels, ["< 10", "10 – 20", "≥ 20"]);
}

/// A symbol at the largest value stays inside the plot: its domain reaches past the data by the
/// symbol's reach.
#[test]
fn a_position_fit_leaves_room_for_the_reach() {
    let symbols = CartesianLayer::symbol(penguins(), SymbolMark::builder().x("flipper").y("mass"));
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let resolved = chart.resolve();
    let (style_tree, nodes, _) = tree::build(&chart, &resolved, &kinds(&resolved));
    let styles = styles_of(&style_tree);
    let index = (resolved.scales.iter())
        .position(|group| group.channel == Channel::X)
        .unwrap();
    let group = &resolved.scales[index];
    let values = member_values(&chart, &resolved, index);
    let reach = vec![10.0; 4];
    let values: Vec<_> = (values.into_iter())
        .map(|values| values.map(|values| (values, Some((reach.clone(), reach.clone())))))
        .collect();
    let (registry, states) = (Registry::new(), BTreeMap::new());
    let inputs = fit::FitInputs {
        chart: &chart,
        registry: &registry,
        states: &states,
    };
    let defaults = fit_defaults(&resolved, index, &kinds(&resolved));
    let position = fit::position(
        &inputs,
        group,
        defaults,
        &styles[nodes.scales[index]],
        &values,
        None,
        false,
    )
    .unwrap();
    let at = position.fitting.at((0.0, 200.0)).unwrap();
    assert!(at.marks_fit);
    let (low, high) = at.scale.numeric_interval_domain().unwrap();
    assert!(low < 181.0 && high > 210.0, "{low} {high}");
    assert!(!position.clip);

    // An explicit domain clips its plot.
    let symbols = CartesianLayer::symbol(
        penguins(),
        SymbolMark::builder()
            .x(Encoding::scaled_field("flipper")
                .scale(Scale::linear(LinearScale::builder()).explicit([150.0, 250.0])))
            .y("mass"),
    );
    let clipped = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let resolved = clipped.resolve();
    let (style_tree, nodes, _) = tree::build(&clipped, &resolved, &kinds(&resolved));
    let styles = styles_of(&style_tree);
    let index = (resolved.scales.iter())
        .position(|group| group.channel == Channel::X)
        .unwrap();
    let inputs = fit::FitInputs {
        chart: &clipped,
        ..inputs
    };
    let position = fit::position(
        &inputs,
        &resolved.scales[index],
        fit_defaults(&resolved, index, &kinds(&resolved)),
        &styles[nodes.scales[index]],
        &[],
        None,
        false,
    )
    .unwrap();
    assert!(position.clip);
    let at = position.fitting.at((0.0, 200.0)).unwrap();
    assert_eq!(at.scale.numeric_interval_domain().unwrap(), (150.0, 250.0));
}

/// Two scales of one channel over equal categories, such as two independent color scales, keep a
/// legend each, so each shows its own swatches.
#[test]
fn legends_of_two_scales_of_one_channel_stay_apart() {
    let layer = || {
        CartesianLayer::symbol(
            penguins(),
            SymbolMark::builder()
                .x("flipper")
                .y("mass")
                .color("species"),
        )
    };
    let chart = Chart::builder(
        Plot::cartesian([layer(), layer()]).resolve(Resolve::builder().color(Sharing::Independent)),
    )
    .build()
    .unwrap();
    with_guides(&chart, |guides, _| assert_eq!(guides.legends.len(), 2));
}

/// The shapes of the symbols of a scene group and its groups.
fn swatch_shapes(group: &avenger_scenegraph::marks::group::SceneGroup) -> Vec<String> {
    use avenger_scenegraph::marks::mark::SceneMark;
    let mut shapes = Vec::new();
    for mark in &group.marks {
        match mark {
            SceneMark::Group(group) => shapes.extend(swatch_shapes(group)),
            SceneMark::Symbol(symbol) => {
                shapes.extend(symbol.shapes.iter().map(|shape| format!("{shape:?}")))
            }
            _ => {}
        }
    }
    shapes
}

/// The swatches of a legend draw the constant shape of its layer's marks.
#[test]
fn a_legend_draws_the_constant_shape_of_its_marks() {
    let symbols = CartesianLayer::symbol(
        penguins(),
        SymbolMark::builder()
            .x("flipper")
            .y("mass")
            .color("species")
            .shape(Encoding::direct_value("square")),
    );
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    with_guides(&chart, |guides, _| {
        let LegendGuide::Legend(legend) = &guides.legends[0].guide else {
            panic!("a symbol legend");
        };
        let shapes = swatch_shapes(&legend.marks(400.0).group);
        let square = format!("{:?}", SymbolShape::from_vega_str("square").unwrap());
        assert!(
            !shapes.is_empty() && shapes.iter().all(|shape| *shape == square),
            "{shapes:?}"
        );
    });
}

#[test]
fn same_leaf_values_and_unwrap_struct_column_edge_cases() {
    use arrow::datatypes::{DataType, Field};

    let reversed_labeled = Arc::new(StructArray::from(vec![
        (
            Arc::new(Field::new("label", DataType::Utf8, false)),
            Arc::new(StringArray::from(vec!["Web Store", "Retail Store"])) as ArrayRef,
        ),
        (
            Arc::new(Field::new("key", DataType::Utf8, false)),
            Arc::new(StringArray::from(vec!["Web", "Store"])) as ArrayRef,
        ),
    ])) as ArrayRef;
    let plain_key = Arc::new(StringArray::from(vec!["Web", "Store"])) as ArrayRef;
    let wrong_key = Arc::new(StringArray::from(vec!["Store", "Web"])) as ArrayRef;

    // 1. Reversed `{label, key}` order matches plain `StringArray` key (and rejects mismatch).
    assert!(super::same_leaf_values(&reversed_labeled, &plain_key));
    assert!(!super::same_leaf_values(&reversed_labeled, &wrong_key));

    // 2. Dictionary-wrapped `{label, key}` matches plain `StringArray` key.
    let dict_labeled = Arc::new(
        DictionaryArray::try_new(Int32Array::from(vec![0, 1]), reversed_labeled.clone()).unwrap(),
    ) as ArrayRef;
    assert!(super::same_leaf_values(&dict_labeled, &plain_key));
    assert!(!super::same_leaf_values(&dict_labeled, &wrong_key));

    // 3. `Utf8` matches `Utf8View` and `LargeUtf8`.
    let view_key = Arc::new(StringViewArray::from(vec!["Web", "Store"])) as ArrayRef;
    let large_key = Arc::new(LargeStringArray::from(vec!["Web", "Store"])) as ArrayRef;
    assert!(super::same_leaf_values(&plain_key, &view_key));
    assert!(super::same_leaf_values(&plain_key, &large_key));
    assert!(super::same_leaf_values(&view_key, &large_key));

    // 4. `unwrap_struct_column` unwraps a dictionary-encoded `StructArray`.
    let outer_struct = Arc::new(StructArray::from(vec![
        (
            Arc::new(Field::new("region", DataType::Utf8, false)),
            Arc::new(StringArray::from(vec!["East", "West"])) as ArrayRef,
        ),
        (
            Arc::new(Field::new("product", DataType::Utf8, false)),
            plain_key,
        ),
    ])) as ArrayRef;
    let dict_struct =
        Arc::new(DictionaryArray::try_new(Int32Array::from(vec![0, 1]), outer_struct).unwrap())
            as ArrayRef;
    let unwrapped = super::unwrap_struct_column(&dict_struct).expect("unwrapped struct");
    assert_eq!(unwrapped.as_struct_opt().unwrap().num_columns(), 2);
}

fn bar_data() -> RecordBatch {
    RecordBatch::try_from_iter([
        (
            "cat",
            Arc::new(StringArray::from(vec!["A", "B", "C", "D", "E"])) as ArrayRef,
        ),
        (
            "series",
            Arc::new(StringArray::from(vec!["S1", "S2", "S1", "S2", "S1"])),
        ),
        (
            "val",
            Arc::new(Float64Array::from(vec![10.0, 20.0, 15.0, 25.0, 12.0])),
        ),
    ])
    .unwrap()
}

fn legend_symbols(guide: &LegendGuide) -> Vec<avenger_scenegraph::marks::symbol::SceneSymbolMark> {
    use avenger_scenegraph::marks::mark::SceneMark;
    fn walk(
        group: &avenger_scenegraph::marks::group::SceneGroup,
        out: &mut Vec<avenger_scenegraph::marks::symbol::SceneSymbolMark>,
    ) {
        for mark in &group.marks {
            match mark {
                SceneMark::Group(group) => walk(group, out),
                SceneMark::Symbol(symbol) => out.push(symbol.clone()),
                _ => {}
            }
        }
    }
    let LegendGuide::Legend(legend) = guide else {
        panic!("expected symbol legend");
    };
    let mut out = Vec::new();
    walk(&legend.marks(400.0).group, &mut out);
    out
}

fn to_hex(color: &avenger_color::ColorOrGradient) -> String {
    let avenger_color::ColorOrGradient::Color([r, g, b, _]) = color else {
        panic!("expected solid color, got {color:?}");
    };
    format!(
        "#{:02x}{:02x}{:02x}",
        (r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (b.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

#[test]
fn pattern_legend_swatch_styling() {
    let fill_hex = |s: &avenger_scenegraph::marks::symbol::SceneSymbolMark| {
        to_hex(&s.fill.as_vec(1, s.indices.as_ref())[0])
    };
    let stroke_hex = |s: &avenger_scenegraph::marks::symbol::SceneSymbolMark| {
        to_hex(&s.stroke.as_vec(1, s.indices.as_ref())[0])
    };
    let stroke_width = |s: &avenger_scenegraph::marks::symbol::SceneSymbolMark| {
        s.stroke_width.as_vec(1, s.indices.as_ref())[0]
    };
    let size = |s: &avenger_scenegraph::marks::symbol::SceneSymbolMark| {
        s.size.as_vec(1, s.indices.as_ref())[0]
    };
    let alpha = |s: &avenger_scenegraph::marks::symbol::SceneSymbolMark| {
        let avenger_color::ColorOrGradient::Color([_, _, _, a]) =
            s.fill.as_vec(1, s.indices.as_ref())[0]
        else {
            panic!("expected solid color");
        };
        a
    };
    let legends_of = |chart: &Chart| {
        with_guides(chart, |guides, _| {
            guides
                .legends
                .iter()
                .map(|slot| legend_symbols(&slot.guide))
                .collect::<Vec<_>>()
        })
    };

    // 1. Bare `pattern`: keeps default mark fill (#4c78a8) and pattern swatch size (196).
    let bare = Chart::builder(Plot::cartesian([CartesianLayer::bar(
        bar_data(),
        BarMark::builder().x("cat").y("val").pattern("cat"),
    )]))
    .build()
    .unwrap();
    let legends = legends_of(&bare);
    assert_eq!(legends.len(), 1);
    for s in &legends[0] {
        assert_eq!(fill_hex(s), "#4c78a8");
        assert_eq!(size(s), 196.0);
    }

    // 2. Constant `color` + `pattern`: keeps constant red fill and size 196.
    let constant_color = Chart::builder(Plot::cartesian([CartesianLayer::bar(
        bar_data(),
        BarMark::builder()
            .x("cat")
            .y("val")
            .color(Encoding::direct_value("#e45756"))
            .pattern("series"),
    )]))
    .build()
    .unwrap();
    let legends = legends_of(&constant_color);
    assert_eq!(legends.len(), 1);
    for s in &legends[0] {
        assert_eq!(fill_hex(s), "#e45756");
        assert_eq!(size(s), 196.0);
    }

    // 3. Separate `color` & `pattern`: color keeps tableau10 / size 30; pattern gets neutral swatch.
    let separate = Chart::builder(Plot::cartesian([CartesianLayer::bar(
        bar_data(),
        BarMark::builder()
            .x("cat")
            .y("val")
            .color("cat")
            .pattern("series"),
    )]))
    .build()
    .unwrap();
    let legends = legends_of(&separate);
    assert_eq!(legends.len(), 2);
    assert_eq!(fill_hex(&legends[0][0]), "#4c78a8");
    assert_eq!(size(&legends[0][0]), 30.0);
    for s in &legends[1] {
        assert_eq!(fill_hex(s), "#d9d9d9");
        assert_eq!(stroke_hex(s), "#888888");
        assert_eq!(stroke_width(s), 1.0);
        assert_eq!(size(s), 196.0);
    }

    // 4. Merged `color` + `pattern` on same field: keeps series colors and size 196.
    let merged = Chart::builder(Plot::cartesian([CartesianLayer::bar(
        bar_data(),
        BarMark::builder()
            .x("cat")
            .y("val")
            .color("series")
            .pattern("series"),
    )]))
    .build()
    .unwrap();
    let legends = legends_of(&merged);
    assert_eq!(legends.len(), 1);
    assert_eq!(fill_hex(&legends[0][0]), "#4c78a8");
    assert_eq!(fill_hex(&legends[0][1]), "#f58518");
    for s in &legends[0] {
        assert_eq!(size(s), 196.0);
    }

    // 5. Merged non-color (`shape`) + `pattern` with separate `color`: neutral swatch from pattern node.
    let merged_shape = Chart::builder(Plot::cartesian([CartesianLayer::symbol(
        bar_data(),
        SymbolMark::builder()
            .x("cat")
            .y("val")
            .color("cat")
            .shape("series")
            .pattern("series"),
    )]))
    .build()
    .unwrap();
    let legends = legends_of(&merged_shape);
    assert_eq!(legends.len(), 2);
    for s in &legends[1] {
        assert_eq!(fill_hex(s), "#d9d9d9");
        assert_eq!(stroke_hex(s), "#888888");
        assert_eq!(stroke_width(s), 1.0);
        assert_eq!(size(s), 196.0);
    }

    // 6. Constant `fill` overriding data-encoded `color`: pattern legend keeps constant fill.
    let constant_fill = Chart::builder(Plot::cartesian([CartesianLayer::bar(
        bar_data(),
        BarMark::builder()
            .x("cat")
            .y("val")
            .color("cat")
            .fill(Encoding::direct_value("#e45756"))
            .pattern("series"),
    )]))
    .build()
    .unwrap();
    let legends = legends_of(&constant_fill);
    assert_eq!(legends.len(), 2);
    for s in &legends[1] {
        assert_eq!(fill_hex(s), "#e45756");
    }

    // 7. Unfilled symbol: transparent with `color`, neutral with explicit `fill`.
    let unfilled_color = Chart::builder(Plot::cartesian([CartesianLayer::symbol(
        bar_data(),
        SymbolMark::builder()
            .x("cat")
            .y("val")
            .filled(false)
            .color("cat")
            .pattern("series"),
    )]))
    .build()
    .unwrap();
    let legends = legends_of(&unfilled_color);
    assert_eq!(legends.len(), 2);
    for s in &legends[1] {
        assert_eq!(alpha(s), 0.0);
    }

    let unfilled_fill = Chart::builder(Plot::cartesian([CartesianLayer::symbol(
        bar_data(),
        SymbolMark::builder()
            .x("cat")
            .y("val")
            .filled(false)
            .fill("cat")
            .pattern("series"),
    )]))
    .build()
    .unwrap();
    let legends = legends_of(&unfilled_fill);
    assert_eq!(legends.len(), 2);
    for s in &legends[1] {
        assert_eq!(fill_hex(s), "#d9d9d9");
        assert_eq!(stroke_hex(s), "#888888");
    }

    // 8. Constant `size` uses max(swatch_size, mark_size).
    for (mark_size, expected) in [(400.0, 400.0), (16.0, 196.0)] {
        let sized = Chart::builder(Plot::cartesian([CartesianLayer::symbol(
            bar_data(),
            SymbolMark::builder()
                .x("cat")
                .y("val")
                .size(Encoding::direct_value(mark_size))
                .pattern("series"),
        )]))
        .build()
        .unwrap();
        let legends = legends_of(&sized);
        assert_eq!(legends.len(), 1);
        for s in &legends[0] {
            assert_eq!(size(s), expected);
        }
    }

    // 9. NULL category variant keeps neutral swatch fill and stroke instead of default mark color.
    let null_data = RecordBatch::try_from_iter([
        (
            "cat",
            Arc::new(StringArray::from(vec![Some("A"), None, Some("B")])) as ArrayRef,
        ),
        (
            "series",
            Arc::new(StringArray::from(vec!["S1", "S2", "S1"])),
        ),
        ("val", Arc::new(Float64Array::from(vec![10.0, 20.0, 15.0]))),
    ])
    .unwrap();
    let with_null = Chart::builder(Plot::cartesian([CartesianLayer::bar(
        null_data,
        BarMark::builder()
            .x("cat")
            .y("val")
            .color("series")
            .pattern("cat"),
    )]))
    .build()
    .unwrap();
    let legends = legends_of(&with_null);
    assert_eq!(legends.len(), 2);
    assert_eq!(legends[1].len(), 3);
    for s in &legends[1] {
        assert_eq!(fill_hex(s), "#d9d9d9");
        assert_eq!(stroke_hex(s), "#888888");
        assert_eq!(stroke_width(s), 1.0);
    }
}
