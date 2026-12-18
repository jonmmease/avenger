//! Geometry fixtures, including border-box measurements from Chrome 159.0.8154.59
//! (900 × 700, scale 1). A fixture uses display:flex, box-sizing:border-box,
//! no borders or margins, zero gaps and min-width:0 unless indicated. Compare
//! getBoundingClientRect() edges relative to the parent before pixel snapping.
use avenger_layout::{
    Direction, Distribute, Edges, Flex, FlexItem, FlexWrap, Flow, Grid, GridSlot, Layout,
    LayoutError, Leaf, Measure, Measurement, Overlay, PathStep, Placement, Position, Rect,
    RegionKind, Side, Size, Slab, Solution, SolveOptions, Track, Warning,
};

type Item = FlexItem<usize>;
fn item(id: usize, basis: f32) -> Item {
    FlexItem::new(Leaf::new().id(id)).basis(basis)
}

fn solve(layout: impl Into<Layout>, width: f32, height: f32) -> Solution<usize> {
    layout
        .into()
        .solve(&SolveOptions::sized(width, height))
        .unwrap()
}

fn slot(result: &Solution<usize>, id: usize) -> Rect {
    result.region(&id).unwrap().slot
}

fn lines(result: &Solution<usize>) -> usize {
    let root = result.at_path(&[]).unwrap();
    assert!(root.kind.tracks().is_none());
    let RegionKind::Flex { lines, .. } = &root.kind else {
        panic!("expected flex")
    };
    lines.len()
}

#[test]
fn each_line_redistributes_from_original_bases_on_both_axes() {
    let check = |length: f32, items: Vec<Item>, want: &[f32]| {
        for dir in Direction::BOTH {
            let container = match dir {
                Direction::Horizontal => Flex::row(),
                Direction::Vertical => Flex::column(),
            };
            let solution = solve(
                items.iter().cloned().fold(container, Flex::item),
                length,
                length,
            );
            let mut cursor = 0.;
            for (index, &size) in want.iter().enumerate() {
                let rect = slot(&solution, index);
                let (start, extent) = match dir {
                    Direction::Horizontal => (rect.x, rect.width),
                    Direction::Vertical => (rect.y, rect.height),
                };
                assert!(
                    (start - cursor).abs() < 0.05 && (extent - size).abs() < 0.05,
                    "{dir:?} {index} in {length} expected {cursor} + {size}, got {rect:?}"
                );
                cursor += size;
            }
        }
    };
    check(300., vec![item(0, 100.).grow(0.5)], &[200.]);
    check(
        400.,
        vec![item(0, 100.).grow(0.5).max(140.), item(1, 100.).grow(0.5)],
        &[140., 200.],
    );
    check(
        150.,
        vec![item(0, 100.).shrink(0.25), item(1, 100.).shrink(0.25)],
        &[87.5, 87.5],
    );
    check(
        115.,
        vec![
            item(0, 10.).min(100.).shrink(0.1),
            item(1, 100.).shrink(0.1),
        ],
        &[100., 91.5],
    );
    check(
        240.,
        vec![item(0, 200.).min(180.), item(1, 100.)],
        &[180., 60.],
    );
    check(
        180.,
        vec![item(0, 200.).max(100.), item(1, 100.)],
        &[100., 80.],
    );
    check(
        180.,
        vec![
            item(0, 0.).min(100.).grow(1.),
            item(1, 0.).min(50.).grow(1.),
        ],
        &[100., 80.],
    );
    check(
        360.,
        vec![
            item(0, 100.).min(130.).grow(1.),
            item(1, 100.).max(110.).grow(1.),
            item(2, 100.).grow(1.),
        ],
        &[130., 110., 120.],
    );
    check(
        150.,
        vec![item(0, 200.).shrink(0.), item(1, 0.)],
        &[200., 0.],
    );
}

