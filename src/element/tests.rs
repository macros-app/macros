use super::*;
use gpui::font;

#[test]
fn scrollbar_thumb_unwrapped_matches_row_fraction() {
    // 100 visual rows, 20 fit, scrolled to row 40 of a max 80: halfway.
    let (y, h) = scrollbar_thumb(400.0, 10.0, 200.0, 100).unwrap();
    assert!((h - 40.0).abs() < 0.01, "thumb is 20% of track, got {h}");
    assert!((y - 80.0).abs() < 0.01, "thumb is halfway, got {y}");
}

#[test]
fn scrollbar_thumb_fits_hides_bar() {
    assert!(scrollbar_thumb(0.0, 10.0, 200.0, 5).is_none());
}

#[test]
fn scrollbar_thumb_counts_wrapped_rows_as_hidden_content() {
    // 30 rows tall viewport, 40 logical lines wrapped to 3 rows each = 120
    // visual rows (25% visible). Scrolled 2 visual rows down: near the top.
    let (y, h) = scrollbar_thumb(20.0, 10.0, 300.0, 120).unwrap();
    assert!((h - 75.0).abs() < 0.01, "thumb is 25% of track, got {h}");
    assert!(y < 0.1 * 300.0, "thumb sits near the top, got {y}");
}

#[test]
fn scrollbar_thumb_shows_when_wrapping_alone_overflows() {
    // 10 logical lines wrapped to 3 rows each = 30 visual rows in a 20-row
    // viewport: overflows and gets a scroll bar.
    assert!(scrollbar_thumb(0.0, 10.0, 200.0, 30).is_some());
}

#[test]
fn scrollbar_quads_have_rounded_ends() {
    let bounds = Bounds::new(point(px(10.), px(20.)), size(px(400.), px(200.)));
    let [track, thumb] = scrollbar_quads(
        bounds,
        200.0,
        40.0,
        50.0,
        rgba(0x88888822),
        rgba(0x888888aa),
    );
    let expected = Corners::all(SCROLLBAR_WIDTH / 2.0);
    assert_eq!(track.corner_radii, expected);
    assert_eq!(thumb.corner_radii, expected);
}

#[test]
fn overlay_face_overrides_subrange() {
    let mut theme = Theme::default();
    let red: Hsla = rgb(0xff0000);
    theme.set("hl", red);
    let font = font("Lilex");
    let default: Hsla = rgb(0x000000);
    // Line [0,10), no syntax spans, one overlay [2,5) with face "hl".
    let overlays = vec![(2usize..5usize, SharedString::from("hl"))];
    let runs = line_runs(&[], &overlays, 0..10, &font, default, false, &theme, None);
    assert_eq!(
        runs.iter().map(|r| r.len).collect::<Vec<_>>(),
        vec![2, 3, 5]
    );
    assert_eq!(runs[1].color, red, "overlay colors its sub-range");
    assert_eq!(runs[0].color, default);
    assert_eq!(runs[2].color, default);
}

#[test]
fn overlay_outside_line_is_skipped() {
    let mut theme = Theme::default();
    theme.set("hl", rgb(0xff0000));
    let font = font("Lilex");
    let default: Hsla = rgb(0x000000);
    // Line [10,20) with its text; overlays wholly before and after it
    // must be skipped, not snapped (snapping one underflowed).
    let overlays = vec![
        (0usize..5usize, SharedString::from("hl")),
        (25usize..30usize, SharedString::from("hl")),
    ];
    let text = "0123456789";
    let runs = line_runs(
        &[],
        &overlays,
        10..20,
        &font,
        default,
        false,
        &theme,
        Some(text),
    );
    assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![10]);
    assert_eq!(runs[0].color, default);
}

#[test]
fn background_face_layers_under_foreground_face() {
    let red: Hsla = rgb(0xff0000);
    let blue: Hsla = rgb(0x0000ff);
    let mut theme = Theme::default();
    theme.set("heat-7", red);
    theme.set_background("heat-2-bg", blue);
    let font = font("Lilex");
    let default: Hsla = rgb(0x000000);
    // Text-plot half-block: a fg face over [0,6), a bg-only face over
    // [3,6) — the overlap keeps red text AND gets the blue background.
    let overlays = vec![
        (0usize..6usize, SharedString::from("heat-7")),
        (3usize..6usize, SharedString::from("heat-2-bg")),
    ];
    let runs = line_runs(&[], &overlays, 0..9, &font, default, false, &theme, None);
    assert_eq!(
        runs.iter().map(|r| r.len).collect::<Vec<_>>(),
        vec![3, 3, 3]
    );
    assert_eq!((runs[0].color, runs[0].background_color), (red, None));
    assert_eq!((runs[1].color, runs[1].background_color), (red, Some(blue)));
    assert_eq!((runs[2].color, runs[2].background_color), (default, None));

    // A bg-only face alone leaves the text color untouched.
    let overlays = vec![(0usize..3usize, SharedString::from("heat-2-bg"))];
    let runs = line_runs(&[], &overlays, 0..3, &font, default, false, &theme, None);
    assert_eq!(
        (runs[0].color, runs[0].background_color),
        (default, Some(blue))
    );
}

