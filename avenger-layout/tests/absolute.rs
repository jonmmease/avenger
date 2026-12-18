use avenger_layout::{
    BoxPlacement, Edges, Flex, Frame, Grid, GridSlot, HConcat, Layout, LayoutError, Leaf,
    Offset::{Fraction, Px},
    Overlay, PathStep, Placement, Position, Rect, Side, Size, Slab, SolveOptions, Track,
};

#[test]
fn corner_badge_leaves_the_host_alone() {
    let host: Layout = Leaf::new().id(0).min_size(Size::new(80., 40.)).into();
    let opts = SolveOptions::sized(300., 200.);
    let plain = host.measure(&opts, &mut ()).unwrap();
    let page = host.overlay(
        Overlay::new(Leaf::new().id(1).min_size(Size::new(60., 20.)))
            .position(BoxPlacement::end(Px(8.)), BoxPlacement::start(Px(8.))),
    );
    let measured = page.measure(&opts, &mut ()).unwrap();
    let s = measured.solution();
    assert_eq!(s.region(&1).unwrap().outer, Rect::new(232., 8., 60., 20.));
    assert_eq!(s.region(&0), plain.solution().region(&0));
    assert_eq!(measured.min_size().unwrap(), plain.min_size().unwrap());
}

fn fill() -> BoxPlacement {
    BoxPlacement::stretch(Px(0.), Px(0.))
}

#[test]
fn default_overlay_stretches_and_explicit_sizes_center() {
    let child = |id| Leaf::new().id(id).max_content(Size::new(40., 20.));
    let page: Layout = Leaf::new()
        .overlay(Overlay::new(child(1)))
        .overlay(Overlay::new(child(2)).position(fill(), fill()))
        .overlay(Overlay::new(child(3)).position(
            BoxPlacement::center().size(120.),
            BoxPlacement::center().size(80.),
        ))
        .into();
    let s = page.solve(&SolveOptions::sized(300., 200.)).unwrap();
    let full = s.region(&1).unwrap().outer;
    assert_eq!(full, Rect::new(0., 0., 300., 200.));
    assert_eq!(s.region(&2).unwrap().outer, full);
    assert_eq!(s.region(&3).unwrap().outer, Rect::new(90., 60., 120., 80.));
}

#[test]
fn percentages_follow_the_original_frame_across_resizes() {
    let x = BoxPlacement::stretch(Fraction(0.1), Px(12.));
    let badge = Overlay::new(Leaf::new().id(2)).position(x, BoxPlacement::default());
    let page: Layout = Leaf::new().id(1).overlay(badge).into();
    let mut measured = page
        .measure(&SolveOptions::sized(300., 200.), &mut ())
        .unwrap();
    for (width, left, size) in [(300., 30., 258.), (400., 40., 348.), (300., 30., 258.)] {
        let expected = Rect::new(left, 0., size, 0.);
        let viewport = Size::new(width, 200.);
        let fresh = page.solve(&SolveOptions::sized(width, 200.)).unwrap();
        let cached = measured.resize(viewport).unwrap();
        let live = measured.remeasure(viewport, &mut ()).unwrap();
        for s in [&fresh, &cached, live] {
            assert_eq!(s.region(&2).unwrap().content, expected);
            assert_eq!(s.at_path(&[PathStep::Overlay(0)]), s.region(&2));
        }
    }
}