#[test]
fn shrink_uses_inner_bases_but_budgets_outer_sizes() {
    let padded = |basis| {
        FlexItem::new(
            Leaf::new()
                .id(0)
                .border(Edges::new(6., 0., 4., 0.))
                .padding(Edges::new(30., 0., 0., 0.)),
        )
        .basis(basis)
    };
    let result = solve(
        Flex::row().item(padded(100.)).item(item(1, 100.)),
        150.,
        10.,
    );
    assert_eq!(
        [slot(&result, 0).width, slot(&result, 1).width],
        [81.25, 68.75]
    );
    // Growth starts at the sum of the insets when the specified basis is smaller.
    let result = solve(
        Flex::row()
            .item(padded(20.).grow(1.))
            .item(item(1, 20.).grow(1.)),
        100.,
        10.,
    );
    assert_eq!([slot(&result, 0).width, slot(&result, 1).width], [60., 40.]);
    let result = solve(Flex::row().item(padded(20.)).item(item(1, 100.)), 50., 10.);
    assert_eq!([slot(&result, 0).width, slot(&result, 1).width], [40., 10.]);
}

fn cards(mode: FlexWrap) -> Layout {
    Flex::wrap(mode)
        .row_gap(0.)
        .gap(10.)
        .item(item(0, 100.).grow(1.))
        .item(item(1, 100.).grow(2.))
        .item(item(2, 100.).grow(1.))
        .into()
}

#[test]
fn wrapped_lines_use_their_own_surplus_and_reflow_without_changing_identity() {
    let mut measured = cards(FlexWrap::Greedy)
        .measure(&SolveOptions::sized(320., 80.), &mut ())
        .unwrap();
    assert_eq!(lines(measured.solution()), 1);
    let small = measured.remeasure(Size::new(300., 80.), &mut ()).unwrap();
    assert_eq!(lines(small), 2);
    assert_eq!(slot(small, 0), Rect::new(0., 0., 130., 40.));
    assert_eq!(slot(small, 1), Rect::new(140., 0., 160., 40.));
    assert_eq!(slot(small, 2), Rect::new(0., 40., 300., 40.));
    assert_eq!(small.region(&2).unwrap().path, [PathStep::Child(2)]);
    assert_eq!(lines(&measured.resize(Size::new(320., 80.)).unwrap()), 1);
    let fallback = cards(FlexWrap::OnePerLine);
    let small = solve(fallback.clone(), 319., 60.);
    assert_eq!(lines(&small), 3);
    assert_eq!(slot(&small, 2), Rect::new(0., 40., 319., 20.));
    assert_eq!(lines(&solve(fallback, 320., 60.)), 1);
}

#[test]
fn breaking_uses_bounded_sizes_before_shrink_and_before_snapping() {
    let make = |mode| {
        Flex::wrap(mode)
            .gap(10.)
            .item(item(0, 120.).min(80.))
            .item(item(1, 120.).min(80.))
    };
    assert_eq!(
        slot(&solve(make(FlexWrap::NoWrap), 230., 60.), 0).width,
        110.
    );
    let wrap: Layout = make(FlexWrap::Greedy).into();
    for ratio in [None, Some(1.), Some(2.)] {
        for (width, count) in [(249.9, 2), (250., 1)] {
            let result = wrap
                .solve(&SolveOptions {
                    pixel_ratio: ratio,
                    ..SolveOptions::sized(width, 60.)
                })
                .unwrap();
            assert_eq!(lines(&result), count);
            assert_eq!(slot(&result, 0).width, 120.);
        }
        let row: Layout = (0..7)
            .fold(Flex::row(), |row, i| row.item(item(i, 0.).grow(1.)))
            .into();
        let result = row
            .solve(&SolveOptions {
                pixel_ratio: ratio,
                ..SolveOptions::sized(100., 20.)
            })
            .unwrap();
        for i in 1..7 {
            assert!((slot(&result, i - 1).right() - slot(&result, i).x).abs() < 0.001);
        }
        assert_eq!(slot(&result, 6).right(), 100.);
    }
}

#[test]
fn a_large_first_item_does_not_enlarge_later_lines_or_a_fixed_grid_cell() {
    let make = || {
        Flex::wrap(FlexWrap::Greedy)
            .gap(10.)
            .item(item(0, 200.).min(200.))
            .item(item(1, 90.).min(90.).grow(1.))
            .item(item(2, 90.).min(90.))
    };
    for layout in [
        Layout::from(make()),
        Flex::column().child(make()).into(),
        Grid::new([Track::px(150.)], [Track::auto()])
            .child(GridSlot::new(0, 0), make())
            .into(),
    ] {
        let result = solve(layout, 150., 20.);
        assert_eq!(slot(&result, 1), Rect::new(0., 10., 150., 0.));
        assert_eq!(slot(&result, 2).y, 20.);
    }
}

