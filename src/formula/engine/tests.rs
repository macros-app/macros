use super::*;

#[cfg(test)]
mod engine_tests {
    use std::collections::BTreeMap;

    use super::*;

    /// A sheet in a map, for tests.
    #[derive(Default)]
    struct MapSheet {
        cells: BTreeMap<(usize, usize), String>,
        extent: (usize, usize),
        /// Other sheets, by lower-case name.
        others: HashMap<String, SheetValues>,
    }

    impl MapSheet {
        fn set(&mut self, name: &str, text: &str) -> (usize, usize) {
            let pos = crate::grid::view::parse_cell_name(name).unwrap();
            let stored = if text.starts_with('=') {
                store_formula(text)
            } else {
                text.to_string()
            };
            if stored.is_empty() {
                self.cells.remove(&pos);
            } else {
                self.cells.insert(pos, stored);
            }
            self.extent = (self.extent.0.max(pos.0 + 1), self.extent.1.max(pos.1 + 1));
            pos
        }
    }

    impl Source for MapSheet {
        fn text(&self, row: usize, col: usize) -> &str {
            self.cells.get(&(row, col)).map_or("", String::as_str)
        }
        fn extent(&self) -> (usize, usize) {
            self.extent
        }
        fn for_each_in_column(
            &self,
            col: usize,
            rows: std::ops::Range<usize>,
            f: &mut dyn FnMut(usize, &str),
        ) {
            for r in rows {
                f(r, self.text(r, col));
            }
        }
        fn now(&self) -> f64 {
            45000.0
        }
        fn other_sheet(&self, name: &str) -> Option<&SheetValues> {
            self.others.get(&name.to_lowercase())
        }
    }

    fn val(e: &Engine, name: &str) -> Value {
        let (r, c) = crate::grid::view::parse_cell_name(name).unwrap();
        e.result(r, c).cloned().unwrap_or(Value::Empty)
    }

    fn edit(e: &mut Engine, s: &mut MapSheet, name: &str, text: &str) {
        let pos = s.set(name, text);
        e.cells_changed(s, &[pos]);
        assert!(e.recalc(s, None));
    }