#[test]
fn pinning_fit_and_stretch_use_the_final_constrained_size() {
    let both = BoxPlacement::stretch(Px(8.), Px(8.));
    for (x, left, width) in [
        (both, 8., 84.),
        (
            BoxPlacement {
                max: Some(40.),
                placement: Placement::stretch(Position::Center),
                ..both
            },
            30.,
            40.,
        ),
        (
            BoxPlacement {
                min: Some(120.),
                placement: Placement::fit(Position::End),
                ..both
            },
            -28.,
            120.,
        ),
        (BoxPlacement::stretch(Px(60.), Px(60.)), 60., 0.),
        (BoxPlacement::end(Px(-5.)).size(40.), 65., 40.),
        (BoxPlacement::end(Px(120.)).size(40.), -60., 40.),
        (BoxPlacement::center().size(40.), 30., 40.),
        (BoxPlacement::end(Px(8.)), 0., 92.),
    ] {
        let page: Layout = Leaf::new()
            .overlay(
                Overlay::new(Leaf::new().id(1).max_content(Size::new(150., 60.))).position(
                    x,
                    BoxPlacement {
                        max: Some(30.),
                        ..BoxPlacement::end(Px(5.))
                    },
                ),
            )
            .into();
        let s = page.solve(&SolveOptions::sized(100., 100.)).unwrap();
        assert_eq!(
            s.region(&1).unwrap().outer,
            Rect::new(left, 65., width, 30.),
            "{x:?}"
        );
        assert!(s.warnings().is_empty());
    }
}

#[test]
fn content_padding_outer_and_root_have_distinct_bounds() {
    let mut page: Layout = Leaf::new()
        .id(0)
        .padding(Edges::all(5.))
        .slab(Side::Left, Slab::new().min_width(30.))
        .into();
    for (i, frame) in [Frame::Content, Frame::Padding, Frame::Outer, Frame::Root]
        .into_iter()
        .enumerate()
    {
        page = page.overlay(Overlay::new(Leaf::new().id(i + 1)).frame(frame));
    }
    let s = page
        .solve(&SolveOptions {
            padding: Edges::all(10.),
            ..SolveOptions::sized(300., 200.)
        })
        .unwrap();
    for (i, r) in [
        Rect::new(45., 15., 240., 170.),
        Rect::new(40., 10., 250., 180.),
        Rect::new(10., 10., 280., 180.),
        Rect::new(0., 0., 300., 200.),
    ]
    .into_iter()
    .enumerate()
    {
        let badge = s.region(&(i + 1)).unwrap();
        assert_eq!(badge.reference, Some(r));
        assert_eq!(badge.content, r);
    }
}

#[test]
fn exported_guides_stay_outside_the_border_and_badges_inside() {
    let card = Leaf::new()
        .id(0)
        .border(Edges::all(4.))
        .padding(Edges::all(16.))
        .min_size(Size::new(200., 100.))
        .slab(Side::Left, Slab::new().id(1).min_width(30.))
        .overlay(
            Overlay::new(Leaf::new().id(2).min_size(Size::new(20., 10.)))
                .frame(Frame::Padding)
                .position(BoxPlacement::start(Px(0.)), BoxPlacement::start(Px(0.))),
        );
    let page: Layout = HConcat::new([card]).into();
    let s = page.solve(&SolveOptions::default()).unwrap();
    let r = s.region(&0).unwrap();
    assert_eq!(r.outer, Rect::new(0., 0., 230., 100.));
    assert_eq!(r.slot, Rect::new(30., 0., 200., 100.));
    assert_eq!(r.boxed, r.slot);
    assert_eq!(r.padding, Rect::new(34., 4., 192., 92.));
    assert_eq!(r.content, Rect::new(50., 20., 160., 60.));
    assert_eq!(s.region(&1).unwrap().slot.right(), r.boxed.x);
    let badge = s.region(&2).unwrap();
    assert_eq!(badge.reference, Some(r.padding));
    assert_eq!(badge.boxed, Rect::new(34., 4., 20., 10.));
}

#[test]
fn named_padding_anchor_moves_with_asymmetric_borders() {
    let anchor = Leaf::new()
        .id(1)
        .border(Edges::new(2., 4., 8., 6.))
        .padding(Edges::all(5.))
        .relative(Px(10.), Px(20.));
    let badge = Leaf::new()
        .id(2)
        .border(Edges::all(1.))
        .overlay(Overlay::new(Leaf::new().id(3)).frame(Frame::Padding));
    let page: Layout = HConcat::new([anchor])
        .overlay(
            Overlay::new(badge)
                .anchor(1)
                .frame(Frame::Padding)
                .position(
                    BoxPlacement::end(Fraction(0.1)).size(20.),
                    BoxPlacement::start(Px(0.)).size(10.),
                ),
        )
        .into();
    let s = page.solve(&SolveOptions::sized(110., 70.)).unwrap();
    let anchor = s.region(&1).unwrap();
    assert_eq!(anchor.boxed, Rect::new(10., 20., 110., 70.));
    assert_eq!(anchor.padding, Rect::new(12., 24., 100., 60.));
    assert_eq!(anchor.content, Rect::new(17., 29., 90., 50.));
    assert_eq!(s.region(&2).unwrap().boxed, Rect::new(82., 24., 20., 10.));
    assert_eq!(s.region(&3).unwrap().boxed, Rect::new(83., 25., 18., 8.));
}