#[test]
fn alignment_adds_equal_height_to_lines_and_respects_overrides() {
    let wrap = Flex::wrap(FlexWrap::Greedy)
        .row_gap(10.)
        .align_items(Placement::fit(Position::Start))
        .item(
            FlexItem::new(Leaf::new().min_height(20.).id(0))
                .length(60.)
                .align_self(Placement::default()),
        )
        .item(
            FlexItem::new(Leaf::new().min_height(30.).id(1))
                .length(60.)
                .align_self(Placement::fit(Position::End)),
        );
    let result = solve(wrap, 60., 100.);
    assert_eq!(slot(&result, 0), Rect::new(0., 0., 60., 40.));
    assert_eq!(slot(&result, 1), Rect::new(0., 70., 60., 30.));
    let single = Flex::wrap(FlexWrap::Greedy)
        .justify_content(Distribute::SpaceBetween)
        .align_items(Placement::fit(Position::End))
        .child(Leaf::new().id(0).min_width(30.).min_height(30.));
    assert_eq!(
        slot(&solve(single, 60., 100.), 0),
        Rect::new(0., 70., 30., 30.)
    );

    let row = Flex::row()
        .justify_content(Distribute::SpaceBetween)
        .item(item(0, 60.))
        .item(item(1, 60.));
    assert_eq!(slot(&solve(row, 400., 24.), 1).x, 340.);
}

#[test]
fn natural_and_minimum_sizes_are_distinct_from_the_flex_basis() {
    for (basis, grow, shrink, width, min) in [
        (0., 1., 1., 100., 0.),
        (180., 1., 1., 100., 0.),
        (60., 0., 1., 60., 0.),
        (180., 1., 0., 180., 180.),
    ] {
        let layout: Layout = Flex::row()
            .item(
                FlexItem::new(Leaf::new().id(0).max_content(Size::new(100., 20.)))
                    .basis(basis)
                    .grow(grow)
                    .shrink(shrink),
            )
            .into();
        let measured = layout.measure(&SolveOptions::default(), &mut ()).unwrap();
        assert_eq!(measured.solution().size().width, width);
        assert_eq!(measured.min_size().unwrap().width, min);
    }
}

#[test]
fn an_open_row_places_natural_contributions_without_a_second_round_of_flexing() {
    let cards = cards(FlexWrap::Greedy)
        .solve(&SolveOptions::default())
        .unwrap();
    assert_eq!(cards.size().width, 320.);
    assert_eq!(lines(&cards), 1);
    let leaf = |id, width| FlexItem::new(Leaf::new().id(id).max_content(Size::new(width, 20.)));
    let layout: Layout = Flex::wrap(FlexWrap::Greedy)
        .item(leaf(0, 100.).basis(180.).shrink(0.5))
        .item(leaf(1, 40.).basis(0.).grow(0.5))
        .item(leaf(2, 0.).basis(50.))
        .into();
    let result = layout.solve(&SolveOptions::default()).unwrap();
    assert_eq!(lines(&result), 1);
    assert_eq!(result.size().width, 140.);
    assert_eq!([0, 1, 2].map(|id| slot(&result, id).width), [100., 40., 0.]);
    assert!(result.warnings().is_empty());
}

#[test]
fn wrapped_lines_keep_their_required_height_and_clear_trailing_guides() {
    let panel = |id| {
        Leaf::new()
            .id(id)
            .min_size(Size::new(100., 20.))
            .max_content(Size::new(100., 60.))
    };
    let layout: Layout = Flex::wrap(FlexWrap::Greedy)
        .child(panel(0))
        .child(panel(1))
        .slab(Side::Right, Slab::new().id(2).min_width(20.))
        .slab(Side::Bottom, Slab::new().id(3).min_height(10.))
        .into();
    let measured = layout
        .measure(&SolveOptions::sized(80., 60.), &mut ())
        .unwrap();
    assert_eq!(measured.min_size().unwrap(), Size::new(120., 130.));
    let result = measured.solution();
    assert_eq!(slot(result, 1), Rect::new(0., 60., 100., 60.));
    assert_eq!(slot(result, 2).x, 100.);
    assert_eq!(slot(result, 3).y, 120.);
    assert!(
        !result
            .warnings()
            .iter()
            .any(|w| matches!(w, Warning::Overlap { .. }))
    );
}

