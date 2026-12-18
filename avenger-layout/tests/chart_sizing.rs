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