#[test]
fn face_font_switches_the_run_family() {
    let mut theme = Theme::default();
    theme.set("plot-series-0", rgb(0x87c3ff));
    theme.set_font("plot-series-0", "Macros Plot");
    let font = font("Lilex");
    let default: Hsla = rgb(0x000000);
    let overlays = vec![(3usize..9usize, SharedString::from("plot-series-0"))];
    let runs = line_runs(&[], &overlays, 0..12, &font, default, false, &theme, None);
    let families: Vec<&str> = runs.iter().map(|r| r.font.family.as_ref()).collect();
    assert_eq!(families, vec!["Lilex", "Macros Plot", "Lilex"]);
}

#[test]
fn overlay_face_underlines_when_set() {
    let mut theme = Theme::default();
    theme.set("link", rgb(0x4ea1f3));
    theme.set_underline("link", true);
    let font = font("Lilex");
    let default: Hsla = rgb(0x000000);
    // One overlay [2,5) with an underlined face; the rest of the line is not.
    let overlays = vec![(2usize..5usize, SharedString::from("link"))];
    let runs = line_runs(&[], &overlays, 0..10, &font, default, false, &theme, None);
    assert!(
        runs[1].underline.is_some(),
        "underlined face underlines its run"
    );
    assert!(runs[0].underline.is_none());
    assert!(runs[2].underline.is_none());
}

#[test]
fn wavy_face_colors_only_the_squiggle_not_the_text() {
    let red: Hsla = rgb(0xff0000);
    let mut theme = Theme::default();
    theme.set("spell-error", red);
    theme.set_wavy("spell-error", true);
    let font = font("Lilex");
    let default: Hsla = rgb(0x000000);
    let overlays = vec![(2usize..5usize, SharedString::from("spell-error"))];
    let runs = line_runs(&[], &overlays, 0..10, &font, default, false, &theme, None);
    let ul = runs[1].underline.as_ref().expect("wavy implies underline");
    assert!(ul.wavy, "wavy face squiggles its run");
    assert_eq!(ul.color, Some(red), "the squiggle takes the face color");
    assert_eq!(
        runs[1].color, default,
        "the text keeps its color — only the squiggle is red"
    );
    assert!(runs[0].underline.is_none());
    assert!(runs[2].underline.is_none());
}

#[test]
fn wavy_face_coexists_with_org_faces_in_either_order() {
    let red: Hsla = rgb(0xff0000);
    let gold: Hsla = rgb(0xffcc00);
    let mut theme = Theme::default();
    theme.set("spell-error", red);
    theme.set_wavy("spell-error", true);
    theme.set("org-level-1", gold);
    theme.set_bold("org-level-1", true);
    let font = font("Lilex");
    let default: Hsla = rgb(0x000000);

    // 1. org face first, then spell-error on top: keeps gold + bold + red wavy.
    let overlays = vec![
        (0usize..10usize, SharedString::from("org-level-1")),
        (2usize..5usize, SharedString::from("spell-error")),
    ];
    let runs = line_runs(&[], &overlays, 0..10, &font, default, false, &theme, None);
    assert_eq!(runs[1].color, gold);
    assert_eq!(runs[1].font.weight, gpui::FontWeight::BOLD);
    let ul = runs[1].underline.as_ref().expect("wavy underline kept");
    assert!(ul.wavy);
    assert_eq!(ul.color, Some(red));

    // 2. spell-error first, then org-level-1 repainted on top: still keeps red wavy.
    let overlays = vec![
        (2usize..5usize, SharedString::from("spell-error")),
        (0usize..10usize, SharedString::from("org-level-1")),
    ];
    let runs = line_runs(&[], &overlays, 0..10, &font, default, false, &theme, None);
    assert_eq!(runs[1].color, gold);
    assert_eq!(runs[1].font.weight, gpui::FontWeight::BOLD);
    let ul = runs[1]
        .underline
        .as_ref()
        .expect("wavy underline preserved");
    assert!(ul.wavy);
    assert_eq!(ul.color, Some(red));
}