#[test]
fn snapping_preserves_hard_floors_after_collecting_lines() {
    for ratio in [1., 2.] {
        let leaf = |id| Leaf::new().id(id).min_width(10.4);
        let layout: Layout = Flex::wrap(FlexWrap::Greedy)
            .child(leaf(0))
            .child(leaf(1))
            .into();
        let result = layout
            .solve(&SolveOptions {
                pixel_ratio: Some(ratio),
                ..SolveOptions::sized(20.8, 20.)
            })
            .unwrap();
        assert_eq!(lines(&result), 1);
        assert_eq!(slot(&result, 0).right(), slot(&result, 1).x);
        for id in 0..2 {
            assert!(result.region(&id).unwrap().content.width >= 10.4);
        }
    }
}

#[test]
fn wrapping_uses_the_same_snapped_borders_as_placement() {
    let card = |id| {
        Leaf::new()
            .id(id)
            .content_bounds(Size::new(60., 0.), Size::new(f32::INFINITY, f32::INFINITY))
            .border(Edges::all(1.25))
    };
    let row: Layout = Flex::wrap(FlexWrap::Greedy)
        .child(card(0))
        .child(card(1))
        .into();
    let options = SolveOptions {
        pixel_ratio: Some(1.25),
        ..SolveOptions::sized(126.5, 80.)
    };
    let measured = row.measure(&options, &mut ()).unwrap();
    for (width, expected) in [(126.5, 1), (126.3, 2), (126.5, 1)] {
        let result = measured.resize(Size::new(width, 80.)).unwrap();
        let fresh = row
            .solve(&SolveOptions {
                width: Some(width),
                ..options
            })
            .unwrap();
        assert_eq!(result.region(&0), fresh.region(&0));
        assert_eq!(lines(&result), expected);
        let r = result.region(&0).unwrap();
        assert_eq!(r.padding, r.content);
        assert_eq!(r.border_widths, Edges::all(1.6));
        assert_eq!(r.padding.x, r.boxed.x + 1.6);
        assert!(r.content.width >= 60.);
        assert!((r.boxed.width - r.content.width - 3.2).abs() < 0.001);
    }
}

#[test]
fn a_soft_minimum_contributes_to_the_natural_width_of_a_column() {
    let layout: Layout = Flex::column()
        .child(
            Leaf::new()
                .id(0)
                .min_content_width(70.)
                .place(Direction::Horizontal, Placement::fit(Position::Start)),
        )
        .into();
    let natural = layout.solve(&SolveOptions::default()).unwrap();
    assert_eq!(natural.region(&0).unwrap().content.width, 70.);
    assert_eq!(
        solve(layout, 40., 20.).region(&0).unwrap().content.width,
        40.
    );
}

#[test]
fn an_explicit_minimum_only_removes_soft_requirements() {
    let leaf = || Leaf::new().id(0).min_content_width(120.).min_width(80.);
    let width = |item| slot(&solve(Flex::row().item(item), 60., 20.), 0).width;
    assert_eq!(width(FlexItem::new(leaf()).basis(60.)), 120.);
    assert_eq!(width(FlexItem::new(leaf()).max(90.)), 90.);
    assert_eq!(width(FlexItem::new(leaf()).min(0.)), 80.);
    let result = solve(
        Flex::row().item(FlexItem::new(leaf()).length(60.)),
        400.,
        20.,
    );
    assert_eq!(slot(&result, 0).width, 60.);
    assert_eq!(result.region(&0).unwrap().content.width, 80.);
    assert!(matches!(
        result.warnings().as_slice(),
        [Warning::FlexOverflow {
            direction: Direction::Horizontal,
            excess: 20.,
            ..
        }]
    ));
}

#[derive(Default)]
struct Label {
    minimum: Option<f32>,
    calls: usize,
}