#[test]
fn named_anchor_can_follow_a_later_sibling_and_its_relative_move() {
    let badge = Overlay::new(Leaf::new().id(3).min_size(Size::new(10., 5.)))
        .anchor(2)
        .position(BoxPlacement::end(Px(4.)), BoxPlacement::start(Px(3.)));
    let host = Leaf::new().id(1).overlay(badge);
    let anchor = avenger_layout::VConcat::new([Leaf::new().id(4)])
        .id(2)
        .relative(Fraction(0.125), Px(-4.));
    let page: Layout = HConcat::new([Layout::from(host), anchor.into()]).into();
    let s = page.solve(&SolveOptions::sized(200., 100.)).unwrap();
    assert_eq!(s.region(&1).unwrap().content, Rect::new(0., 0., 100., 100.));
    assert_eq!(s.region(&2).unwrap().slot, Rect::new(100., 0., 100., 100.));
    assert_eq!(
        s.region(&2).unwrap().content,
        Rect::new(125., -4., 100., 100.)
    );
    // The joined column moves its view of the shared tracks. The parent
    // keeps the original allocation for its other children.
    let column = s.region(&2).unwrap();
    assert_eq!(column.kind.tracks().unwrap().columns[0].start, 125.);
    assert_eq!(s.region(&4).unwrap().slot, column.content);
    assert_eq!(
        s.at_path(&[]).unwrap().kind.tracks().unwrap().columns[1].start,
        100.
    );
    assert!(
        s.explain_at([220., 50.])
            .regions
            .iter()
            .any(|r| r.id == Some(2))
    );
    assert_eq!(s.region(&3).unwrap().outer, Rect::new(211., -1., 10., 5.));
}

#[test]
fn relative_grid_moves_its_tracks_guides_flex_lines_and_nested_badges_once() {
    let badge = Overlay::new(Leaf::new().id(4).min_size(Size::new(12., 10.)))
        .position(BoxPlacement::end(Px(2.)), BoxPlacement::start(Px(2.)));
    let row = Flex::row()
        .id(2)
        .child(Leaf::new().id(3).min_size(Size::new(30., 10.)))
        .overlay(badge)
        .slab(Side::Top, Slab::new().id(5).min_height(8.));
    let grid = Grid::new([Track::fr(1.)], [Track::fr(1.)])
        .id(1)
        .child(GridSlot::new(0, 0), row)
        .relative(Px(8.), Px(-4.));
    let base: Layout = Leaf::new()
        .overlay(
            Overlay::new(grid).position(BoxPlacement::start(Px(20.)), BoxPlacement::start(Px(10.))),
        )
        .into();
    let opts = SolveOptions {
        explain: true,
        pixel_ratio: Some(1.25),
        ..SolveOptions::sized(300., 200.)
    };
    let s = base.solve(&opts).unwrap();
    let g = s.region(&1).unwrap();
    assert_eq!(g.slot.x, 20.);
    assert_eq!(g.outer.x, 28.);
    assert_eq!(g.kind.tracks().unwrap().columns[0].start, 28.);
    assert_eq!(s.region(&5).unwrap().slot.y, g.outer.y);
    let line = &s.explanation().sizes.as_ref().unwrap().flex[0];
    assert_eq!(line.bounds.x, 28.);
    assert_eq!(line.bounds.y, s.region(&2).unwrap().content.y);
    assert_eq!(line.items[0].slot, s.region(&3).unwrap().slot);
    assert_eq!(
        s.region(&4).unwrap().reference,
        Some(s.region(&2).unwrap().content)
    );
}