    #[test]
    fn other_sheets_are_read_and_recalculate_when_they_change() {
        let costs = |a: f64| {
            SheetValues::from_cells([
                (0, 0, Value::text("rent")),
                (1, 0, Value::Number(a)),
                (2, 0, Value::Number(5.0)),
            ])
        };
        let mut s = MapSheet::default();
        s.others.insert("costs".into(), costs(10.0));
        s.set("A1", "=Costs!A2*2");
        s.set("A2", "=SUM(costs!A:A)");
        s.set("A3", "='Costs'!A1&\"!\"");
        s.set("A4", "=Nope!A1");
        s.set("A5", "=A1+1");
        s.set("B1", "7");
        s.set("A6", "=Sheet1!B1+1"); // its own name: a local reference
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "A1"), Value::Number(20.0));
        assert_eq!(val(&e, "A2"), Value::Number(15.0));
        assert_eq!(val(&e, "A3"), Value::text("rent!"));
        assert_eq!(val(&e, "A4"), Value::Error(ErrorKind::Ref));
        // The other sheet changes: its readers and their dependents follow.
        s.others.insert("costs".into(), costs(100.0));
        e.sheet_changed("Costs");
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "A1"), Value::Number(200.0));
        assert_eq!(val(&e, "A5"), Value::Number(201.0));
        assert_eq!(val(&e, "A2"), Value::Number(105.0));
        // A qualified reference to the sheet itself tracks like a local one.
        edit(&mut e, &mut s, "B1", "9");
        assert_eq!(val(&e, "A6"), Value::Number(10.0));
    }

    #[test]
    fn chains_update_incrementally() {
        let mut s = MapSheet::default();
        s.set("A1", "1");
        s.set("A2", "=A1+1");
        s.set("A3", "=A2*10");
        s.set("B1", "=SUM(A1:A3)");
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "A3"), Value::Number(20.0));
        assert_eq!(val(&e, "B1"), Value::Number(23.0));
        edit(&mut e, &mut s, "A1", "5");
        assert_eq!(val(&e, "A3"), Value::Number(60.0));
        assert_eq!(val(&e, "B1"), Value::Number(71.0));
        // Turning a formula into a value and back.
        edit(&mut e, &mut s, "A2", "100");
        assert_eq!(val(&e, "A3"), Value::Number(1000.0));
        assert_eq!(e.formula_count(), 2);
    }

    #[test]
    fn long_chains_need_no_recursion() {
        let mut s = MapSheet::default();
        s.set("A1", "1");
        for r in 2..=20_000 {
            s.set(&format!("A{r}"), &format!("=A{}+1", r - 1));
        }
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "A20000"), Value::Number(20000.0));
        edit(&mut e, &mut s, "A1", "0");
        assert_eq!(val(&e, "A20000"), Value::Number(19999.0));
    }

    #[test]
    fn cycles_are_circ_and_recover() {
        let mut s = MapSheet::default();
        s.set("A1", "=B1+1");
        s.set("B1", "=A1+1");
        s.set("C1", "=A1*2");
        s.set("D1", "=D1");
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "A1"), Value::Error(ErrorKind::Circ));
        assert_eq!(val(&e, "B1"), Value::Error(ErrorKind::Circ));
        assert_eq!(val(&e, "C1"), Value::Error(ErrorKind::Circ));
        assert_eq!(val(&e, "D1"), Value::Error(ErrorKind::Circ));
        // Breaking the cycle recovers every member.
        edit(&mut e, &mut s, "B1", "4");
        assert_eq!(val(&e, "A1"), Value::Number(5.0));
        assert_eq!(val(&e, "C1"), Value::Number(10.0));
    }

    #[test]
    fn diamonds_and_ranges() {
        let mut s = MapSheet::default();
        s.set("A1", "2");
        s.set("B1", "=A1*2");
        s.set("C1", "=A1*3");
        s.set("D1", "=B1+C1");
        s.set("E5", "=SUM(A:D)");
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "D1"), Value::Number(10.0));
        assert_eq!(val(&e, "E5"), Value::Number(22.0));
        edit(&mut e, &mut s, "A1", "1");
        assert_eq!(val(&e, "E5"), Value::Number(11.0));
        // A new cell inside a whole-column range is picked up.
        edit(&mut e, &mut s, "A9", "100");
        assert_eq!(val(&e, "E5"), Value::Number(111.0));
    }

    #[test]
    fn parse_errors_show_and_budget_resumes() {
        let mut s = MapSheet::default();
        s.set("A1", "=SUM(");
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "A1"), Value::Error(ErrorKind::Parse));
        assert!(e.parse_error(0, 0).is_some());
        // An expired deadline stops early; calling again finishes.
        for r in 1..=1000 {
            s.set(&format!("B{r}"), "=1+1");
        }
        e.rebuild(&s);
        assert!(!e.recalc(&s, Some(Instant::now())));
        assert!(e.busy());
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "B1000"), Value::Number(2.0));
    }

    #[test]
    fn scheme_calls_queue_memoize_and_deliver() {
        let mut s = MapSheet::default();
        s.set("A1", "3");
        s.set("B1", "=DOUBLE(A1)");
        s.set("B2", "=DOUBLE(A1)+1");
        s.set("C1", "=B1*10");
        let mut e = Engine::new();
        e.set_externals(["DOUBLE".to_string()].into_iter().collect());
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "B1"), Value::Error(ErrorKind::Calc));
        assert_eq!(val(&e, "C1"), Value::Error(ErrorKind::Calc));
        let reqs = e.take_requests();
        assert_eq!(reqs.len(), 1, "identical calls are merged");
        e.deliver(reqs[0].clone(), Value::Number(6.0));
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "B1"), Value::Number(6.0));
        assert_eq!(val(&e, "B2"), Value::Number(7.0));
        assert_eq!(val(&e, "C1"), Value::Number(60.0));
        // A changed argument makes a new call.
        edit(&mut e, &mut s, "A1", "4");
        assert_eq!(e.take_requests().len(), 1);
    }

    #[test]
    fn marker_helpers() {
        assert!(is_formula(&store_formula("=1")));
        assert!(!is_formula("=1"), "a loaded '=…' is text");
        assert_eq!(display_text(&store_formula("=A1")), "=A1");
        assert_eq!(display_text("plain"), "plain");
    }

    // ---- audit probes ----
    #[test]
    fn redefining_a_scheme_function_recomputes() {
        let mut s = MapSheet::default();
        s.set("A1", "3");
        s.set("B1", "=DOUBLE(A1)");
        let mut e = Engine::new();
        let names: HashSet<String> = ["DOUBLE".to_string()].into_iter().collect();
        e.set_externals(names.clone());
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        let reqs = e.take_requests();
        e.deliver(reqs[0].clone(), Value::Number(6.0));
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "B1"), Value::Number(6.0));
        // The editor's grid_register_function on a redefinition of DOUBLE:
        e.functions_redefined(names.clone());
        assert!(e.recalc(&s, None));
        assert_eq!(
            e.take_requests().len(),
            1,
            "redefinition must re-run the call"
        );
    }

    #[test]
    fn cross_sheet_ranges_intersect_in_arithmetic() {
        let mut s = MapSheet::default();
        s.others.insert(
            "costs".into(),
            SheetValues::from_cells([
                (0, 0, Value::Number(1.0)),
                (1, 0, Value::Number(2.0)),
                (2, 0, Value::Number(3.0)),
            ]),
        );
        // `@`: one value, as pre-dynamic-array Excel read every formula.
        s.set("B2", "=@Costs!A1:A3");
        s.set("C2", "=@Costs!A1:A3*10");
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "B2"), Value::Number(2.0));
        assert_eq!(val(&e, "C2"), Value::Number(20.0));
    }

    #[test]
    fn whole_row_and_other_dependencies() {
        let mut s = MapSheet::default();
        s.set("A5", "=SUM(2:2)");
        s.set("B5", "=SUM(A1:C3)");
        s.set("C5", "=COUNTIF(A:A,\">1\")");
        s.set("D5", "=VLOOKUP(\"k\",F1:G3,2,FALSE)");
        s.set("F2", "k");
        s.set("G2", "=1+1");
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "D5"), Value::Number(2.0));
        edit(&mut e, &mut s, "C2", "7");
        assert_eq!(val(&e, "A5"), Value::Number(9.0));
        assert_eq!(val(&e, "B5"), Value::Number(7.0));
        edit(&mut e, &mut s, "A9", "4");
        assert_eq!(val(&e, "C5"), Value::Number(2.0));
        edit(&mut e, &mut s, "G2", "=5+5");
        assert_eq!(val(&e, "D5"), Value::Number(10.0));
        // A cycle through a range.
        edit(&mut e, &mut s, "B1", "=SUM(A5:B5)");
        assert_eq!(val(&e, "B1"), Value::Error(ErrorKind::Circ));
        edit(&mut e, &mut s, "B1", "1");
        assert_eq!(val(&e, "B5"), Value::Number(8.0));
        assert_eq!(val(&e, "A5"), Value::Number(17.0));
    }

    #[test]
    fn volatile_and_lookup_chains() {
        let mut s = MapSheet::default();
        s.set("A1", "1");
        s.set("B1", "=A1*2");
        s.set("C1", "=MATCH(2,B1:B1,0)");
        s.set("D1", "=INDEX(B1:B1,1)+NOW()*0");
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "C1"), Value::Number(1.0));
        edit(&mut e, &mut s, "A1", "3");
        assert_eq!(val(&e, "D1"), Value::Number(6.0));
        assert_eq!(val(&e, "C1"), Value::Error(ErrorKind::NA));
    }

    #[test]
    fn new_formula_during_sliced_recalc_is_no_cycle() {
        let mut s = MapSheet::default();
        s.set("A1", "1");
        for r in 2..=300 {
            s.set(&format!("A{r}"), &format!("=A{}+1", r - 1));
        }
        let mut e = Engine::new();
        e.rebuild(&s);
        // One slice runs out of time mid-chain.
        assert!(!e.recalc(&s, Some(Instant::now())));
        // The user enters a formula reading the end of the chain.
        let pos = s.set("B1", "=A300+1");
        e.cells_changed(&s, &[pos]);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "A300"), Value::Number(300.0));
        assert_eq!(val(&e, "B1"), Value::Number(301.0));
    }

    #[test]
    fn edit_during_sliced_recalc_is_no_cycle() {
        let mut s = MapSheet::default();
        s.set("A1", "1");
        for r in 2..=300 {
            s.set(&format!("A{r}"), &format!("=A{}+1", r - 1));
        }
        s.set("B1", "5");
        s.set("C1", "=B1+A300");
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(!e.recalc(&s, Some(Instant::now())));
        edit(&mut e, &mut s, "B1", "6");
        assert_eq!(val(&e, "C1"), Value::Number(306.0));
    }

    /// What cell `name` shows: a formula's result, or the value spilled
    /// into it.
    fn at(e: &Engine, name: &str) -> Value {
        let (r, c) = crate::grid::view::parse_cell_name(name).unwrap();
        e.result(r, c)
            .or_else(|| e.spilled_value(r, c))
            .cloned()
            .unwrap_or(Value::Empty)
    }

    fn n(x: f64) -> Value {
        Value::Number(x)
    }

    fn sheet(cells: &[(&str, &str)]) -> (Engine, MapSheet) {
        let mut s = MapSheet::default();
        for (name, text) in cells {
            s.set(name, text);
        }
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        (e, s)
    }

    #[test]
    fn arrays_spill_and_are_read_like_cells() {
        let (mut e, mut s) = sheet(&[
            ("A1", "=SEQUENCE(3)"),
            ("B1", "=SUM(A1:A5)"),
            ("B2", "=A3*10"),
            ("C1", "=A1:A3*2"),
            ("D1", "=SORT({3,1,2},,,TRUE)"),
        ]);
        assert_eq!(
            [at(&e, "A1"), at(&e, "A2"), at(&e, "A3"), at(&e, "A4")],
            [n(1.0), n(2.0), n(3.0), Value::Empty]
        );
        assert_eq!(e.spill_range(0, 0), Some((0, 0, 2, 0)));
        assert_eq!(e.spilled_from(2, 0), Some((0, 0)));
        assert_eq!(e.spilled_from(0, 0), None, "the formula's own cell");
        assert_eq!(e.spilled_shown(1, 0), Some("2"));
        assert_eq!(at(&e, "B1"), n(6.0));
        assert_eq!(at(&e, "B2"), n(30.0));
        // A range in arithmetic spills too; so does a row.
        assert_eq!([at(&e, "C2"), at(&e, "C3")], [n(4.0), n(6.0)]);
        assert_eq!(
            [at(&e, "D1"), at(&e, "E1"), at(&e, "F1")],
            [n(1.0), n(2.0), n(3.0)]
        );
        assert_eq!(e.spill_extent(), (3, 6));
        // Editing an input reshapes nothing but the values.
        edit(&mut e, &mut s, "A1", "=SEQUENCE(3,1,10)");
        assert_eq!(at(&e, "B1"), n(33.0));
        assert_eq!(at(&e, "B2"), n(120.0));
        assert_eq!(at(&e, "C3"), n(24.0));
    }

    #[test]
    fn blocked_spills_show_spill_and_recover() {
        let (mut e, mut s) = sheet(&[("A1", "=SEQUENCE(3)"), ("B1", "=A3"), ("B2", "=COUNT(A:A)")]);
        assert_eq!(at(&e, "B1"), n(3.0));
        // Typing into the spill range blocks it.
        edit(&mut e, &mut s, "A2", "x");
        assert_eq!(at(&e, "A1"), Value::Error(ErrorKind::Spill));
        assert_eq!(e.spill_range(0, 0), None);
        assert_eq!(at(&e, "A3"), Value::Empty);
        assert_eq!(
            at(&e, "B1"),
            n(0.0),
            "the cell it spilled into is empty again"
        );
        assert_eq!(at(&e, "B2"), n(0.0));
        // Clearing the blocker re-spills, and the readers follow.
        edit(&mut e, &mut s, "A2", "");
        assert_eq!(at(&e, "A1"), n(1.0));
        assert_eq!(at(&e, "B1"), n(3.0));
        assert_eq!(at(&e, "B2"), n(3.0));
        // A formula blocks it too, and so does another formula's spill.
        edit(&mut e, &mut s, "A3", "=1");
        assert_eq!(at(&e, "A1"), Value::Error(ErrorKind::Spill));
        edit(&mut e, &mut s, "A3", "");
        edit(&mut e, &mut s, "C2", "=SEQUENCE(1,3,7)");
        edit(&mut e, &mut s, "C1", "=SEQUENCE(2)");
        assert_eq!(at(&e, "C1"), Value::Error(ErrorKind::Spill));
        assert_eq!(at(&e, "D2"), n(8.0));
        // The other spill going away frees the range.
        edit(&mut e, &mut s, "C2", "");
        assert_eq!([at(&e, "C1"), at(&e, "C2")], [n(1.0), n(2.0)]);
        // Off the sheet's edge it can never spill.
        edit(&mut e, &mut s, "XFD1", "=SEQUENCE(1,2)");
        assert_eq!(at(&e, "XFD1"), Value::Error(ErrorKind::Spill));
    }

    #[test]
    fn spill_range_references_follow_resizes() {
        let (mut e, mut s) = sheet(&[
            ("A1", "3"),
            ("B1", "=SEQUENCE(A1)"),
            ("C1", "=SUM(B1#)"),
            ("C2", "=ROWS(B1#)"),
            ("C3", "=B3"),
            ("C4", "=B5"),
            ("D1", "=B1#*10"),
            ("C5", "=A1#"),
        ]);
        assert_eq!([at(&e, "C1"), at(&e, "C2")], [n(6.0), n(3.0)]);
        assert_eq!([at(&e, "D1"), at(&e, "D3")], [n(10.0), n(30.0)]);
        assert_eq!(
            at(&e, "C5"),
            Value::Error(ErrorKind::Ref),
            "A1 holds no formula"
        );
        // Growing: the new cells' readers recalculate.
        edit(&mut e, &mut s, "A1", "5");
        assert_eq!([at(&e, "C1"), at(&e, "C2")], [n(15.0), n(5.0)]);
        assert_eq!(at(&e, "C4"), n(5.0));
        assert_eq!(at(&e, "D5"), n(50.0));
        // Shrinking: so do the cells it left.
        edit(&mut e, &mut s, "A1", "2");
        assert_eq!([at(&e, "C1"), at(&e, "C2")], [n(3.0), n(2.0)]);
        assert_eq!([at(&e, "C3"), at(&e, "C4")], [n(0.0), n(0.0)]);
        assert_eq!(at(&e, "D3"), Value::Empty);
        // A blocked spill's reference is its error.
        edit(&mut e, &mut s, "B2", "x");
        assert_eq!(at(&e, "C1"), Value::Error(ErrorKind::Spill));
        // One value: the reference is the one cell.
        edit(&mut e, &mut s, "A1", "1");
        assert_eq!([at(&e, "C1"), at(&e, "C2")], [n(1.0), n(1.0)]);
    }

    #[test]
    fn spills_feed_whole_column_reads_and_chains() {
        let (mut e, mut s) = sheet(&[
            ("A1", "=SEQUENCE(1000)"),
            ("B1", "=SUM(A:A)"),
            ("C1", "=SORT(A1#,,-1)"),
            ("D1", "=C1+C1000"),
            ("E1", "=MATCH(500,A:A,0)"),
        ]);
        assert_eq!(at(&e, "B1"), n(500_500.0));
        assert_eq!(at(&e, "C1"), n(1000.0));
        assert_eq!(at(&e, "D1"), n(1001.0));
        assert_eq!(at(&e, "E1"), n(500.0));
        edit(&mut e, &mut s, "A1", "=SEQUENCE(10)");
        assert_eq!(at(&e, "B1"), n(55.0));
        assert_eq!(at(&e, "D1"), n(10.0), "C1000 is empty now");
        assert_eq!(at(&e, "E1"), Value::Error(ErrorKind::NA));
        assert_eq!(e.spill_extent(), (10, 3));
    }

    #[test]
    fn a_spill_over_its_own_inputs_is_a_cycle() {
        // It reads the cells it spills into: never settles.
        let (e, _) = sheet(&[("A1", "=SEQUENCE(COUNT(A2:A5)+2)")]);
        assert_eq!(at(&e, "A1"), Value::Error(ErrorKind::Circ));
        let (e, _) = sheet(&[("B1", "=SORT(B2:B4)")]);
        assert_eq!(at(&e, "B1"), Value::Error(ErrorKind::Circ));
    }

    #[test]
    fn implicit_intersection_keeps_one_value() {
        let (e, _) = sheet(&[
            ("A1", "1"),
            ("A2", "2"),
            ("A3", "3"),
            ("B2", "=@A1:A3*10"),
            ("C2", "=A1:A3*10"),
        ]);
        assert_eq!(at(&e, "B2"), n(20.0));
        assert_eq!(e.spill_range(1, 1), None);
        assert_eq!([at(&e, "C2"), at(&e, "C4")], [n(10.0), n(30.0)]);
    }

    #[test]
    fn regression_if_range_condition_untaken_branch_is_not_a_cycle() {
        let mut s = MapSheet::default();
        s.set("A1", "1");
        s.set("A2", "2");
        s.set("A3", "3");
        s.set("C2", "=IF(A1:A3>0,1,D2)");
        s.set("D2", "=C2+1");
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        assert_eq!(val(&e, "C2"), Value::Number(1.0));
        assert_eq!(val(&e, "D2"), Value::Number(2.0));
    }

    #[test]
    fn regression_ifs_untaken_condition_is_not_a_cycle() {
        let mut s = MapSheet::default();
        s.set("A1", "=IFS(TRUE,1,B1>0,2)");
        s.set("B1", "=A1+1");
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        // Same shape with IF, which stays lazy:
        s.set("A2", "=IF(TRUE,1,B2)");
        s.set("B2", "=A2+1");
        let mut e2 = Engine::new();
        e2.rebuild(&s);
        assert!(e2.recalc(&s, None));
        assert_eq!(val(&e2, "A2"), Value::Number(1.0));
        assert_eq!(val(&e, "A1"), Value::Number(1.0));
        assert_eq!(val(&e, "B1"), Value::Number(2.0));
    }
}