impl Measure<usize> for Label {
    fn min_content_width(&mut self, _: &usize) -> Option<f32> {
        self.calls += 1;
        self.minimum
    }

    fn height(&mut self, _: &usize, width: f32) -> Option<Measurement> {
        // Three unbreakable runs of 70, 60 and 50. The last two fit together at 110.
        assert!(width >= 0.);
        Some(Measurement::from(if width >= 180. {
            10.
        } else if width >= 110. {
            20.
        } else {
            30.
        }))
    }
}

#[test]
fn intrinsic_measurement_is_lazy_shared_and_invalidated_with_the_content() {
    let opts = SolveOptions::sized(50., 40.);
    let mut label = Label::default();
    let leaf: Layout = Leaf::new().id(0).into();
    leaf.measure(&opts, &mut label).unwrap();
    assert_eq!(label.calls, 0);
    let layout: Layout = Flex::row().child(leaf).into();
    let mut measured = layout.measure(&opts, &mut label).unwrap();
    assert_eq!(label.calls, 1);
    // No width or height answers can mask an invalidated intrinsic answer.
    let mut absent = layout.measure(&opts, &mut ()).unwrap();
    absent.forget(&0);
    assert_eq!(absent.resize(Size::new(50., 40.)).unwrap().stale(), [0]);
    measured.forget(&0);
    let small = Size::new(50., 40.);
    assert_eq!(measured.resize(small).unwrap().stale(), [0]);
    label.minimum = Some(70.);
    assert_eq!(
        slot(measured.remeasure(small, &mut label).unwrap(), 0).width,
        70.
    );
    assert_eq!(label.calls, 2);
    let keyed = |id| Leaf::new().id(id).content_key("same");
    let shared: Layout = Flex::row().child(keyed(0)).child(keyed(1)).into();
    let previous = shared.measure(&opts, &mut label).unwrap();
    assert_eq!(label.calls, 3);
    let next: Layout = Flex::row().child(keyed(2)).into();
    let result = next.measure_reusing(&previous, &opts, &mut label).unwrap();
    assert_eq!(slot(result.solution(), 2).width, 70.);
    assert_eq!(label.calls, 3);
}

#[test]
fn wrapped_label_remeasures_at_its_final_inner_width() {
    let leaf = || {
        Leaf::new()
            .id(0)
            .min_content_width(10.)
            .padding(Edges::new(8., 0., 0., 0.))
            .border(Edges::new(2., 0., 2., 0.))
            .max_content(Size::new(180., 0.))
    };
    for (sizing, narrow) in [
        (FlexItem::new(leaf()), 82.),
        (FlexItem::new(leaf()).min(0.), 50.),
    ] {
        let layout: Layout = Flex::row()
            .align_items(Placement::fit(Position::Start))
            .item(sizing)
            .into();
        let mut label = Label {
            minimum: Some(70.),
            calls: 0,
        };
        let mut measured = layout
            .measure(&SolveOptions::default(), &mut label)
            .unwrap();
        for (width, w, h) in [
            (200., 192., 10.),
            (140., 140., 20.),
            (50., narrow, 30.),
            (200., 192., 10.),
        ] {
            let size = Size::new(width, 100.);
            let live = measured.remeasure(size, &mut label).unwrap();
            assert_eq!(slot(live, 0), Rect::new(0., 0., w, h));
            let fresh = layout
                .measure(&SolveOptions::sized(width, 100.), &mut label)
                .unwrap();
            assert_eq!(slot(live, 0), slot(fresh.solution(), 0));
            assert_eq!(
                slot(&measured.resize(size).unwrap(), 0),
                slot(fresh.solution(), 0)
            );
        }
    }
}

#[test]
fn a_width_answer_can_force_a_new_line_after_measuring_height() {
    struct Widget;
    impl Measure<usize> for Widget {
        fn width(&mut self, id: &usize, height: f32) -> Option<Measurement> {
            (*id == 0 && height > 0.).then(|| Measurement::from(80.))
        }
    }
    let layout: Layout = Flex::wrap(FlexWrap::Greedy)
        .item(item(0, 50.))
        .item(item(1, 50.))
        .into();
    let measured = layout
        .measure(&SolveOptions::sized(100., 40.), &mut Widget)
        .unwrap();
    assert_eq!(lines(measured.solution()), 2);
    assert_eq!(slot(measured.solution(), 1), Rect::new(0., 20., 50., 20.));
    assert_eq!(lines(&measured.resize(Size::new(130., 40.)).unwrap()), 1);
}