#[test]
fn mapped_frame_uses_current_aspect_fitted_content_and_failure_is_atomic() {
    let badge = Overlay::new(Leaf::new().id(1)).map_frame(|r| {
        if r.width < 50. {
            return Rect::new(0., 0., -1., 0.);
        }
        Rect::new(r.x + r.width / 4., r.y, r.width / 2., r.height)
    });
    let page: Layout = Leaf::new()
        .aspect(1.)
        .place(
            avenger_layout::Direction::Horizontal,
            Placement::stretch(Position::Center),
        )
        .overlay(badge)
        .into();
    let mut m = page
        .measure(&SolveOptions::sized(300., 200.), &mut ())
        .unwrap();
    assert_eq!(m.min_size().unwrap(), Size::new(0., 0.));
    let before = m.solution().region(&1).unwrap().content;
    assert_eq!(before, Rect::new(100., 0., 100., 200.));
    assert!(m.remeasure(Size::new(20., 20.), &mut ()).is_err());
    assert_eq!(m.solution().region(&1).unwrap().content, before);
    let s = m.resize(Size::new(200., 100.)).unwrap();
    assert_eq!(s.region(&1).unwrap().content, Rect::new(75., 0., 50., 100.));
}

#[test]
fn invalid_attachments_are_rejected() {
    let child = || Overlay::new(Leaf::new().id(2));
    let solve =
        |o| Layout::from(Leaf::new().id(1).overlay(o)).solve(&SolveOptions::sized(100., 100.));
    for o in [
        child().anchor(2),
        child().anchor(3),
        child().position(BoxPlacement::start(Px(f32::NAN)), fill()),
        child().position(BoxPlacement::center().size(-1.), fill()),
        child().position(
            BoxPlacement {
                min: Some(8.),
                max: Some(4.),
                ..fill()
            },
            fill(),
        ),
        child().map_frame(|_| Rect::new(0., 0., f32::INFINITY, 2.)),
        Overlay::new(Leaf::new().id(2).overlay(Overlay::new(Leaf::new().id(1)))),
    ] {
        assert!(solve(o).is_err());
    }
    assert!(matches!(
        solve(child().position(BoxPlacement::start(Fraction(f32::MAX)), fill())),
        Err(LayoutError::CoordinateOverflow)
    ));
}

#[test]
fn end_alignment_pins_the_border_when_stretch_hits_a_maximum() {
    let panel = Leaf::new()
        .id(1)
        .max_width(50.)
        .overflow(Side::Right, avenger_layout::Overflow::Flush)
        .slab(Side::Right, Slab::new().id(2).min_width(12.))
        .overlay(Overlay::new(Leaf::new().id(3)).frame(Frame::Outer));
    let x = BoxPlacement {
        placement: Placement::stretch(Position::Start),
        ..BoxPlacement::end(Px(8.))
    };
    let page: Layout = Leaf::new()
        .overlay(Overlay::new(panel).position(x, fill()))
        .into();
    let s = page.solve(&SolveOptions::sized(100., 40.)).unwrap();
    let panel = s.region(&1).unwrap();
    assert_eq!(panel.content, Rect::new(42., 0., 50., 40.));
    assert_eq!(panel.outer, Rect::new(42., 0., 62., 40.));
    assert_eq!(s.region(&2).unwrap().content.right(), 104.);
    assert_eq!(s.region(&3).unwrap().reference, Some(panel.outer));
    assert_eq!(panel.outer.intersection(panel.content), panel.content);
}