#[test]
fn no_overlays_tiles_whole_line() {
    let theme = Theme::default();
    let font = font("Lilex");
    let default: Hsla = rgb(0x111111);
    let runs = line_runs(&[], &[], 0..7, &font, default, false, &theme, None);
    assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), 7);
}

#[test]
fn ghost_display_shift_and_inverse() {
    let ghost = Some((4usize, 3usize)); // 3 ghost bytes injected at index 4
    // Point itself (== insertion index) does NOT shift: the cursor renders
    // before the ghost.
    assert_eq!(ghost_to_display(4, ghost), 4);
    // Everything after point shifts right by the ghost length.
    assert_eq!(ghost_to_display(5, ghost), 8);
    assert_eq!(ghost_to_display(3, ghost), 3);
    assert_eq!(ghost_to_display(9, None), 9);
    // Inverse: real positions round-trip…
    for rel in [0, 3, 4, 5, 9] {
        assert_eq!(ghost_from_display(ghost_to_display(rel, ghost), ghost), rel);
    }
    // …and a display index inside the ghost (a click on the suggestion)
    // collapses to the insertion point.
    assert_eq!(ghost_from_display(5, ghost), 4);
    assert_eq!(ghost_from_display(7, ghost), 4);
}

#[test]
fn inject_ghost_run_splits_covering_run() {
    let font = font("Lilex");
    let c: Hsla = rgb(0x111111);
    let g: Hsla = rgb(0x888888);
    let ghost = plain_run(3, font.clone(), g);
    // Mid-run: [6] at index 4 → [4, 3(ghost), 2].
    let runs = inject_ghost_run(vec![plain_run(6, font.clone(), c)], 4, ghost.clone());
    assert_eq!(
        runs.iter().map(|r| r.len).collect::<Vec<_>>(),
        vec![4, 3, 2]
    );
    assert_eq!(runs[1].color, g);
    // On a run boundary: [2, 4] at index 2 → the ghost slots between them.
    let runs = inject_ghost_run(
        vec![plain_run(2, font.clone(), c), plain_run(4, font.clone(), c)],
        2,
        ghost.clone(),
    );
    assert_eq!(
        runs.iter().map(|r| r.len).collect::<Vec<_>>(),
        vec![2, 3, 4]
    );
    assert_eq!(runs[1].color, g);
    // At the start and past the end (EOL), and on an empty line.
    let runs = inject_ghost_run(vec![plain_run(5, font.clone(), c)], 0, ghost.clone());
    assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![3, 5]);
    let runs = inject_ghost_run(vec![plain_run(5, font.clone(), c)], 5, ghost.clone());
    assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![5, 3]);
    let runs = inject_ghost_run(Vec::new(), 0, ghost);
    assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![3]);
}

#[test]
fn bold_face_bolds_runs_without_needing_a_color() {
    let mut theme = Theme::default();
    theme.set_bold("feeds-unread", true); // NO color entry on purpose
    let font = font("Lilex");
    let default: Hsla = rgb(0x222222);
    // Whole-line-face path: caller resolves the face to `default` (fallback
    // — the face has no color) and passes its bold flag as the base.
    let runs = line_runs(
        &[],
        &[],
        0..7,
        &font,
        theme.color("feeds-unread", default),
        theme.is_bold("feeds-unread"),
        &theme,
        None,
    );
    assert_eq!(runs[0].font.weight, FontWeight::BOLD);
    assert_eq!(runs[0].color, default, "colorless bold face keeps default");
    // Overlay path: a bold overlay bolds only its sub-range.
    let overlays = vec![(2usize..5usize, SharedString::from("feeds-unread"))];
    let runs = line_runs(&[], &overlays, 0..10, &font, default, false, &theme, None);
    assert_eq!(runs[0].font.weight, FontWeight::NORMAL);
    assert_eq!(runs[1].font.weight, FontWeight::BOLD);
    assert_eq!(runs[2].font.weight, FontWeight::NORMAL);
}

#[test]
fn overlay_face_edges_snap_to_char_boundaries() {
    let mut theme = Theme::default();
    let red: Hsla = rgb(0xff0000);
    theme.set("hl", red);
    let font = font("Lilex");
    let default: Hsla = rgb(0x000000);
    // "aé b": "é" is bytes 1..3; the face [2,4) starts inside it.
    let text = "aé b";
    let overlays = vec![(2usize..4usize, SharedString::from("hl"))];
    let runs = line_runs(
        &[],
        &overlays,
        0..5,
        &font,
        default,
        false,
        &theme,
        Some(text),
    );
    let lens: Vec<usize> = runs.iter().map(|r| r.len).collect();
    assert_eq!(lens, vec![1, 3, 1], "face widened to cover all of é");
    let mut at = 0;
    for len in lens {
        at += len;
        assert!(text.is_char_boundary(at));
    }
    // An end inside a multibyte char widens up to the char's end.
    let overlays = vec![(0usize..2usize, SharedString::from("hl"))];
    let runs = line_runs(
        &[],
        &overlays,
        0..5,
        &font,
        default,
        false,
        &theme,
        Some(text),
    );
    assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![3, 2]);
}