#[test]
fn a_column_reserves_the_reflowed_height_before_sizing_its_other_children() {
    let cards = Flex::wrap(FlexWrap::Greedy)
        .child(Leaf::new().min_width(60.).min_height(20.))
        .child(Leaf::new().min_width(60.).min_height(20.));
    let column: Layout = Flex::column()
        .child(cards)
        .item(item(0, 100.))
        .item(FlexItem::new(Leaf::new().id(1)).length(10.))
        .into();
    let measured = column
        .measure(&SolveOptions::sized(120., 100.), &mut ())
        .unwrap();
    for (width, top) in [(120., 20.), (119., 40.), (120., 20.)] {
        let result = measured.resize(Size::new(width, 100.)).unwrap();
        assert_eq!(slot(&result, 0), Rect::new(0., top, width, 90. - top));
        assert_eq!(slot(&result, 1), Rect::new(0., 90., width, 10.));
    }
}

#[test]
fn nested_grids_flex_and_overlay_solve_in_dependency_order() {
    let grid = |child: Layout| {
        Grid::new([Track::fr(1.)], [Track::fr(1.)]).child(GridSlot::new(0, 0), child)
    };
    let inside = grid(Leaf::new().id(0).min_width(40.).into());
    let row = Flex::row()
        .item(FlexItem::new(inside).grow(1.))
        .item(item(1, 30.))
        .overlay(Overlay::new(Flex::row().item(item(2, 0.).grow(1.))));
    let result = solve(grid(row.into()), 200., 40.);
    assert_eq!(slot(&result, 0).width, 170.);
    assert_eq!(slot(&result, 2).width, 200.);
    let inner = Flex::row().child(Leaf::new().id(3).min_width(40.));
    let flow = Flow::new([inner]);
    assert_eq!(
        slot(&solve(Flex::column().child(flow), 60., 30.), 3).width,
        40.
    );
}

#[test]
fn flex_children_contain_their_own_guides_across_outer_sharing_rules() {
    let panel = |id, width| {
        Leaf::new()
            .content_bounds(Size::new(25., 0.), Size::new(f32::INFINITY, f32::INFINITY))
            .id(id)
            .slab(
                Side::Left,
                Slab::new()
                    .id(id + 2)
                    .tag("axis")
                    .content_key("y")
                    .min_width(width),
            )
    };
    let row = Flex::row().child(panel(0, 10.)).child(panel(1, 20.));
    let layout: Layout = Grid::new([Track::auto()], [Track::auto()])
        .child(GridSlot::new(0, 0), row)
        .match_tag("axis")
        .merge_tag("axis")
        .into();
    let result = layout.solve(&SolveOptions::default()).unwrap();
    assert_eq!(result.size().width, 80.);
    assert_eq!(result.region(&0).unwrap().content.x, 10.);
    assert_eq!(result.region(&1).unwrap().content.x, 55.);
    assert_eq!(slot(&result, 2).width, 10.);
    assert_eq!(slot(&result, 3).width, 20.);
}

#[test]
fn a_guide_on_an_independent_container_blocks_a_run_in_the_outer_table() {
    let panel = |id| -> Layout {
        Leaf::new()
            .min_width(40.)
            .slab(
                Side::Left,
                Slab::new()
                    .id(id)
                    .tag("title")
                    .content_key("y")
                    .min_width(12.),
            )
            .into()
    };
    let axis = Slab::new().tag("axis").min_width(10.);
    let child = Leaf::new().min_width(40.);
    let flex = Flex::row()
        .child(child.clone())
        .slab(Side::Left, axis.clone());
    let grid = Grid::new([Track::auto()], [Track::auto()])
        .independent_cells()
        .child(GridSlot::new(0, 0), child)
        .slab(Side::Left, axis);
    for middle in [Layout::from(flex), Layout::from(grid)] {
        let row = avenger_layout::HConcat::new([panel(0), middle, panel(1)]).collapse_tag("title");
        let result = solve(row, 200., 40.);
        assert_eq!(slot(&result, 0).width, 12.);
        assert_eq!(slot(&result, 1).width, 12.);
    }
}