#[test]
fn contained_and_flush_guides_use_opposite_edges_of_the_border() {
    use avenger_layout::Overflow;
    let panel = Leaf::new()
        .id(1)
        .border(Edges::all(4.))
        .padding(Edges::all(8.))
        .overflow(Side::Left, Overflow::Contain)
        .slab(Side::Left, Slab::new().id(2).min_width(18.))
        .overflow(Side::Right, Overflow::Flush)
        .slab(Side::Right, Slab::new().id(3).min_width(10.));
    let page: Layout = Leaf::new()
        .overlay(Overlay::new(panel).position(BoxPlacement::end(Px(0.)).size(200.), fill()))
        .into();
    let s = page.solve(&SolveOptions::sized(240., 60.)).unwrap();
    let r = s.region(&1).unwrap();
    assert_eq!(r.outer, Rect::new(40., 0., 210., 60.));
    assert_eq!(r.boxed, Rect::new(40., 0., 200., 60.));
    assert_eq!(s.region(&2).unwrap().slot.x, 52.);
    assert_eq!(r.content, Rect::new(70., 12., 158., 36.));
    assert_eq!(s.region(&3).unwrap().slot.x, 240.);
}

#[test]
fn fitted_toolbar_reflows_before_bottom_alignment_and_nested_placement() {
    use avenger_layout::FlexWrap;
    let page = |inset| -> Layout {
        let child = || Leaf::new().min_size(Size::new(50., 20.));
        let toolbar = Flex::wrap(FlexWrap::Greedy)
            .id(1)
            .child(child())
            .child(child())
            .overlay(
                Overlay::new(Leaf::new().id(2).min_size(Size::new(4., 4.)))
                    .position(BoxPlacement::end(Px(0.)), BoxPlacement::end(Px(0.))),
            );
        Leaf::new()
            .overlay(
                Overlay::new(toolbar)
                    .position(BoxPlacement::end(Px(inset)), BoxPlacement::end(Px(8.))),
            )
            .into()
    };
    let opts = SolveOptions::sized(120., 100.);
    let measured = page(8.).measure(&opts, &mut ()).unwrap();
    let check = |s: &avenger_layout::Solution<usize>, rect: Rect| {
        assert_eq!(s.region(&1).unwrap().outer, rect);
        let badge = s.region(&2).unwrap();
        assert_eq!(badge.reference, Some(rect));
        assert_eq!(badge.outer, Rect::new(rect.right() - 4., 88., 4., 4.));
    };
    check(measured.solution(), Rect::new(12., 72., 100., 20.));
    let resized = measured.resize(Size::new(90., 100.)).unwrap();
    check(&resized, Rect::new(0., 52., 82., 40.));
    let reused = page(38.)
        .measure_reusing(&measured, &opts, &mut ())
        .unwrap();
    check(reused.solution(), Rect::new(0., 52., 82., 40.));
}

#[test]
fn a_centered_border_box_keeps_its_content_minimum_after_snapping() {
    let card = Leaf::new()
        .id(0)
        .content_bounds(Size::new(10., 0.), Size::new(f32::INFINITY, f32::INFINITY))
        .border(Edges::new(1., 0., 0., 0.))
        .place(
            avenger_layout::Direction::Horizontal,
            Placement::fit(Position::Center),
        );
    let page: Layout = Grid::new([Track::px(12.)], [Track::px(10.)])
        .child(GridSlot::new(0, 0), card)
        .into();
    let s = page
        .solve(&SolveOptions {
            pixel_ratio: Some(1.25),
            ..Default::default()
        })
        .unwrap();
    let r = s.region(&0).unwrap();
    assert_eq!(r.boxed, r.outer);
    assert_eq!(r.content, r.padding);
    assert!(r.content.width >= 10.);
}

#[test]
fn snapping_a_minimum_outward_preserves_the_pinned_edge() {
    let badge = Flex::row().id(1).min_width(10.);
    let page: Layout = Leaf::new()
        .overlay(Overlay::new(badge).position(BoxPlacement::end(Px(4.)), fill()))
        .into();
    let solution = page
        .solve(&SolveOptions {
            pixel_ratio: Some(1.25),
            ..SolveOptions::sized(100., 40.)
        })
        .unwrap();
    let box_rect = solution.region(&1).unwrap().outer;
    assert_eq!(box_rect.right(), 96.);
    assert_eq!(box_rect.width, 10.4);
}

