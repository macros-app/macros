use ropey::Rope;

use super::*;

/// Text plotting: scheme/plot.scm over the textplot-* primitives.
mod plot_tests {
    use super::*;

    fn engine_with(text: &str, point: usize) -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        engine.set_snapshot(EditorSnapshot {
            name: "notes.txt".into(),
            text: Rope::from_str(text),
            point,
            ..Default::default()
        });
        // Every span of a plot must lie inside its row, on char boundaries.
        engine
            .eval(
                r#"(define (plot-test-all? ok? xs)
                     (or (null? xs) (and (ok? (car xs)) (plot-test-all? ok? (cdr xs)))))
                   (define (plot-test-valid? p)
                     (plot-test-all?
                       (lambda (row)
                         (let ((n (utf8-length (plot-row-text row))))
                           (plot-test-all?
                             (lambda (s) (and (<= 0 (car s)) (< (car s) (cadr s))
                                              (<= (cadr s) n) (string? (nth s 2))))
                             (plot-row-spans row))))
                       p))"#,
            )
            .unwrap();
        engine
    }

    fn value(engine: &ScriptEngine, q: &str) -> String {
        match engine.eval(q) {
            Ok(r) => r.value.unwrap_or_default(),
            Err(e) => panic!("{q}: {e}"),
        }
    }

    #[test]
    fn sparkline_and_bars() {
        let e = engine_with("", 0);
        assert_eq!(
            value(&e, "(plot-sparkline-string (list 0 1 2 3 4 5 6 7))"),
            r#""▁▂▃▄▅▆▇█""#
        );
        // Primitive auto-ranges when lo/hi are #f, and supports partial bounds.
        assert_eq!(
            value(&e, "(textplot-sparkline '(1 3 2 5 4 8) #f #f)"),
            r#""▁▃▂▅▄█""#
        );
        assert_eq!(
            value(&e, "(textplot-sparkline '(1 3 2 5 4 8) 0 #f)"),
            r#""▂▄▃▅▅█""#
        );
        assert_eq!(
            value(&e, "(textplot-sparkline '(1 3 2 5 4 8) #f 16)"),
            r#""▁▂▁▃▂▄""#
        );
        assert_eq!(value(&e, "(textplot-sparkline '() #f #f)"), r#""""#);
        assert_eq!(value(&e, "(textplot-sparkline '(5 5 5) #f #f)"), r#""▄▄▄""#);
        assert_eq!(
            value(&e, "(plot-sparkline (list 1 2) 'face \"x\")"),
            r#"(("▁█" ((0 6 "x"))))"#
        );
        // Labels padded to the widest; bar at ⅛ resolution; value after.
        assert_eq!(
            value(
                &e,
                "(map plot-row-text (plot-bars (list (list \"a\" 4) (list \"bb\" 1)) 'width 4))"
            ),
            r#"("a  ████ 4" "bb █    1")"#
        );
        assert_eq!(
            value(
                &e,
                "(plot-test-valid? (plot-bars (list (list \"a\" 4) (list 'b 1.5)) 'colors #t))"
            ),
            "#t"
        );
    }

    #[test]
    fn insert_offsets_spans_by_bytes_after_multibyte_text() {
        // "héllo " is 7 bytes (é is 2) but 6 chars: spans must start at byte 7.
        let e = engine_with("héllo ", 7);
        let cmds = e
            .eval("(plot-insert (plot-sparkline (list 1 2)))")
            .unwrap()
            .commands;
        assert!(
            matches!(&cmds[0], EditorCommand::Insert(t) if t == "▁█"),
            "{cmds:?}"
        );
        assert!(
            matches!(&cmds[1], EditorCommand::OverlayFace { start: 7, end: 13, face } if face == "plot-series-0"),
            "{cmds:?}"
        );
    }

    #[test]
    fn line_and_scatter_frame_axes() {
        let e = engine_with("", 0);
        let rows = |q: &str| value(&e, &format!("(length {q})"));
        let lines = "(plot-lines (list (list \"a\" (list 0 1 2 3)) (list \"b\" (list 3 2 1 0))) 'width 20 'height 5 'title \"t\")";
        // title + 5 canvas rows + axis + x labels + legend
        assert_eq!(rows(lines), "9");
        assert_eq!(value(&e, &format!("(plot-test-valid? {lines})")), "#t");
        let text = value(&e, &format!("(plot-text {lines})"));
        assert!(text.contains('┤') && text.contains('└'), "{text}");
        assert!(text.contains("■ a") && text.contains("■ b"), "{text}");
        // Both series' faces are used.
        let spans = value(&e, &format!("(plot-spans {lines} 0)"));
        assert!(
            spans.contains("plot-series-0") && spans.contains("plot-series-1"),
            "{spans}"
        );

        // (x y) points; one named series → no legend by default.
        let scatter = "(plot-scatter (list (list \"s\" (list (list 0 0) (list 5 5) (list 10 2)))) 'width 10 'height 3)";
        assert_eq!(value(&e, &format!("(plot-test-valid? {scatter})")), "#t");
        assert_eq!(rows(scatter), "5");
        // Bare y-values are a single unnamed series with no legend.
        assert_eq!(rows("(plot-lines (list 5 5 5) 'width 10 'height 3)"), "5");
    }

    #[test]
    fn histogram_counts_land_in_bins() {
        let e = engine_with("", 0);
        let h = "(plot-histogram (list 0 0 0 0 1 1 9) 'bins 2 'bin-width 2 'height 2)";
        assert_eq!(value(&e, &format!("(plot-test-valid? {h})")), "#t");
        let text = value(&e, &format!("(plot-text {h})"));
        // 6 values in the low bin, 1 in the high bin; the count axis rounds
        // up to 10 so its top is labeled (6/10 and 1/10 of 16 eighths).
        let lines: Vec<&str> = text.trim_matches('"').split("\\n").collect();
        assert_eq!(
            lines,
            vec!["10 ┤▂   ", " 0 ┤█ ▂ ", "   └────", "    0  9"],
            "{text}"
        );
    }

    #[test]
    fn heatmap_cell_and_half_modes() {
        let e = engine_with("", 0);
        let cell = "(plot-heatmap (list (list 0 5) (list 10 #f)) 'row-labels (list \"r1\" \"r2\") 'col-labels (list \"a\" \"b\"))";
        assert_eq!(value(&e, &format!("(plot-test-valid? {cell})")), "#t");
        let spans = value(&e, &format!("(plot-spans {cell} 0)"));
        assert!(
            spans.contains("plot-heat-0-bg") && spans.contains("plot-heat-7-bg"),
            "{spans}"
        );
        // header + 2 rows + scale
        assert_eq!(value(&e, &format!("(length {cell})")), "4");

        let half = "(plot-heatmap (list (list 0 1) (list 1 0) (list 0 0)) 'mode 'half 'scale #f)";
        assert_eq!(value(&e, &format!("(plot-test-valid? {half})")), "#t");
        // 3 data rows → 2 text rows; the first pairs distinct top/bottom faces.
        assert_eq!(
            value(&e, &format!("(map plot-row-text {half})")),
            r#"("▀▀" "▀▀")"#
        );
        let spans = value(&e, &format!("(plot-spans {half} 0)"));
        assert!(spans.contains("plot-heat-7-bg"), "{spans}");
    }

    #[test]
    fn normal_pdf_and_cdf() {
        let e = engine_with("", 0);
        let num = |q: &str| value(&e, q).parse::<f64>().unwrap();
        assert!((num("(plot-normal-pdf 0 0 1)") - 0.398_942).abs() < 1e-5);
        assert!((num("(plot-normal-pdf 7 5 2)") - 0.120_985).abs() < 1e-5);
        assert!((num("(plot-normal-cdf 0 0 1)") - 0.5).abs() < 1e-6);
        assert!((num("(plot-normal-cdf 1.96 0 1)") - 0.975_002).abs() < 1e-6);
        assert!((num("(plot-normal-cdf -1 0 1)") - 0.158_655).abs() < 1e-6);
        assert!((num("(plot-normal-cdf 13 10 3)") - 0.841_345).abs() < 1e-6);
        assert_eq!(value(&e, "(plot--percent 0.6826894)"), r#""68.3%""#);
        assert_eq!(value(&e, "(plot--percent 0.99999)"), r#""100.0%""#);
    }

    #[test]
    fn function_plot_shades_under_the_first_curve() {
        let e = engine_with("", 0);
        // y = x over 0…10, shaded 5…10: the fill sits only in the right half.
        let p = "(plot-function (lambda (x) x) 0 10 'width 10 'height 2 'shade (list 5 10))";
        assert_eq!(value(&e, &format!("(plot-test-valid? {p})")), "#t");
        let text = value(&e, &format!("(plot-text {p})"));
        let lines: Vec<&str> = text.trim_matches('"').split("\\n").collect();
        // 2 canvas rows + axis + x labels; y axis rounded out to 0…10.
        assert_eq!(lines.len(), 4, "{text}");
        assert!(
            lines[0].starts_with("10 ┤") && lines[1].starts_with(" 0 ┤"),
            "{text}"
        );
        assert_eq!(lines[3], "    0       10", "{text}");
        let spans = value(&e, &format!("(plot-spans {p} 0)"));
        assert!(
            spans.contains("plot-shade") && spans.contains("plot-series-0"),
            "{spans}"
        );
        // Every plot-shade cell is in the right half of the canvas (col >= 5).
        let shaded = value(
            &e,
            &format!(
                "(map (lambda (row) (map car (filter (lambda (s) (equal? (nth s 2) \"plot-shade\")) (plot-row-spans row)))) {p})"
            ),
        );
        // Row prefix "10 ┤" is 2+1+3 = 6 bytes; braille cells are 3 bytes.
        for start in shaded
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|n| n.parse::<usize>().ok())
        {
            assert!(start >= 6 + 5 * 3, "shade at byte {start}: {shaded}");
        }

        // No shading → no plot-shade; a per-range face overrides the default.
        let plain = value(
            &e,
            "(plot-spans (plot-function (lambda (x) x) 0 1 'width 8 'height 2) 0)",
        );
        assert!(!plain.contains("plot-shade"), "{plain}");
        let custom = value(
            &e,
            "(plot-spans (plot-function (lambda (x) 1) 0 1 'width 8 'height 6 'shade (list (list 0 1 \"hot\"))) 0)",
        );
        assert!(custom.contains("hot"), "{custom}");
    }

    #[test]
    fn function_plot_skips_undefined_samples_and_multiple_functions() {
        let e = engine_with("", 0);
        // 1/x is ±inf at 0 and sqrt of a negative isn't real: both become gaps,
        // and the y range comes only from the finite samples.
        let p = "(plot-function (list (list \"inv\" (lambda (x) (if (= x 0) (/ 1.0 0.0) (/ 1.0 x)))) (list \"half\" (lambda (x) (if (< x 0) #f (* 0.5 x))))) -2 2 'width 12 'height 4)";
        assert_eq!(value(&e, &format!("(plot-test-valid? {p})")), "#t");
        let text = value(&e, &format!("(plot-text {p})"));
        assert!(text.contains("■ inv") && text.contains("■ half"), "{text}");
        let spans = value(&e, &format!("(plot-spans {p} 0)"));
        assert!(
            spans.contains("plot-series-0") && spans.contains("plot-series-1"),
            "{spans}"
        );
    }

    #[test]
    fn normal_plot_titles_ticks_and_probability() {
        let e = engine_with("", 0);
        let p = "(plot-normal 0 1 'width 49 'height 6 'shade (list -1 1))";
        assert_eq!(value(&e, &format!("(plot-test-valid? {p})")), "#t");
        let text = value(&e, &format!("(plot-text {p})"));
        let lines: Vec<&str> = text.trim_matches('"').split("\\n").collect();
        assert!(
            lines[0].contains("N(μ=0, σ=1)") && lines[0].contains("shaded: 68.3%"),
            "{text}"
        );
        // Whole-sigma ticks −4…4 along the axis, each marked ┬.
        let axis = lines[lines.len() - 2];
        assert_eq!(axis.matches('┬').count(), 9, "{text}");
        let labels = lines[lines.len() - 1];
        for t in ["-4", "-2", "0", "2", "4"] {
            assert!(labels.split_whitespace().any(|w| w == t), "{t}: {text}");
        }
        // y starts at 0 and tops out at a whole tick at or above the 0.399 peak.
        assert!(lines[1].trim_start().starts_with("0.4"), "{text}");

        // Two tails; ranges past the x range are clamped (P = 5%).
        let tails = value(
            &e,
            "(plot-text (plot-normal 100 15 'shade (list (list -1000 70.6) (list 129.4 1000))))",
        );
        assert!(
            tails.contains("N(μ=100, σ=15)") && tails.contains("shaded: 5.0%"),
            "{tails}"
        );
        // A caller's title wins over the generated one.
        let titled = value(&e, "(plot-text (plot-normal 0 1 'title \"IQ\"))");
        assert!(titled.contains("IQ") && !titled.contains("μ="), "{titled}");
    }

    #[test]
    fn frame_end_labels_still_separate_when_crowded() {
        let e = engine_with("", 0);
        assert_eq!(
            value(
                &e,
                "(plot--place-labels (plot--end-labels 4 \"-100\" \"200\"))"
            ),
            r#""-100 200""#
        );
        assert_eq!(
            value(
                &e,
                "(plot--place-labels (plot--centred-labels 10 (list (list 0 \"a\") (list 5 \"bb\") (list 9 \"c\"))))"
            ),
            r#""a   bb   c""#
        );
    }

    #[test]
    fn plots_tolerate_bad_data_and_ranges() {
        let e = engine_with("", 0);
        let valid = |q: &str| value(&e, &format!("(plot-test-valid? {q})"));
        // Infinite values are dropped, not crashes or squashed axes.
        assert_eq!(valid("(plot-histogram (list 1 2 (/ 1.0 0.0)))"), "#t");
        let lines = value(
            &e,
            "(plot-text (plot-lines (list 1 (/ 1.0 0.0) 3) 'width 10 'height 3))",
        );
        assert!(lines.contains('┤'), "y axis lost its labels: {lines}");
        // A pinned y-min above every data point, and a reversed x range.
        assert_eq!(
            valid("(plot-lines (list 1 2 3) 'y-min 5 'width 10 'height 3)"),
            "#t"
        );
        assert_eq!(valid("(plot-function sin 6 -6 'width 10 'height 3)"), "#t");
        // All-equal values at a magnitude where ±1 rounds away.
        assert_eq!(
            valid("(plot-lines (list 1e17 1e17) 'width 10 'height 3)"),
            "#t"
        );
        // A normal with no spread is an error, not a blank chart.
        assert!(e.eval("(plot-normal 0 0)").is_err());
        assert!(e.eval("(plot-normal 0 -1)").is_err());
    }

    #[test]
    fn plot_options_are_normalised() {
        let e = engine_with("", 0);
        // Unsorted x-ticks still label left to right under their marks.
        let text = value(
            &e,
            "(plot-text (plot-function sin -6 6 'width 40 'height 3 'x-ticks (list 6 0 -6)))",
        );
        let lines: Vec<&str> = text.trim_matches('"').split("\\n").collect();
        let labels = lines[lines.len() - 1];
        let (a, b, c) = (
            labels.find("-6").unwrap(),
            labels.find(" 0 ").unwrap(),
            labels.rfind('6').unwrap(),
        );
        assert!(
            a < b && b < c && labels.chars().count() <= 4 + 40 + 1,
            "{text}"
        );
        // A reversed shade range is the same range.
        let rev = value(&e, "(plot-text (plot-normal 0 1 'shade (list 1.96 -1.96)))");
        assert!(rev.contains("shaded: 95.0%"), "{rev}");
        // The percentage covers the whole distribution, even off the plot.
        let off = value(
            &e,
            "(plot-text (plot-normal 0 1 'x-max 1 'shade (list 0 1000)))",
        );
        assert!(off.contains("shaded: 50.0%"), "{off}");
    }

    #[test]
    fn histogram_count_axis_and_flat_data() {
        let e = engine_with("", 0);
        // Tallest bin holds 1: the count axis steps by whole numbers.
        let text = value(
            &e,
            "(plot-text (plot-histogram (list 1 2 3) 'bins 3 'height 6))",
        );
        assert!(!text.contains("0.5"), "{text}");
        // All-equal values land mid-axis, labeled around the value.
        let flat = value(
            &e,
            "(map plot-row-text (plot-histogram (list 5 5 5) 'bins 3 'bin-width 1 'height 2))",
        );
        assert!(flat.contains(" █ ") || flat.contains("┤ █"), "{flat}");
        // Half-height heatmaps ignore 'row-labels instead of leaving a blank margin.
        let half = value(
            &e,
            "(map plot-row-text (plot-heatmap (list (list 0 1) (list 1 0)) 'mode 'half 'scale #f 'row-labels (list \"a\" \"b\")))",
        );
        assert_eq!(half, r#"("▀▀")"#);
    }

    #[test]
    fn themes_define_plot_faces_backgrounds_and_font() {
        for theme in ["macros-dark", "macros-light"] {
            let e = engine_with("", 0);
            let cmds = e
                .eval(&crate::runtime::theme_script(theme).unwrap())
                .unwrap()
                .commands;
            let font = cmds.iter().filter(|c| matches!(c, EditorCommand::SetFaceFont(f, fam) if f.starts_with("plot-") && fam == "Macros Plot")).count();
            let bg = cmds.iter().filter(|c| matches!(c, EditorCommand::SetFaceBackground(f, _) if f.starts_with("plot-heat-"))).count();
            // 6 series + 3 severity (ok/warn/error) + shade + 8 heat = 18 font bindings;
            // 8 heat -bg + 8 heat -cell = 16 background bindings.
            assert_eq!((font, bg), (18, 16), "{theme}");
        }
    }

    #[test]
    fn plot_beside_and_rich_bars_lines_heatmaps() {
        let e = engine_with("", 0);

        // Per-bar face override, stacked bar segments, and title on plot-bars.
        let bars = r#"(plot-bars (list (list "ok" 25 "plot-ok") (list "hot" 85 "plot-error") (list "mix" (list (list 40 "plot-series-0") (list 20 "plot-series-1")))) 'width 20 'max 100 'title "Usage %")"#;
        assert_eq!(value(&e, &format!("(plot-test-valid? {bars})")), "#t");
        let btext = value(&e, &format!("(plot-text {bars})"));
        assert!(btext.contains("Usage %") && btext.contains("60"), "{btext}");
        let bspans = value(&e, &format!("(plot-spans {bars} 0)"));
        assert!(
            bspans.contains("plot-ok")
                && bspans.contains("plot-error")
                && bspans.contains("plot-series-0")
                && bspans.contains("plot-series-1"),
            "{bspans}"
        );

        // plot-beside composes two uneven-height plots cleanly with valid spans.
        let beside = r#"(plot-beside (plot-bars (list (list "a" 10) (list "b" 20) (list "c" 5)) 'width 10) (plot-bars (list (list "x" 5)) 'width 8) 'gap 3)"#;
        assert_eq!(value(&e, &format!("(plot-test-valid? {beside})")), "#t");
        assert_eq!(value(&e, &format!("(length {beside})")), "3");
        let row0 = value(&e, &format!("(plot-row-text (car {beside}))"));
        assert!(row0.contains("a ") && row0.contains("x "), "{row0}");

        // plot-lines: 'hlines, 'vlines, 'x-labels, and single-end y-min nice-range.
        let lines = r#"(plot-lines (list 5 18 26) 'width 24 'height 6 'y-min 0 'x-labels (list "20:00" "20:05" "20:10") 'hlines (list (list 20 "plot-warn")) 'vlines (list 1))"#;
        assert_eq!(value(&e, &format!("(plot-test-valid? {lines})")), "#t");
        let ltext = value(&e, &format!("(plot-text {lines})"));
        assert!(
            ltext.contains("20:00") && ltext.contains("20:10"),
            "{ltext}"
        );
        // Single-end pinned y-min=0 snaps the top outward so the top row has a tick.
        let lrows: Vec<&str> = ltext.trim_matches('"').split("\\n").collect();
        assert!(
            lrows[0].contains('┤'),
            "expected top y-axis tick label: {ltext}"
        );
        let lspans = value(&e, &format!("(plot-spans {lines} 0)"));
        assert!(lspans.contains("plot-warn"), "{lspans}");

        // plot-heatmap 'values #t renders formatted numbers with plot-heat-N-cell faces.
        let hm = r#"(plot-heatmap (list (list 12 88) (list 45 #f)) 'values #t 'row-labels (list "n1" "n2") 'col-labels (list "CPU" "MEM"))"#;
        assert_eq!(value(&e, &format!("(plot-test-valid? {hm})")), "#t");
        let htext = value(&e, &format!("(plot-text {hm})"));
        assert!(
            htext.contains("12") && htext.contains("88") && htext.contains("45"),
            "{htext}"
        );
        let hspans = value(&e, &format!("(plot-spans {hm} 0)"));
        assert!(
            hspans.contains("plot-heat-0-cell") && hspans.contains("plot-heat-7-cell"),
            "{hspans}"
        );
    }

    #[test]
    fn demo_renders_and_face_background_is_a_command() {
        let e = engine_with("", 0);
        let cmds = e.eval("(plot-demo)").unwrap().commands;
        assert!(
            cmds.iter().any(
                |c| matches!(c, EditorCommand::RenderBuffer { name, .. } if name == "*plot-demo*")
            ),
            "{cmds:?}"
        );
        let cmds = e
            .eval("(set-face-background \"x-bg\" \"#123456\")")
            .unwrap()
            .commands;
        assert!(
            matches!(&cmds[..], [EditorCommand::SetFaceBackground(f, c)] if f == "x-bg" && c == "#123456")
        );
    }
}

/// Org ↔ plot: scheme babel blocks (org.scm) and org-plot/text (plotting-org.scm).
mod org_plot_tests {
    use super::*;

    fn engine_with(text: &str, point: usize) -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        engine.set_snapshot(EditorSnapshot {
            name: "notes.org".into(),
            text: Rope::from_str(text),
            point,
            line: text[..point].matches('\n').count(),
            ..Default::default()
        });
        engine
    }

    fn val(e: &ScriptEngine, q: &str) -> String {
        e.eval(q).unwrap().value.unwrap_or_default()
    }

    /// The text of the command's ReplaceRegion, i.e. the rewritten buffer.
    fn replaced(e: &ScriptEngine, q: &str) -> String {
        e.eval(q)
            .unwrap()
            .commands
            .into_iter()
            .find_map(|c| match c {
                EditorCommand::ReplaceRegion { text, .. } => Some(text),
                _ => None,
            })
            .expect("a ReplaceRegion")
    }

    #[test]
    fn scheme_block_values() {
        let e = engine_with("", 0);
        assert_eq!(val(&e, r#"(org--run-src "scheme" "(+ 1 2)")"#), r#""3""#);
        // A string is written as-is, a define (void) as nothing, and defines persist.
        assert_eq!(val(&e, r#"(org--run-src "scheme" "\"hi\"")"#), r#""hi""#);
        assert_eq!(
            val(&e, r#"(org--run-src "scheme" "(define zz-org 41)")"#),
            r#""""#
        );
        assert_eq!(
            val(&e, r#"(org--run-src "steel" "(+ zz-org 1)")"#),
            r#""42""#
        );
        assert_eq!(
            val(&e, r#"(org--run-src "scheme" "(list 1 \"a\")")"#),
            r#""(1 \"a\")""#
        );
        // Errors are caught and reported as the result.
        assert_eq!(
            val(
                &e,
                r#"(starts-with? (org--run-src "scheme" "(car '())") "Error: ")"#
            ),
            "#t"
        );
        // A plot comes back as its rows.
        assert_eq!(
            val(
                &e,
                r#"(org--styled-rows? (org--run-src "scheme" "(plot-bars (list (list \"a\" 1) (list \"b\" 2)))"))"#
            ),
            "#t"
        );
    }

    #[test]
    fn scheme_block_writes_results() {
        let text = "#+begin_src scheme\n(* 6 7)\n#+end_src\n\nafter\n";
        let e = engine_with(text, 20);
        assert_eq!(
            replaced(&e, "(org-babel-execute)"),
            "#+begin_src scheme\n(* 6 7)\n#+end_src\n#+RESULTS:\n: 42\n\nafter\n"
        );
    }

    #[test]
    fn chart_results_keep_their_colors() {
        // A written chart's rows are remembered, so the fontifier paints them.
        let e = engine_with("", 0);
        e.eval(
            r#"(define zz-p (plot-bars (list (list "a" 1) (list "b" 2))))
                  (org--remember-chart-rows zz-p)"#,
        )
        .unwrap();
        let text = format!(
            "#+RESULTS:\n: {}\n",
            val(&e, "(plot-row-text (car zz-p))").trim_matches('"')
        );
        e.set_snapshot(EditorSnapshot {
            name: "notes.org".into(),
            text: Rope::from_str(&text),
            ..Default::default()
        });
        let commands = e.eval("(org--fontify)").unwrap().commands;
        assert!(
            commands.iter().any(|c| matches!(
                c,
                EditorCommand::OverlayFace { start, face, .. }
                    if face.starts_with("plot-") && *start >= "#+RESULTS:\n: ".len()
            )),
            "no chart face painted: {commands:?}"
        );
        // An unknown results line is still plain.
        assert_eq!(val(&e, r#"(org--chart-line ": hello")"#), "#f");
    }

    #[test]
    fn src_block_body_is_painted_as_a_block() {
        // The body is literal code: org-block, never parsed for emphasis (the
        // `/repos/` in a path must not turn italic).
        let text = "#+BEGIN_SRC scheme\n(load \"~/repos/x.scm\")\n#+END_SRC\n";
        let e = engine_with("", 0);
        e.set_snapshot(EditorSnapshot {
            name: "notes.org".into(),
            text: Rope::from_str(text),
            ..Default::default()
        });
        let commands = e.eval("(org--fontify)").unwrap().commands;
        let body = "#+BEGIN_SRC scheme\n".len();
        let faces: Vec<_> = commands
            .iter()
            .filter_map(|c| match c {
                EditorCommand::OverlayFace { start, face, .. } => Some((*start, face.as_str())),
                _ => None,
            })
            .collect();
        assert!(faces.contains(&(body, "org-block")), "{faces:?}");
        assert!(
            !faces.iter().any(|(_, f)| *f == "org-italic"),
            "src body parsed for emphasis: {faces:?}"
        );
    }

    #[test]
    fn plot_options_parse() {
        let e = engine_with("", 0);
        assert_eq!(
            val(
                &e,
                r##"(org-plot--parse-options "#+PLOT: title:\"Two words\" ind:1 deps:(2 3) type:bars")"##
            ),
            r#"(("title" "Two words") ("ind" "1") ("deps" "2 3") ("type" "bars"))"#
        );
        assert_eq!(val(&e, r#"(org-plot--parse-deps "2 3")"#), "(1 2)");
    }

    const TABLE: &str = "#+PLOT: title:\"Load\" type:bars\n| day | req | err |\n|-----+-----+-----|\n| mon | 10  | 1   |\n| tue | 25  | 3   |\n\nafter\n";

    #[test]
    fn plot_table_as_bars() {
        let e = engine_with(TABLE, 40);
        let out = replaced(&e, "(org-plot/text)");
        assert!(
            out.starts_with(&TABLE[..TABLE.find("\n\nafter").unwrap()]),
            "{out}"
        );
        assert!(out.contains("|\n#+RESULTS:\n: Load\n"), "{out}");
        // Two deps → a titled chart per column, with each row's label.
        for want in [": req\n", ": err\n", ": mon ", ": tue "] {
            assert!(out.contains(want), "missing {want:?}: {out}");
        }
        assert!(out.ends_with("\n\nafter\n"), "{out}");
    }

    #[test]
    fn plot_table_as_lines() {
        let text = "#+PLOT: deps:(2) width:30 height:5\n| x | y |\n|---+---|\n| 1 | 2 |\n| 2 | 4 |\n| 3 | 1 |\n";
        let e = engine_with(text, 40);
        let out = replaced(&e, "(org-plot/text)");
        let results: Vec<&str> = out
            .lines()
            .skip_while(|l| *l != "#+RESULTS:")
            .skip(1)
            .collect();
        assert!(results.len() >= 5, "{out}");
        assert!(
            results.iter().all(|l| l.starts_with(": ") || l.is_empty()),
            "{out}"
        );
        // Not in a table → no rewrite.
        let e = engine_with("plain\n", 0);
        assert!(
            e.eval("(org-plot/text)")
                .unwrap()
                .commands
                .iter()
                .all(|c| !matches!(c, EditorCommand::ReplaceRegion { .. }))
        );
    }

    #[test]
    fn plot_key_is_bound() {
        let e = engine_with("", 0);
        assert_eq!(
            val(&e, r#"(key-binding "org-mode" "ctrl-c \" g")"#),
            r#""org-plot/text""#
        );
    }
}