#[test]
fn explanations_describe_the_final_lines_without_affecting_placement() {
    let layout = cards(FlexWrap::Greedy);
    let result = layout
        .solve(&SolveOptions {
            explain: true,
            ..SolveOptions::sized(300., 80.)
        })
        .unwrap();
    let sizes = result.explanation().sizes.as_ref().unwrap();
    assert!(sizes.owners.is_empty());
    assert_eq!(sizes.flex.len(), 2);
    assert_eq!(sizes.flex[0].items[0].size, 130.);
    assert_eq!(sizes.flex[0].gap, 10.);
    assert_eq!(sizes.flex[1].bounds, Rect::new(0., 40., 300., 40.));
    assert_eq!(sizes.flex[1].items[0].slot, slot(&result, 2));
    assert_eq!(result.explain_at([10., 50.]).flex[0].children, 2..3);
    assert!(result.explain_at([135., 10.]).flex.is_empty());
    assert!(result.report().contains("Flex Horizontal"));
    assert_eq!(slot(&result, 2), slot(&solve(layout, 300., 80.), 2));
}

#[test]
fn invalid_inputs_report_the_item_and_reject_malformed_measurements() {
    for bad in [
        Flex::row().gap(-1.).row_gap(0.).column_gap(0.),
        Flex::row().column_gap(f32::NAN),
        Flex::row().child(Leaf::new().min_content_width(-1.)),
        Flex::row().child(Leaf::new().span(2)),
    ] {
        let layout: Layout = bad.into();
        assert!(layout.solve(&SolveOptions::default()).is_err());
    }
    for bad in [
        item(0, 1.).max(f32::INFINITY),
        item(0, -1.),
        item(0, 1.).grow(f32::NAN),
        item(0, 0.).shrink(-1.),
        item(0, 1.).length(1.),
        item(0, 1.).max(3.).min(4.),
    ] {
        let layout: Layout = Flex::row().item(bad).into();
        let error = layout.solve(&SolveOptions::default()).unwrap_err();
        let path = match error {
            LayoutError::InvalidValue { path, .. }
            | LayoutError::NonFiniteInput { path, .. }
            | LayoutError::MaxBelowMin { path, .. } => path,
            _ => panic!("{error}"),
        };
        assert_eq!(path, [PathStep::Child(0)]);
    }
    let layout: Layout = Flex::row().child(Leaf::new().id(0)).into();
    for width in [-1., f32::INFINITY] {
        assert!(matches!(
            layout.measure(
                &SolveOptions::default(),
                &mut Label {
                    minimum: Some(width),
                    calls: 0
                }
            ),
            Err(LayoutError::InvalidMeasurement { .. })
        ));
    }
}

#[test]
fn many_single_item_lines_and_empty_rows() {
    assert_eq!(lines(&solve(Flex::row(), 60., 20.)), 0);
    let row = (0..1000).fold(Flex::wrap(FlexWrap::Greedy), |row, i| {
        row.item(item(i, 60.))
    });
    let result = solve(row, 60., 1000.);
    assert_eq!(lines(&result), 1000);
    assert_eq!(slot(&result, 999).y, 999.);
}

#[test]
fn bare_flex_items_use_the_basis_at_natural_size() {
    for (border, max, width) in [(4., 200., 200.), (4., 120., 120.), (0., 120., 120.)] {
        let card = Leaf::new()
            .id(0)
            .max_width(max)
            .border(Edges::all(border))
            .padding(Edges::all(16.));
        let row: Layout = Flex::row().item(FlexItem::new(card).basis(200.)).into();
        let s = row.solve(&SolveOptions::default()).unwrap();
        assert_eq!(s.size().width, width);
        assert_eq!(
            s.region(&0).unwrap().content.width,
            width - 32. - 2. * border
        );
    }
}