#[test]
fn a_positioned_canvas_fits_each_free_axis_from_the_other() {
    let drawing = |id| {
        Leaf::new()
            .id(id)
            .natural_aspect(2.)
            .max_content(Size::new(80., 40.))
    };
    let fit = BoxPlacement::start(Px(0.));
    let page: Layout = Leaf::new()
        .overlay(Overlay::new(drawing(1)).position(fill(), fit))
        .overlay(Overlay::new(drawing(2)).position(fit, fit.size(60.)))
        .into();
    let measured = page
        .measure(&SolveOptions::sized(300., 200.), &mut ())
        .unwrap();
    for width in [300., 180., 300.] {
        let solution = measured.resize(Size::new(width, 200.)).unwrap();
        let tall = solution.region(&1).unwrap().content;
        let wide = solution.region(&2).unwrap().content;
        assert_eq!([tall.width, tall.height], [width, width / 2.]);
        assert_eq!([wide.width, wide.height], [120., 60.]);
    }
}

#[test]
fn a_positioned_plot_derives_only_the_axis_without_a_preference() {
    use avenger_layout::Direction::{Horizontal, Vertical};
    let plot = |id| Leaf::new().id(id).max_content(Size::new(80., 30.));
    let fit = BoxPlacement::start(Px(0.));
    let page: Layout = Leaf::new()
        .overlay(Overlay::new(plot(1).natural_aspect_for(Horizontal, 2.)).position(fill(), fit))
        .overlay(Overlay::new(plot(2).natural_aspect_for(Vertical, 2.)).position(fit, fill()))
        .overlay(Overlay::new(plot(3).aspect(2.)).position(fit, fit))
        .overlay(Overlay::new(plot(4).natural_aspect_for(Horizontal, 2.)).position(fit, fit))
        .into();
    let measured = page
        .measure(&SolveOptions::sized(300., 200.), &mut ())
        .unwrap();
    for (width, height) in [(300., 200.), (180., 90.), (300., 200.)] {
        let solution = measured.resize(Size::new(width, height)).unwrap();
        let size = |id| {
            let content = solution.region(&id).unwrap().content;
            [content.width, content.height]
        };
        assert_eq!(size(1), [width, 30.]);
        assert_eq!(size(2), [80., height]);
        assert_eq!(size(3), [80., 40.]);
        assert_eq!(size(4), [60., 30.]);
    }
}

#[test]
fn aspect_tracks_fit_the_positioned_height() {
    for (vertical, expected) in [
        (fill().size(100.), 100.),
        (
            BoxPlacement {
                max: Some(100.),
                ..fill()
            },
            100.,
        ),
        (BoxPlacement::start(Px(350.)).size(200.), 200.),
    ] {
        let plot = Grid::new([Track::fr(1.)], [Track::aspect(0, 1.)])
            .child(GridSlot::new(0, 0), Leaf::new().id(1))
            .fit_aspect();
        let page: Layout = Leaf::new()
            .overlay(Overlay::new(plot).position(fill(), vertical))
            .into();
        let s = page.solve(&SolveOptions::sized(400., 400.)).unwrap();
        let content = s.region(&1).unwrap().content;
        assert_eq!((content.width, content.height), (expected, expected));
    }
}

#[test]
fn fitted_row_keeps_its_intrinsic_minimum_and_natural_width() {
    use avenger_layout::{FlexItem, FlexWrap};
    let item = |id| Leaf::new().id(id).min_size(Size::new(60., 20.));
    let buttons = Flex::row().child(item(1)).child(item(2));
    let natural = Flex::wrap(FlexWrap::Greedy)
        .item(FlexItem::new(item(3)).basis(180.))
        .child(item(4));
    let pinned =
        |row| Overlay::new(row).position(BoxPlacement::end(Px(8.)), BoxPlacement::default());
    let page: Layout = Leaf::new()
        .overlay(pinned(buttons))
        .overlay(pinned(natural))
        .into();
    for width in [100., 200.] {
        let s = page.solve(&SolveOptions::sized(width, 80.)).unwrap();
        assert_eq!(
            s.region(&2).unwrap().content,
            Rect::new(width - 68., 0., 60., 20.)
        );
        let last = if width < 128. {
            Rect::new(0., 20., 60., 20.) // The second item wraps.
        } else {
            Rect::new(width - 68., 0., 60., 20.)
        };
        assert_eq!(s.region(&4).unwrap().content, last);
    }
}

