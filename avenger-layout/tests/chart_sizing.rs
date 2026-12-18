//! The sizing that charts lean on: a fixed length fixes its track across a table, the solve's
//! padding surrounds the content, and a solve without a given size takes the content's natural
//! size with its padding.

use avenger_layout::{Edges, HConcat, Layout, Leaf, Size, SolveOptions, Track, VConcat};

type Id = &'static str;

fn padded(padding: f32) -> Edges {
    Edges {
        top: padding,
        right: padding,
        bottom: padding,
        left: padding,
    }
}

/// Two rows of a column share one table, so a track that one row fixes at 120 is 120 in both, and
/// the other track takes the rest.
#[test]
fn a_fixed_track_has_its_length_in_every_row_of_its_table() {
    let row = |left: Id, right: Id| {
        HConcat::new([Leaf::new().id(left), Leaf::new().id(right)]).track(0, Track::px(120.0))
    };
    let layout: Layout<Id> = VConcat::new([row("a", "b"), row("c", "d")]).into();
    let solution = layout.solve(&SolveOptions::sized(600.0, 400.0)).unwrap();
    for id in ["a", "c"] {
        let width = solution.region(&id).unwrap().content.width;
        assert!((width - 120.0).abs() < 0.5, "{id}: {width}");
    }
    for id in ["b", "d"] {
        let width = solution.region(&id).unwrap().content.width;
        assert!(width > 400.0, "{id}: {width}");
    }
}

/// The padding of a solve of a given size moves the content in, and the size stays the given one.
#[test]
fn the_padding_surrounds_the_content_of_a_given_size() {
    let layout: Layout<Id> = Leaf::new().id("plot").into();
    let options = SolveOptions {
        padding: padded(30.0),
        ..SolveOptions::sized(400.0, 300.0)
    };
    let solution = layout.solve(&options).unwrap();
    let content = solution.region(&"plot").unwrap().content;
    assert_eq!([content.x, content.y], [30.0, 30.0]);
    assert_eq!([content.width, content.height], [340.0, 240.0]);
    assert_eq!(solution.size(), Size::new(400.0, 300.0));
}

/// A solve without a size takes the content's max-content size with its padding, and a given width
/// stretches the content in its dimension only.
#[test]
fn a_solve_without_a_size_takes_the_natural_size_with_its_padding() {
    let layout = || -> Layout<Id> {
        Leaf::new()
            .id("plot")
            .max_content(Size::new(200.0, 150.0))
            .into()
    };
    let natural = layout()
        .solve(&SolveOptions {
            padding: padded(10.0),
            ..SolveOptions::default()
        })
        .unwrap();
    assert_eq!(natural.size(), Size::new(220.0, 170.0));
    let wide = layout()
        .solve(&SolveOptions {
            width: Some(500.0),
            padding: padded(10.0),
            ..SolveOptions::default()
        })
        .unwrap();
    assert_eq!(wide.size(), Size::new(500.0, 170.0));
    assert_eq!(wide.region(&"plot").unwrap().content.width, 480.0);
}

#[test]
fn a_natural_aspect_uses_the_width_allocated_by_the_parent() {
    use avenger_layout::{Flex, FlexItem};
    let drawing = || {
        Leaf::new()
            .id("drawing")
            .natural_aspect(2.)
            .max_content(Size::new(240., 120.))
    };
    let peer = || Leaf::new().id("peer").min_width(600.).min_height(10.);
    let column: Layout<Id> = VConcat::new([drawing(), peer()]).into();
    let flex: Layout<Id> = Flex::column()
        .item(FlexItem::new(drawing()))
        .item(FlexItem::new(peer()))
        .into();
    for layout in [column, flex] {
        let solution = layout.solve(&SolveOptions::default()).unwrap();
        let rect = solution.region(&"drawing").unwrap().content;
        assert_eq!([rect.width, rect.height], [600., 300.]);
    }
}