#[test]
fn suffix_goes_after_ghost_text_anchored_at_eol() {
    // Line text ends at display index 5; ghost of 7 bytes at EOL.
    assert_eq!(display_end(5, Some((5, 7))), 12);
    // A ghost mid-line also pushes the end right.
    assert_eq!(display_end(5, Some((2, 7))), 12);
    assert_eq!(display_end(5, None), 5);
}

#[test]
fn hidden_range_maps_are_inverse() {
    // "*** Title": collapse the first two stars (bytes [0,2)).
    let holes = [(0usize, 2usize)];
    // Buffer offset -> display index: hidden bytes map to the hole start (0),
    // the surviving star (offset 2) lands at display 0, then 1:1.
    assert_eq!(to_display(0, &holes), 0);
    assert_eq!(to_display(1, &holes), 0);
    assert_eq!(to_display(2, &holes), 0); // surviving '*'
    assert_eq!(to_display(3, &holes), 1); // ' '
    assert_eq!(to_display(4, &holes), 2); // 'T'
    // Inverse lands just past the hole, and round-trips for visible offsets.
    assert_eq!(from_display(0, &holes), 2);
    assert_eq!(from_display(1, &holes), 3);
    assert_eq!(from_display(2, &holes), 4);
    for rel in 2..=8 {
        assert_eq!(from_display(to_display(rel, &holes), &holes), rel);
    }
    // Identity when there are no holes.
    assert_eq!(to_display(5, &[]), 5);
    assert_eq!(from_display(5, &[]), 5);
}

#[test]
fn hidden_range_splices_text_and_runs() {
    assert_eq!(remove_holes("*** Title", &[(0, 2)]), "* Title");
    assert_eq!(remove_holes("no holes", &[]), "no holes");
    // Two disjoint holes.
    assert_eq!(remove_holes("abcdef", &[(1, 2), (4, 5)]), "acdf");

    let font = font("Lilex");
    let c: Hsla = rgb(0);
    // One run of len 9 ("*** Title"), collapse [0,2) -> run shrinks to 7.
    let runs = punch_runs(vec![plain_run(9, font.clone(), c)], &[(0, 2)]);
    assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![7]);
    // A run fully inside a hole is dropped.
    let runs = punch_runs(
        vec![plain_run(2, font.clone(), c), plain_run(5, font.clone(), c)],
        &[(0, 2)],
    );
    assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![5]);
}

#[test]
fn expand_tabs_expands_to_tab_stops_without_literal_tabs() {
    // Fast path: no tabs, unchanged text and empty map.
    let (out, tabs) = expand_tabs("plain text".into(), 4);
    assert_eq!(out, "plain text");
    assert!(tabs.is_empty());

    // Leading tabs (e.g. Info.plist indentation).
    let (out, tabs) = expand_tabs("\t\t<dict>".into(), 4);
    assert_eq!(out, "        <dict>");
    assert_eq!(tabs, vec![(0, 4), (1, 4)]);
    assert!(!out.contains('\t'));

    // Mid-line tabs stop at the next multiple of tab_width.
    let (out, tabs) = expand_tabs("ab\tc".into(), 4);
    assert_eq!(out, "ab  c");
    assert_eq!(tabs, vec![(2, 2)]);

    // A 1-column tab is still replaced by a space (no tofu glyph) and adds no shift.
    let (out, tabs) = expand_tabs("abc\td".into(), 4);
    assert_eq!(out, "abc d");
    assert!(tabs.is_empty());

    // Wide CJK characters (2 columns each) determine the column before a tab.
    let (out, tabs) = expand_tabs("日本\tx".into(), 4);
    assert_eq!(out, "日本    x");
    assert_eq!(tabs, vec![(6, 4)]);

    // tab_width == 0 clamps to 1 instead of panicking on `% 0`.
    let (out, tabs) = expand_tabs("\tx".into(), 0);
    assert_eq!(out, " x");
    assert!(tabs.is_empty());
}

