//! Formula evaluation context (`EngineCtx`) and `ExternalCall` hashing.

use std::sync::Arc;

use super::*;
use crate::formula::func::lookup::LookupIndex;
use crate::formula::func::{Array, Ctx, RangeRef};
use crate::formula::value::{ErrorKind, Value};

/// What evaluating one formula found.
pub(super) struct Evaluation {
    pub(super) value: Value,
    /// The whole result when it's an array (`value` is its first element).
    pub(super) array: Option<Array>,
    /// Inputs it read that were still dirty.
    pub(super) pending: Vec<Fid>,
    /// It read itself (the value is then `#CIRC!`).
    pub(super) circular: bool,
    /// It called a Scheme function that isn't done.
    pub(super) called: bool,
}

impl Evaluation {
    /// A value found without reading anything.
    pub(super) fn of(value: Value) -> Evaluation {
        Evaluation {
            value,
            array: None,
            pending: Vec::new(),
            circular: false,
            called: false,
        }
    }
}

/// The [`Ctx`] a formula evaluates in.
pub(super) struct EngineCtx<'a> {
    pub(super) engine: &'a mut Engine,
    pub(super) src: &'a dyn Source,
    pub(super) here: (usize, usize),
    pub(super) pending: RefCell<Vec<Fid>>,
    pub(super) circular: Cell<bool>,
    pub(super) called: bool,
    pub(super) now: f64,
}

impl EngineCtx<'_> {
    fn local(&self, sheet: Option<&str>) -> bool {
        sheet.is_none_or(|s| s.eq_ignore_ascii_case(self.src.sheet_name()))
    }

    /// Read a formula slot: evaluate `on_clean` if Clean, record a cycle if
    /// Evaluating, or enqueue `fid` as pending if Dirty/Waiting.
    fn read_slot<T>(
        &self,
        fid: Fid,
        missing: ErrorKind,
        on_clean: impl FnOnce(&Slot) -> Result<T, ErrorKind>,
    ) -> Result<T, ErrorKind> {
        let Some(slot) = self.engine.slot(fid) else {
            return Err(missing);
        };
        match slot.state {
            State::Clean => on_clean(slot),
            State::Evaluating => {
                self.circular.set(true);
                Err(ErrorKind::Circ)
            }
            State::Dirty | State::Waiting => {
                self.pending.borrow_mut().push(fid);
                Err(ErrorKind::Calc)
            }
        }
    }

    /// A cell's value; a formula cell gives its result if computed, and an
    /// empty cell what's spilled into it.
    fn value_of(&self, row: usize, col: usize, text: &str) -> Value {
        if !is_formula(text) {
            if text.is_empty()
                && self.engine.has_spills()
                && let Some(fid) = self.engine.spill_owner(row, col)
            {
                return self.spilled(fid, row, col);
            }
            return Value::from_cell_text(text);
        }
        let Some(&fid) = self.engine.by_pos.get(&(row, col)) else {
            return Value::Error(ErrorKind::Calc);
        };
        self.read_slot(fid, ErrorKind::Calc, |slot| Ok(slot.result.clone()))
            .unwrap_or_else(Value::Error)
    }

    /// The value formula `fid` spills into `(row, col)`, once computed.
    fn spilled(&self, fid: Fid, row: usize, col: usize) -> Value {
        if self.engine.slot(fid).is_none() {
            return Value::Empty;
        }
        self.read_slot(fid, ErrorKind::Calc, |slot| {
            Ok(slot.spill.as_ref().map_or(Value::Empty, |sp| {
                sp.values[sp.index(slot.pos, row, col)].clone()
            }))
        })
        .unwrap_or_else(Value::Error)
    }

    /// The spills covering any of `range`'s cells: `(fid, rect)`.
    fn spills_in(&self, range: &RangeRef) -> Vec<(Fid, Rect)> {
        let mut out: Vec<(Fid, Rect)> = Vec::new();
        if !self.engine.has_spills() {
            return out;
        }
        let mut visit = |v: &Vec<(usize, usize, Fid)>| {
            for &(r0, r1, fid) in v {
                if r0 <= range.r1
                    && range.r0 <= r1
                    && !out.iter().any(|e| e.0 == fid)
                    && let Some(rect) = self.engine.spill_rect(fid)
                {
                    out.push((fid, rect));
                }
            }
        };
        if range.c1.saturating_sub(range.c0) < self.engine.spill_cols.len() {
            for c in range.c0..=range.c1 {
                if let Some(v) = self.engine.spill_cols.get(&c) {
                    visit(v);
                }
            }
        } else {
            for (c, v) in &self.engine.spill_cols {
                if (range.c0..=range.c1).contains(c) {
                    visit(v);
                }
            }
        }
        out
    }
}