#[test]
fn a_flex_row_shrinks_by_base_size_and_recovers_on_resize() {
    use avenger_layout::{Flex, FlexItem};
    let layout: Layout<Id> = Flex::row()
        .item(FlexItem::new(Leaf::new().id("a")).basis(200.).min(100.))
        .item(FlexItem::new(Leaf::new().id("b")).basis(100.).min(0.))
        .into();
    let mut measured = layout
        .measure(&SolveOptions::sized(240., 30.), &mut ())
        .unwrap();
    for width in [240., 300., 240.] {
        let fresh = layout.solve(&SolveOptions::sized(width, 30.)).unwrap();
        let cached = measured.resize(Size::new(width, 30.)).unwrap();
        let live = measured.remeasure(Size::new(width, 30.), &mut ()).unwrap();
        for result in [&fresh, &cached, live] {
            let a = result.region(&"a").unwrap().slot;
            let b = result.region(&"b").unwrap().slot;
            // The two bases have equal room above their minima, but a 2:1 shrink weight.
            assert_eq!(
                [a.x, a.width, b.x, b.width],
                [0., width * 2. / 3., width * 2. / 3., width / 3.]
            );
        }
    }
}

#[test]
fn declared_width_counts_only_the_guides_inside_the_border() {
    use avenger_layout::{Overflow, Side, Slab};
    for (guide, outer, content) in [
        (None, 200., 160.),
        (Some(Overflow::Propagate), 230., 160.),
        (Some(Overflow::Contain), 200., 130.),
    ] {
        let mut card = Leaf::new()
            .id(1)
            .min_width(200.)
            .max_width(200.)
            .border(Edges::all(4.))
            .padding(Edges::all(16.));
        if let Some(policy) = guide {
            card = card
                .slab(Side::Left, Slab::new().min_width(30.))
                .overflow(Side::Left, policy);
        }
        let layout: Layout = HConcat::new([card]).into();
        let natural = layout.solve(&SolveOptions::default()).unwrap();
        let fixed = layout
            .solve(&SolveOptions::sized(
                natural.size().width,
                natural.size().height,
            ))
            .unwrap();
        for solution in [&natural, &fixed] {
            let card = solution.region(&1).unwrap();
            assert_eq!(
                (card.outer.width, card.boxed.width, card.content.width),
                (outer, 200., content)
            );
        }
    }
}

#[test]
fn a_fixed_plot_area_keeps_its_width_with_an_axis_inside_or_outside() {
    use avenger_layout::{Overflow, Side, Slab};
    for (policy, boxed) in [(Overflow::Contain, 430.), (Overflow::Propagate, 400.)] {
        let plot = Leaf::new()
            .id(1)
            .content_bounds(Size::new(400., 0.), Size::new(400., f32::INFINITY))
            .slab(Side::Left, Slab::new().min_width(30.))
            .overflow(Side::Left, policy);
        let layout: Layout = HConcat::new([plot]).into();
        for options in [SolveOptions::default(), SolveOptions::sized(600., 200.)] {
            let solution = layout.solve(&options).unwrap();
            let r = solution.region(&1).unwrap();
            assert_eq!(
                (r.outer.width, r.boxed.width, r.content.width),
                (430., boxed, 400.)
            );
        }
    }
}

#[test]
fn natural_width_uses_the_height_left_below_a_contained_title() {
    use avenger_layout::{Side, Slab};
    let layout: Layout = Leaf::new()
        .id(1)
        .max_content(Size::new(400., 200.))
        .natural_aspect(2.)
        .max_height(160.)
        .padding(Edges::all(5.))
        .slab(Side::Top, Slab::new().min_height(20.))
        .into();
    let solution = layout.solve(&SolveOptions::default()).unwrap();
    let r = solution.region(&1).unwrap();
    assert_eq!((r.boxed.width, r.boxed.height), (270., 160.));
    assert_eq!((r.content.width, r.content.height), (260., 130.));
}