#[test]
fn expand_tab_runs_stretches_covering_runs_to_match_display_len() {
    let font = font("Lilex");
    let a: Hsla = rgb(0x111111);
    let b: Hsla = rgb(0x222222);

    // "\t<key>": runs [1 ("\t"), 5 ("<key>")] -> [4 ("    "), 5 ("<key>")].
    let (expanded, tabs) = expand_tabs("\t<key>".into(), 4);
    let runs = expand_tab_runs(
        vec![plain_run(1, font.clone(), a), plain_run(5, font.clone(), b)],
        &tabs,
    );
    assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![4, 5]);
    assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), expanded.len());

    // Single run covering multiple tabs: "\t\t<dict>" (len 8) -> len 14.
    let (expanded, tabs) = expand_tabs("\t\t<dict>".into(), 4);
    let runs = expand_tab_runs(vec![plain_run(8, font.clone(), a)], &tabs);
    assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![14]);
    assert_eq!(runs[0].len, expanded.len());

    // Multibyte UTF-8 before a tab: "日本\tx" (runs [6, 1, 1]) -> [6, 4, 1].
    let (expanded, tabs) = expand_tabs("日本\tx".into(), 4);
    let runs = expand_tab_runs(
        vec![
            plain_run(6, font.clone(), a),
            plain_run(1, font.clone(), b),
            plain_run(1, font.clone(), a),
        ],
        &tabs,
    );
    assert_eq!(
        runs.iter().map(|r| r.len).collect::<Vec<_>>(),
        vec![6, 4, 1]
    );
    assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), expanded.len());
}

#[test]
fn tab_display_mapping_round_trips_and_snaps_interior_clicks() {
    // "\t\tx" with tab_width = 4 -> "        x" (len 9), tabs = [(0, 4), (1, 4)].
    let (expanded, tabs) = expand_tabs("\t\tx".into(), 4);
    assert_eq!(expanded.len(), 9);
    assert_eq!(tabs_to_display(0, &tabs), 0);
    assert_eq!(tabs_to_display(1, &tabs), 4);
    assert_eq!(tabs_to_display(2, &tabs), 8);
    assert_eq!(tabs_to_display(3, &tabs), 9);

    // Every source offset round-trips exactly.
    for src in 0..=3 {
        assert_eq!(tabs_from_display(tabs_to_display(src, &tabs), &tabs), src);
    }

    // Interior clicks snap to the nearer tab edge (ties stay on the tab), and
    // stay monotonically non-decreasing across the full display length.
    let mapped: Vec<usize> = (0..=expanded.len())
        .map(|d| tabs_from_display(d, &tabs))
        .collect();
    assert_eq!(mapped, vec![0, 0, 0, 1, 1, 1, 1, 2, 2, 3]);
}

#[test]
fn line_layout_maps_holes_ghost_and_tabs_together() {
    // Buffer line "**a\tb" (len 5), hole [0, 2) hides "**" -> "a\tb".
    // Ghost "X\tY" inserted at buffer offset 3 (post-hole index 1) -> "aX\tY\tb".
    let text = "**a\tb";
    let holes = vec![(0usize, 2usize)];
    let mut disp = remove_holes(text, &holes);
    let ghost_at = to_display(3, &holes);
    let ghost = Some((ghost_at, 3usize));
    disp.insert_str(ghost_at, "X\tY");
    let (expanded, tabs) = expand_tabs(disp, 4);
    assert_eq!(expanded, "aX  Y   b");

    let layout = LineLayout {
        wrapped: WrappedLine::default(),
        top: px(0.),
        range: 0..text.len(),
        holes,
        indent: px(0.),
        height: px(20.),
        content_dy: px(0.),
        ghost,
        tabs,
    };

    // Visible buffer offsets map to their exact bytes in "aX  Y   b":
    assert_eq!(layout.to_display(2), 0); // 'a'
    assert_eq!(layout.to_display(3), 1); // point before ghost "X  Y"
    assert_eq!(layout.to_display(4), 8); // 'b'
    assert_eq!(layout.to_display(5), 9); // EOL

    // Visible buffer offsets round-trip.
    for rel in 2..=5 {
        assert_eq!(layout.from_display(layout.to_display(rel)), rel);
    }
    // Clicking anywhere inside the ghost text ("X  Y", display 1..5) collapses to point (3).
    for d in 1..5 {
        assert_eq!(layout.from_display(d), 3);
    }
    // Clicking inside the buffer's expanded tab (display 5..8) snaps to 3 or 4.
    assert_eq!(layout.from_display(5), 3);
    assert_eq!(layout.from_display(6), 3);
    assert_eq!(layout.from_display(7), 4);
    assert_eq!(layout.from_display(8), 4);
    assert_eq!(layout.from_display(9), 5);
}