#[cfg(test)]
mod lookup_tests {
    use super::*;

    struct Big;
    impl Source for Big {
        fn text(&self, row: usize, col: usize) -> &str {
            // Column A: keys "k0".."k49999"; column C: VLOOKUPs.
            match col {
                0 => Box::leak(format!("k{row}").into_boxed_str()),
                _ => "",
            }
        }
        fn extent(&self) -> (usize, usize) {
            (50_000, 3)
        }
        fn for_each_in_column(
            &self,
            col: usize,
            rows: std::ops::Range<usize>,
            f: &mut dyn FnMut(usize, &str),
        ) {
            for r in rows {
                f(r, self.text(r, col));
            }
        }
    }

    #[test]
    fn exact_lookups_share_one_index() {
        // 2,000 MATCHes over 50,000 rows: with the cached index this is
        // instant; a linear scan per formula would take ~10^8 steps.
        let src = Big;
        let mut e = Engine::new();
        for r in 0..2000 {
            e.register(
                r,
                2,
                &store_formula(&format!("=MATCH(\"k{}\",A:A,0)", r * 20)),
            );
        }
        let t = Instant::now();
        assert!(e.recalc(&src, None));
        assert_eq!(e.result(5, 2), Some(&Value::Number(101.0)));
        assert!(t.elapsed().as_secs_f64() < 5.0, "took {:?}", t.elapsed());
        assert_eq!(e.lookups.len(), 1);
    }
}