#[test]
fn a_named_slab_follows_its_visible_representative() {
    let panel = |id| {
        Leaf::new().min_height(20.).slab(
            Side::Bottom,
            Slab::new()
                .id(id)
                .tag("axis")
                .content_key("shared")
                .min_height(10.),
        )
    };
    let page: Layout = avenger_layout::VConcat::new([panel(1), panel(2)])
        .collapse_tag("axis")
        .overlay(Overlay::new(Leaf::new().id(3)).anchor(1))
        .into();
    let s = page.solve(&SolveOptions::sized(120., 100.)).unwrap();
    assert_eq!(s.representative(&1), s.region(&2));
    assert_eq!(
        s.region(&3).unwrap().reference,
        Some(s.region(&2).unwrap().content)
    );
}

#[test]
fn fitted_text_uses_its_measured_minimum_even_outside_the_frame() {
    use avenger_layout::{Measure, Measurement};
    struct Text;
    impl Measure<usize> for Text {
        fn min_content_width(&mut self, _: &usize) -> Option<f32> {
            Some(24.)
        }
        fn height(&mut self, _: &usize, width: f32) -> Option<Measurement> {
            Some(Measurement::over(
                if width < 80. { 40. } else { 20. },
                width..=width,
            ))
        }
    }
    let label = Leaf::new().id(1).max_content(Size::new(80., 20.));
    let page: Layout = Leaf::new()
        .overlay(Overlay::new(label).position(BoxPlacement::end(Px(120.)), BoxPlacement::default()))
        .into();
    let mut measured = page
        .measure(&SolveOptions::sized(200., 60.), &mut Text)
        .unwrap();
    assert_eq!(
        measured.solution().region(&1).unwrap().content,
        Rect::new(0., 0., 80., 20.)
    );
    let small = Size::new(100., 60.);
    assert_eq!(measured.resize(small).unwrap().stale(), &[1]);
    let live = measured.remeasure(small, &mut Text).unwrap();
    assert_eq!(
        live.region(&1).unwrap().content,
        Rect::new(-44., 0., 24., 40.)
    );
}

#[test]
fn outer_bounds_include_only_guide_reach_beyond_the_aspect_gutter() {
    let page: Layout = Leaf::new()
        .id(0)
        .aspect(1.)
        .overflow(Side::Right, avenger_layout::Overflow::Flush)
        .slab(Side::Right, Slab::new().min_width(20.))
        .overlay(Overlay::new(Leaf::new().id(1)).frame(Frame::Outer))
        .into();
    for (width, right) in [(200., 200.), (110., 120.)] {
        let s = page.solve(&SolveOptions::sized(width, 100.)).unwrap();
        assert_eq!(s.region(&0).unwrap().outer.right(), right);
        assert_eq!(s.region(&1).unwrap().reference.unwrap().right(), right);
    }
}

#[test]
fn a_positioned_box_pins_its_border_even_with_an_exterior_guide() {
    for (x, start) in [
        (BoxPlacement::start(Px(0.)).size(200.), 0.),
        (BoxPlacement::end(Px(0.)).size(200.), 100.),
        (BoxPlacement::stretch(Px(40.), Px(60.)), 40.),
    ] {
        let panel = Leaf::new()
            .id(1)
            .padding(Edges::all(16.))
            .border(Edges::all(4.))
            .overflow(Side::Left, avenger_layout::Overflow::Flush)
            .slab(Side::Left, Slab::new().min_width(30.));
        let page: Layout = Leaf::new()
            .overlay(Overlay::new(panel).position(x, fill()))
            .into();
        let solution = page.solve(&SolveOptions::sized(300., 80.)).unwrap();
        let r = solution.region(&1).unwrap();
        assert_eq!((r.boxed.x, r.boxed.width), (start, 200.));
        assert_eq!((r.outer.x, r.outer.width), (start - 30., 230.));
        assert_eq!(r.content.width, 160.);
    }
}