#[test]
fn snapped_content_and_grid_children_stay_inside_the_border() {
    for ratio in [1., 1.25, 1.5, 2.] {
        let grid: Layout = Grid::new([Track::fr(1.)], [Track::fr(1.)])
            .id(0)
            .border(Edges::all(1.))
            .child(GridSlot::new(0, 0), Leaf::new().id(1))
            .into();
        let row = Flex::row()
            .id(0)
            .border(Edges::all(1.))
            .child(Leaf::new().id(1))
            .into();
        for page in [row, grid] {
            let s = page
                .solve(&SolveOptions {
                    pixel_ratio: Some(ratio),
                    ..SolveOptions::sized(100., 40.)
                })
                .unwrap();
            let r = s.region(&0).unwrap();
            assert_eq!(r.padding, r.content);
            let child = s.region(&1).unwrap();
            assert!(child.boxed.x >= r.padding.x - 0.001);
            assert!(child.boxed.right() <= r.padding.right() + 0.001);
        }
    }
}

#[test]
fn border_and_padding_count_once_in_auto_and_definite_sizes() {
    let card = Leaf::new()
        .id(0)
        .max_content(Size::new(160., 160.))
        .border(Edges::all(4.))
        .padding(Edges::all(16.));
    let grid: Layout = Grid::new([Track::auto()], [Track::auto()])
        .child(GridSlot::new(0, 0), card.clone())
        .into();
    let natural = grid.solve(&SolveOptions::default()).unwrap();
    assert_eq!(
        natural.region(&0).unwrap().boxed,
        Rect::new(0., 0., 200., 200.)
    );
    for flex in [Flex::row(), Flex::column()] {
        let result = solve(
            flex.item(FlexItem::new(card.clone()).basis(200.)),
            200.,
            200.,
        );
        let r = result.region(&0).unwrap();
        assert_eq!(r.boxed, natural.region(&0).unwrap().boxed);
        assert_eq!(r.content, Rect::new(20., 20., 160., 160.));
    }
}

#[test]
fn a_fixed_slot_smaller_than_the_insets_leaves_empty_content() {
    let child = Leaf::new()
        .id(0)
        .border(Edges::all(4.))
        .padding(Edges::all(6.));
    let r = solve(Flex::row().item(FlexItem::new(child).length(5.)), 100., 20.);
    let child = r.region(&0).unwrap();
    assert_eq!(child.slot.width, 5.);
    assert_eq!(child.boxed.width, 20.);
    assert_eq!(child.padding.width, 12.);
    assert_eq!(child.content.width, 0.);
}

#[test]
fn a_placed_outer_box_excludes_unused_slot_space_and_includes_padding() {
    for border in [0., 2.] {
        let leaf = Leaf::new()
            .id(0)
            .max_width(70.)
            .border(Edges::all(border))
            .padding(Edges::all(5. - border))
            .place(Direction::Horizontal, Placement::stretch(Position::Center));
        let result = solve(
            Flex::row().item(FlexItem::new(leaf).length(200.)),
            200.,
            40.,
        );
        let r = result.region(&0).unwrap();
        assert_eq!(r.slot.width, 200.);
        assert_eq!(r.boxed, Rect::new(65., 0., 70., 40.));
        assert_eq!(r.outer, r.boxed);
        assert_eq!(r.padding.x, 65. + border);
        assert_eq!(r.content, Rect::new(70., 5., 60., 30.));
    }
}

#[test]
fn a_box_limit_leaves_room_for_used_borders_before_distributing_content() {
    for (width, expected) in [(160., 120.), (20., 0.)] {
        let card = Leaf::new()
            .id(0)
            .border(Edges::all(4.))
            .padding(Edges::all(16.))
            .max_content(Size::new(160., 20.))
            .max_width(width);
        let page: Layout = Flex::row().child(card).into();
        let result = page.solve(&SolveOptions::default()).unwrap();
        let r = result.region(&0).unwrap();
        assert_eq!(r.boxed.width, expected + 40.);
        assert_eq!(r.content.width, expected);
    }
    let card = Leaf::new()
        .id(0)
        .min_width(200.)
        .max_width(200.)
        .border(Edges::all(1.25));
    let page: Layout = Flex::row().child(card).into();
    let result = page
        .solve(&SolveOptions {
            pixel_ratio: Some(1.25),
            ..Default::default()
        })
        .unwrap();
    let r = result.region(&0).unwrap();
    assert_eq!(r.boxed.width, 200.);
    assert!((r.content.width - 196.8).abs() < 0.001);
}