#[cfg(test)]
mod perf {
    use super::*;

    /// A procedural sheet: column A holds numbers 1..=9 cycling (no
    /// allocation per read); formula cells come from `formulas`.
    struct Sheet {
        rows: usize,
        cols: usize,
        formulas: HashMap<(usize, usize), String>,
    }

    const DIGITS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

    impl Source for Sheet {
        fn text(&self, row: usize, col: usize) -> &str {
            if let Some(f) = self.formulas.get(&(row, col)) {
                return f;
            }
            if col == 0 && row < self.rows {
                DIGITS[row % 9]
            } else {
                ""
            }
        }
        fn extent(&self) -> (usize, usize) {
            (self.rows, self.cols)
        }
        fn for_each_in_column(
            &self,
            col: usize,
            rows: std::ops::Range<usize>,
            f: &mut dyn FnMut(usize, &str),
        ) {
            for r in rows {
                f(r, self.text(r, col));
            }
        }
    }

    fn ms(t: Instant) -> f64 {
        t.elapsed().as_secs_f64() * 1000.0
    }

    /// The plan's targets; run with `cargo test perf -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn formula_perf_targets() {
        // 1. Full recalculation of 100k simple formulas (target < 250 ms).
        let mut s = Sheet {
            rows: 100_000,
            cols: 2,
            formulas: HashMap::new(),
        };
        for r in 0..100_000 {
            s.formulas
                .insert((r, 1), store_formula(&format!("=A{}*2", r + 1)));
        }
        let mut e = Engine::new();
        let t = Instant::now();
        e.rebuild(&s);
        let index_ms = ms(t);
        let t = Instant::now();
        assert!(e.recalc(&s, None));
        println!(
            "100k formulas: index {index_ms:.0} ms, full recalc {:.0} ms",
            ms(t)
        );

        // 2. =SUM(A:A) over 1M rows (target < 20 ms).
        let mut s = Sheet {
            rows: 1_000_000,
            cols: 2,
            formulas: HashMap::new(),
        };
        s.formulas.insert((0, 1), store_formula("=SUM(A:A)"));
        let mut e = Engine::new();
        e.rebuild(&s);
        let t = Instant::now();
        assert!(e.recalc(&s, None));
        println!("SUM(A:A) over 1M rows: {:.1} ms", ms(t));
        assert_eq!(e.result(0, 1), Some(&Value::Number(4_999_996.0)));

        // 3. One edit feeding 10k dependents (target < 16 ms).
        let mut s = Sheet {
            rows: 10_001,
            cols: 2,
            formulas: HashMap::new(),
        };
        for r in 1..=10_000 {
            s.formulas.insert((r, 1), store_formula("=$A$1*2+1"));
        }
        let mut e = Engine::new();
        e.rebuild(&s);
        assert!(e.recalc(&s, None));
        let t = Instant::now();
        e.cells_changed(&s, &[(0, 0)]);
        assert!(e.recalc(&s, None));
        println!("edit with 10k dependents: {:.1} ms", ms(t));
    }
}