impl Ctx for EngineCtx<'_> {
    fn cell(&self, sheet: Option<&str>, row: usize, col: usize) -> Value {
        if !self.local(sheet) {
            return sheet
                .and_then(|s| self.src.other_sheet(s))
                .map_or(Value::Error(ErrorKind::Ref), |o| o.get(row, col));
        }
        let text = self.src.text(row, col);
        self.value_of(row, col, text)
    }

    fn extent(&self, sheet: Option<&str>) -> Option<(usize, usize)> {
        if self.local(sheet) {
            // Spilled values extend the used area.
            let (rows, cols) = self.src.extent();
            let (sr, sc) = self.engine.spill_extent;
            return Some((rows.max(sr), cols.max(sc)));
        }
        sheet
            .and_then(|s| self.src.other_sheet(s))
            .map(SheetValues::extent)
    }

    fn for_each(&self, range: &RangeRef, f: &mut dyn FnMut(usize, usize, Value)) {
        if !self.local(range.sheet.as_deref()) {
            let Some(o) = range.sheet.as_deref().and_then(|s| self.src.other_sheet(s)) else {
                return;
            };
            // Like a local range: open ends stop at the data, a closed range
            // past it reads empty cells.
            let (rows, cols) = o.extent();
            let row_end = if range.r1 == usize::MAX {
                rows
            } else {
                range.r1 + 1
            };
            let col_end = if range.c1 == usize::MAX {
                cols
            } else {
                range.c1 + 1
            };
            for row in range.r0..row_end {
                for col in range.c0..col_end {
                    f(row, col, o.get(row, col));
                }
            }
            return;
        }
        let (rows, _) = self.src.extent();
        let spills = self.spills_in(range);
        let bottom = spills.iter().map(|s| s.1.2 + 1).max().unwrap_or(0);
        // Stored (and spilled) rows end at the data; anything past it in the
        // range is empty and never allocated.
        let row_end = range
            .r1
            .saturating_add(1)
            .min(rows.max(bottom))
            .max(range.r0);
        let tail = (range.r1 != usize::MAX).then(|| row_end..range.r1 + 1);
        if range.c0 == range.c1 && spills.is_empty() {
            let col = range.c0;
            self.src
                .for_each_in_column(col, range.r0..row_end, &mut |row, text| {
                    f(row, col, self.value_of(row, col, text));
                });
            for row in tail.into_iter().flatten() {
                f(row, col, Value::Empty);
            }
            return;
        }
        // Gather stored rows column-by-column into a row-major grid, overlay
        // any spills onto empty cells, then emit row-major plus any empty tail.
        let width = range.cols();
        let height = row_end - range.r0;
        if crate::formula::func::dense_cells(width, height).is_ok() {
            let mut grid = vec![Value::Empty; width * height];
            for (i, col) in (range.c0..=range.c1).enumerate() {
                self.src
                    .for_each_in_column(col, range.r0..row_end, &mut |row, text| {
                        grid[(row - range.r0) * width + i] = self.value_of(row, col, text);
                    });
            }
            for &(fid, (r0, c0, r1, c1)) in &spills {
                let at = (r0, c0);
                for r in r0.max(range.r0)..=r1.min(row_end - 1) {
                    for c in c0.max(range.c0)..=c1.min(range.c1) {
                        if (r, c) != at && self.src.text(r, c).is_empty() {
                            grid[(r - range.r0) * width + (c - range.c0)] = self.spilled(fid, r, c);
                        }
                    }
                }
            }
            for (k, v) in grid.into_iter().enumerate() {
                f(range.r0 + k / width, range.c0 + k % width, v);
            }
        } else {
            for row in range.r0..row_end {
                for col in range.c0..=range.c1 {
                    let text = self.src.text(row, col);
                    f(row, col, self.value_of(row, col, text));
                }
            }
        }
        for row in tail.into_iter().flatten() {
            for col in range.c0..=range.c1 {
                f(row, col, Value::Empty);
            }
        }
    }

    fn here(&self) -> (usize, usize) {
        self.here
    }

    fn now(&self) -> f64 {
        self.now
    }

    fn random(&mut self) -> f64 {
        self.engine.next_random()
    }

    fn lookup_index(&mut self, range: &RangeRef) -> Option<Arc<LookupIndex>> {
        if let Some(ix) = self.engine.lookups.get(range) {
            return Some(ix.clone());
        }
        let before = self.pending.borrow().len();
        let ix = Arc::new(LookupIndex::build(&*self, range));
        // Built over results still being computed: use it now, don't keep it.
        if self.pending.borrow().len() == before {
            self.engine.lookups.insert(range.clone(), ix.clone());
        }
        Some(ix)
    }

    fn spill_range(
        &mut self,
        sheet: Option<&str>,
        row: usize,
        col: usize,
    ) -> Result<RangeRef, ErrorKind> {
        // Other sheets keep values only, no formulas to spill.
        if !self.local(sheet) || !is_formula(self.src.text(row, col)) {
            return Err(ErrorKind::Ref);
        }
        let fid = *self.engine.by_pos.get(&(row, col)).ok_or(ErrorKind::Calc)?;
        let (r1, c1) = self.read_slot(fid, ErrorKind::Calc, |slot| {
            match (&slot.spill, &slot.result) {
                (Some(sp), _) => Ok((row + sp.rows - 1, col + sp.cols - 1)),
                (None, Value::Error(e)) => Err(*e),
                (None, _) => Ok((row, col)),
            }
        })?;
        Ok(RangeRef {
            sheet: None,
            r0: row,
            c0: col,
            r1,
            c1,
        })
    }

    fn call_external(&mut self, name: &str, args: &[Arg]) -> Option<Value> {
        if !self.engine.externals.contains(name) {
            return None;
        }
        let mut flat = Vec::with_capacity(args.len());
        for a in args {
            flat.push(match a {
                Arg::Value(v) => ExternalArg::Value(v.clone()),
                Arg::Omitted => ExternalArg::Value(Value::Empty),
                Arg::Array(arr) => ExternalArg::Rows(
                    arr.data
                        .chunks(arr.cols.max(1))
                        .map(<[Value]>::to_vec)
                        .collect(),
                ),
                // One cell arrives as its value; a real range as rows.
                Arg::Range(r) if r.is_cell() => {
                    ExternalArg::Value(self.cell(r.sheet.as_deref(), r.r0, r.c0))
                }
                Arg::Range(r) => {
                    let Some(r) = self.clamp(r) else {
                        return Some(Value::Error(ErrorKind::Ref));
                    };
                    if crate::formula::func::dense_cells(r.rows(), r.cols()).is_err() {
                        return Some(Value::Error(ErrorKind::Num));
                    }
                    let mut rows = vec![vec![Value::Empty; r.cols()]; r.rows()];
                    self.for_each(&r, &mut |row, col, v| rows[row - r.r0][col - r.c0] = v);
                    ExternalArg::Rows(rows)
                }
            });
        }
        // Inputs still being computed: wait for them before calling.
        if !self.pending.borrow().is_empty() {
            return Some(Value::Error(ErrorKind::Calc));
        }
        let call = ExternalCall {
            name: name.to_string(),
            args: flat,
        };
        match self.engine.calls.get(&call) {
            Some(CallState::Done(v)) => Some(v.clone()),
            Some(_) => {
                self.called = true;
                Some(Value::Error(ErrorKind::Calc))
            }
            None => {
                self.engine.calls.insert(call.clone(), CallState::Queued);
                self.engine.requests.push(call);
                self.called = true;
                Some(Value::Error(ErrorKind::Calc))
            }
        }
    }
}

impl std::hash::Hash for ExternalCall {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.name.hash(h);
        fn hv<H: std::hash::Hasher>(v: &Value, h: &mut H) {
            match v {
                Value::Number(n) => (0u8, n.to_bits()).hash(h),
                Value::Text(s) => (1u8, &**s).hash(h),
                Value::Bool(b) => (2u8, *b).hash(h),
                Value::Error(e) => (3u8, *e).hash(h),
                Value::Empty => 4u8.hash(h),
            }
        }
        for a in &self.args {
            match a {
                ExternalArg::Value(v) => hv(v, h),
                ExternalArg::Rows(rows) => rows.iter().flatten().for_each(|v| hv(v, h)),
            }
        }
    }
}

impl Eq for ExternalCall {}
