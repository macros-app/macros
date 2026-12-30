use std::collections::HashSet;

use crate::frontend::datum::{Datum, DatumKind, SyntaxSymbol};
use crate::frontend::{SchemeError, SchemeResult, SourceSpan};

use super::expander::MacroExpander;

impl MacroExpander {
    pub fn expand_match(&mut self, args: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if args.len() < 2 {
            return Err(SchemeError::macro_err(
                "match expects a target expression and at least one clause",
                span.clone(),
            ));
        }
        let target_expr = &args[0];
        let clauses = &args[1..];
        let target_var = self.gensym("match_val");
        let body = self.build_match_clauses(clauses, &target_var, span)?;
        Ok(Datum::list(
            vec![
                Datum::symbol("let", span.clone()),
                Datum::list(
                    vec![Datum::list(
                        vec![target_var, target_expr.clone()],
                        span.clone(),
                    )],
                    span.clone(),
                ),
                body,
            ],
            span.clone(),
        ))
    }

    fn build_match_clauses(
        &mut self,
        clauses: &[Datum],
        target_var: &Datum,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        // Validate clause shapes left-to-right before folding in reverse so error reporting
        // remains deterministic and we avoid deep recursion on match forms with many clauses.
        let mut parsed_clauses = Vec::with_capacity(clauses.len());
        for clause in clauses {
            let DatumKind::List(parts) = &clause.kind else {
                return Err(SchemeError::macro_err(
                    "Malformed match clause",
                    clause.span.clone(),
                ));
            };
            if parts.len() < 2 {
                return Err(SchemeError::macro_err(
                    "Malformed match clause",
                    clause.span.clone(),
                ));
            }
            let pat = &parts[0];
            let (guard_expr, body_exprs) =
                if parts.len() >= 4 && parts[1].keyword_name() == Some("when") {
                    (Some(&parts[2]), &parts[3..])
                } else {
                    (None, &parts[1..])
                };
            parsed_clauses.push((clause, pat, guard_expr, body_exprs));
        }

        let mut rest_expr = Datum::list(
            vec![
                Datum::symbol("error", span.clone()),
                Datum::new(
                    DatumKind::String("match: no matching clause".to_string()),
                    span.clone(),
                ),
                target_var.clone(),
            ],
            span.clone(),
        );

        for (clause, pat, guard_expr, body_exprs) in parsed_clauses.into_iter().rev() {
            self.charge_expand_steps(1, &clause.span)?;
            let mut success_items = vec![Datum::symbol("begin", clause.span.clone())];
            success_items.extend_from_slice(body_exprs);
            let success_body = Datum::list(success_items, clause.span.clone());

            let needs_fail_thunk =
                guard_expr.is_some() || Self::pattern_has_multiple_fail_sites(pat);
            if !needs_fail_thunk {
                rest_expr = self.compile_match_pattern(
                    pat,
                    target_var,
                    success_body,
                    &rest_expr,
                    &clause.span,
                )?;
                continue;
            }

            let fail_sym = self.gensym("match_fail");
            let fail_call = Datum::list(vec![fail_sym.clone()], clause.span.clone());
            let guarded_success = if let Some(g) = guard_expr {
                Datum::list(
                    vec![
                        Datum::symbol("if", clause.span.clone()),
                        g.clone(),
                        success_body,
                        fail_call.clone(),
                    ],
                    clause.span.clone(),
                )
            } else {
                success_body
            };

            let compiled_pat = self.compile_match_pattern(
                pat,
                target_var,
                guarded_success,
                &fail_call,
                &clause.span,
            )?;

            rest_expr = Datum::list(
                vec![
                    Datum::symbol("let", clause.span.clone()),
                    Datum::list(
                        vec![Datum::list(
                            vec![
                                fail_sym,
                                Datum::list(
                                    vec![
                                        Datum::symbol("lambda", clause.span.clone()),
                                        Datum::list(vec![], clause.span.clone()),
                                        rest_expr,
                                    ],
                                    clause.span.clone(),
                                ),
                            ],
                            clause.span.clone(),
                        )],
                        clause.span.clone(),
                    ),
                    compiled_pat,
                ],
                clause.span.clone(),
            );
        }

        Ok(rest_expr)
    }

    fn is_synthetic_thunk_call(datum: &Datum) -> bool {
        let DatumKind::List(items) = &datum.kind else {
            return false;
        };
        let Some(head) = items.first().and_then(Datum::symbol_name) else {
            return false;
        };
        head.starts_with("__ms_")
            && items
                .iter()
                .all(|item| matches!(item.kind, DatumKind::Symbol(_)))
    }

    fn pattern_has_multiple_fail_sites(pat: &Datum) -> bool {
        fn is_irrefutable(d: &Datum) -> bool {
            matches!(d.kind, DatumKind::Symbol(_))
        }
        match &pat.kind {
            DatumKind::Bool(_)
            | DatumKind::Int(_)
            | DatumKind::BigInt(_)
            | DatumKind::Rational(_, _)
            | DatumKind::Float(_)
            | DatumKind::Char(_)
            | DatumKind::String(_)
            | DatumKind::Symbol(_) => false,
            DatumKind::List(items) => {
                let Some(head) = items.first() else {
                    return false;
                };
                match head.symbol_name() {
                    Some("quote") => false,
                    Some("cons") => {
                        items.len() == 3
                            && (!is_irrefutable(&items[1]) || !is_irrefutable(&items[2]))
                    }
                    // Non-empty `(list p1 ...)` checks both `pair?` and trailing `null?`
                    // (at least 2 fail sites even when all elements are irrefutable symbols).
                    Some("list") => items.len() > 1,
                    Some("vector") => items[1..].iter().any(|p| !is_irrefutable(p)),
                    Some("?") => items.len() == 3 && !is_irrefutable(&items[2]),
                    Some("and") | Some("or") => true,
                    _ => items[1..].iter().any(|p| !is_irrefutable(p)),
                }
            }
            _ => true,
        }
    }

    fn collect_pattern_vars(&mut self, pat: &Datum) -> SchemeResult<Vec<SyntaxSymbol>> {
        let mut vars = Vec::new();
        let mut seen = HashSet::new();
        self.collect_pattern_vars_inner(pat, &mut vars, &mut seen)?;
        Ok(vars)
    }

    fn collect_pattern_vars_inner(
        &mut self,
        pat: &Datum,
        vars: &mut Vec<SyntaxSymbol>,
        seen: &mut HashSet<SyntaxSymbol>,
    ) -> SchemeResult<()> {
        self.charge_expand_steps(1, &pat.span)?;
        self.with_expand_depth(&pat.span, |this| match &pat.kind {
            DatumKind::Bool(_)
            | DatumKind::Int(_)
            | DatumKind::BigInt(_)
            | DatumKind::Rational(_, _)
            | DatumKind::Float(_)
            | DatumKind::Char(_)
            | DatumKind::String(_) => Ok(()),
            DatumKind::Symbol(sym) => {
                if sym.name != "_" && sym.name != "else" && seen.insert(sym.clone()) {
                    vars.push(sym.clone());
                }
                Ok(())
            }
            DatumKind::List(items) => {
                let Some(head) = items.first() else {
                    return Ok(());
                };
                match head.symbol_name() {
                    Some("quote") => {
                        if items.len() != 2 {
                            return Err(SchemeError::macro_err(
                                "Malformed quote pattern",
                                pat.span.clone(),
                            ));
                        }
                        Ok(())
                    }
                    Some("cons") => {
                        if items.len() != 3 {
                            return Err(SchemeError::macro_err(
                                "cons pattern expects 2 subpatterns",
                                pat.span.clone(),
                            ));
                        }
                        this.collect_pattern_vars_inner(&items[1], vars, seen)?;
                        this.collect_pattern_vars_inner(&items[2], vars, seen)
                    }
                    Some("list") | Some("vector") | Some("and") => {
                        for sub in &items[1..] {
                            this.collect_pattern_vars_inner(sub, vars, seen)?;
                        }
                        Ok(())
                    }
                    Some("?") => {
                        if items.len() != 2 && items.len() != 3 {
                            return Err(SchemeError::macro_err(
                                "? pattern expects (? pred [subpat])",
                                pat.span.clone(),
                            ));
                        }
                        if items.len() == 3 {
                            this.collect_pattern_vars_inner(&items[2], vars, seen)?;
                        }
                        Ok(())
                    }
                    Some("or") => {
                        if items.len() <= 1 {
                            return Ok(());
                        }
                        let first_vars = this.collect_pattern_vars(&items[1])?;
                        let first_set: HashSet<SyntaxSymbol> = first_vars.iter().cloned().collect();
                        for sub in &items[2..] {
                            let arm_vars = this.collect_pattern_vars(sub)?;
                            let arm_set: HashSet<SyntaxSymbol> = arm_vars.into_iter().collect();
                            if arm_set != first_set {
                                return Err(SchemeError::macro_err(
                                    "or pattern branches must bind the same variables",
                                    pat.span.clone(),
                                ));
                            }
                        }
                        for sym in first_vars {
                            if seen.insert(sym.clone()) {
                                vars.push(sym);
                            }
                        }
                        Ok(())
                    }
                    Some(_) => {
                        for sub in &items[1..] {
                            this.collect_pattern_vars_inner(sub, vars, seen)?;
                        }
                        Ok(())
                    }
                    None => Err(SchemeError::macro_err(
                        "Unsupported pattern in match",
                        pat.span.clone(),
                    )),
                }
            }
            _ => Err(SchemeError::macro_err(
                "Unsupported pattern form in match",
                pat.span.clone(),
            )),
        })
    }

    fn compile_match_pattern(
        &mut self,
        pat: &Datum,
        target: &Datum,
        on_success: Datum,
        on_fail: &Datum,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        self.charge_expand_steps(1, &pat.span)?;
        self.with_expand_depth(&pat.span, |this| match &pat.kind {
            DatumKind::Bool(_)
            | DatumKind::Int(_)
            | DatumKind::BigInt(_)
            | DatumKind::Rational(_, _)
            | DatumKind::Float(_)
            | DatumKind::Char(_)
            | DatumKind::String(_) => Ok(Datum::list(
                vec![
                    Datum::symbol("if", span.clone()),
                    Datum::list(
                        vec![
                            Datum::symbol("equal?", span.clone()),
                            target.clone(),
                            pat.clone(),
                        ],
                        span.clone(),
                    ),
                    on_success,
                    on_fail.clone(),
                ],
                span.clone(),
            )),
            DatumKind::Symbol(sym) => {
                if sym.name == "_" || sym.name == "else" {
                    return Ok(on_success);
                }
                Ok(Datum::list(
                    vec![
                        Datum::symbol("let", span.clone()),
                        Datum::list(
                            vec![Datum::list(vec![pat.clone(), target.clone()], span.clone())],
                            span.clone(),
                        ),
                        on_success,
                    ],
                    span.clone(),
                ))
            }
            DatumKind::List(items) => {
                let Some(head) = items.first() else {
                    return Ok(Datum::list(
                        vec![
                            Datum::symbol("if", span.clone()),
                            Datum::list(
                                vec![Datum::symbol("null?", span.clone()), target.clone()],
                                span.clone(),
                            ),
                            on_success,
                            on_fail.clone(),
                        ],
                        span.clone(),
                    ));
                };

                match head.symbol_name() {
                    Some("quote") => {
                        if items.len() != 2 {
                            return Err(SchemeError::macro_err(
                                "Malformed quote pattern",
                                pat.span.clone(),
                            ));
                        }
                        Ok(Datum::list(
                            vec![
                                Datum::symbol("if", span.clone()),
                                Datum::list(
                                    vec![
                                        Datum::symbol("equal?", span.clone()),
                                        target.clone(),
                                        pat.clone(),
                                    ],
                                    span.clone(),
                                ),
                                on_success,
                                on_fail.clone(),
                            ],
                            span.clone(),
                        ))
                    }
                    Some("cons") => {
                        if items.len() != 3 {
                            return Err(SchemeError::macro_err(
                                "cons pattern expects 2 subpatterns",
                                pat.span.clone(),
                            ));
                        }
                        let car_var = this.gensym("car");
                        let cdr_var = this.gensym("cdr");
                        let inner_cdr = this.compile_match_pattern(
                            &items[2], &cdr_var, on_success, on_fail, span,
                        )?;
                        let inner_car = this
                            .compile_match_pattern(&items[1], &car_var, inner_cdr, on_fail, span)?;
                        Ok(Datum::list(
                            vec![
                                Datum::symbol("if", span.clone()),
                                Datum::list(
                                    vec![Datum::symbol("pair?", span.clone()), target.clone()],
                                    span.clone(),
                                ),
                                Datum::list(
                                    vec![
                                        Datum::symbol("let", span.clone()),
                                        Datum::list(
                                            vec![
                                                Datum::list(
                                                    vec![
                                                        car_var,
                                                        Datum::list(
                                                            vec![
                                                                Datum::symbol("car", span.clone()),
                                                                target.clone(),
                                                            ],
                                                            span.clone(),
                                                        ),
                                                    ],
                                                    span.clone(),
                                                ),
                                                Datum::list(
                                                    vec![
                                                        cdr_var,
                                                        Datum::list(
                                                            vec![
                                                                Datum::symbol("cdr", span.clone()),
                                                                target.clone(),
                                                            ],
                                                            span.clone(),
                                                        ),
                                                    ],
                                                    span.clone(),
                                                ),
                                            ],
                                            span.clone(),
                                        ),
                                        inner_car,
                                    ],
                                    span.clone(),
                                ),
                                on_fail.clone(),
                            ],
                            span.clone(),
                        ))
                    }
                    Some("list") => {
                        let elem_pats = &items[1..];
                        if elem_pats.is_empty() {
                            return Ok(Datum::list(
                                vec![
                                    Datum::symbol("if", span.clone()),
                                    Datum::list(
                                        vec![Datum::symbol("null?", span.clone()), target.clone()],
                                        span.clone(),
                                    ),
                                    on_success,
                                    on_fail.clone(),
                                ],
                                span.clone(),
                            ));
                        }
                        // Compile flat list patterns iteratively so long `(list p1 ... pn)`
                        // patterns do not consume nested expansion depth.
                        let mut cdr_vars = Vec::with_capacity(elem_pats.len() + 1);
                        cdr_vars.push(target.clone());
                        for _ in 0..elem_pats.len() {
                            cdr_vars.push(this.gensym("cdr"));
                        }
                        let mut cont = Datum::list(
                            vec![
                                Datum::symbol("if", span.clone()),
                                Datum::list(
                                    vec![
                                        Datum::symbol("null?", span.clone()),
                                        cdr_vars[elem_pats.len()].clone(),
                                    ],
                                    span.clone(),
                                ),
                                on_success,
                                on_fail.clone(),
                            ],
                            span.clone(),
                        );
                        for (idx, elem_pat) in elem_pats.iter().enumerate().rev() {
                            this.charge_expand_steps(1, &elem_pat.span)?;
                            let cur_target = &cdr_vars[idx];
                            let next_cdr = &cdr_vars[idx + 1];
                            let car_var = this.gensym("car");
                            let inner_car = this
                                .compile_match_pattern(elem_pat, &car_var, cont, on_fail, span)?;
                            cont = Datum::list(
                                vec![
                                    Datum::symbol("if", span.clone()),
                                    Datum::list(
                                        vec![
                                            Datum::symbol("pair?", span.clone()),
                                            cur_target.clone(),
                                        ],
                                        span.clone(),
                                    ),
                                    Datum::list(
                                        vec![
                                            Datum::symbol("let", span.clone()),
                                            Datum::list(
                                                vec![
                                                    Datum::list(
                                                        vec![
                                                            car_var,
                                                            Datum::list(
                                                                vec![
                                                                    Datum::symbol(
                                                                        "car",
                                                                        span.clone(),
                                                                    ),
                                                                    cur_target.clone(),
                                                                ],
                                                                span.clone(),
                                                            ),
                                                        ],
                                                        span.clone(),
                                                    ),
                                                    Datum::list(
                                                        vec![
                                                            next_cdr.clone(),
                                                            Datum::list(
                                                                vec![
                                                                    Datum::symbol(
                                                                        "cdr",
                                                                        span.clone(),
                                                                    ),
                                                                    cur_target.clone(),
                                                                ],
                                                                span.clone(),
                                                            ),
                                                        ],
                                                        span.clone(),
                                                    ),
                                                ],
                                                span.clone(),
                                            ),
                                            inner_car,
                                        ],
                                        span.clone(),
                                    ),
                                    on_fail.clone(),
                                ],
                                span.clone(),
                            );
                        }
                        Ok(cont)
                    }
                    Some("vector") => this.compile_indexed_sequence_pattern(
                        &items[1..],
                        target,
                        "vector?",
                        "vector-length",
                        "vector-ref",
                        "vec",
                        on_success,
                        on_fail,
                        span,
                    ),
                    Some("?") => {
                        if items.len() != 2 && items.len() != 3 {
                            return Err(SchemeError::macro_err(
                                "? pattern expects (? pred [subpat])",
                                pat.span.clone(),
                            ));
                        }
                        let next_success = if items.len() == 3 {
                            this.compile_match_pattern(
                                &items[2], target, on_success, on_fail, span,
                            )?
                        } else {
                            on_success
                        };
                        Ok(Datum::list(
                            vec![
                                Datum::symbol("if", span.clone()),
                                Datum::list(vec![items[1].clone(), target.clone()], span.clone()),
                                next_success,
                                on_fail.clone(),
                            ],
                            span.clone(),
                        ))
                    }
                    Some("and") => {
                        let mut cont = on_success;
                        for sub in items[1..].iter().rev() {
                            cont = this.compile_match_pattern(sub, target, cont, on_fail, span)?;
                        }
                        Ok(cont)
                    }
                    Some("or") => {
                        let arms = &items[1..];
                        if arms.is_empty() {
                            return Ok(on_fail.clone());
                        }
                        if arms.len() == 1 {
                            return this.compile_match_pattern(
                                &arms[0], target, on_success, on_fail, span,
                            );
                        }

                        // All branches must bind the same set of variables so `on_success` can be
                        // shared through a single join continuation without exponential AST blowup.
                        let shared_vars = this.collect_pattern_vars(&arms[0])?;
                        let expected_set: HashSet<SyntaxSymbol> =
                            shared_vars.iter().cloned().collect();
                        for sub in &arms[1..] {
                            let arm_vars = this.collect_pattern_vars(sub)?;
                            let arm_set: HashSet<SyntaxSymbol> = arm_vars.into_iter().collect();
                            if arm_set != expected_set {
                                return Err(SchemeError::macro_err(
                                    "or pattern branches must bind the same variables",
                                    pat.span.clone(),
                                ));
                            }
                        }

                        let (wrap_ok, ok_call) = if Self::is_synthetic_thunk_call(&on_success) {
                            (None, on_success)
                        } else {
                            let ok_sym = this.gensym("or_ok");
                            let mut params = Vec::with_capacity(shared_vars.len());
                            let mut call_items = Vec::with_capacity(shared_vars.len() + 1);
                            call_items.push(ok_sym.clone());
                            for sym in &shared_vars {
                                let d = Datum::new(DatumKind::Symbol(sym.clone()), span.clone());
                                params.push(d.clone());
                                call_items.push(d);
                            }
                            let ok_lambda = Datum::list(
                                vec![
                                    Datum::symbol("lambda", span.clone()),
                                    Datum::list(params, span.clone()),
                                    on_success,
                                ],
                                span.clone(),
                            );
                            (
                                Some((ok_sym, ok_lambda)),
                                Datum::list(call_items, span.clone()),
                            )
                        };

                        let mut cont = on_fail.clone();
                        for sub in arms.iter().rev() {
                            this.charge_expand_steps(1 + shared_vars.len(), span)?;
                            if Self::pattern_has_multiple_fail_sites(sub)
                                && !Self::is_synthetic_thunk_call(&cont)
                            {
                                let fail_sym = this.gensym("or_fail");
                                let fail_call = Datum::list(vec![fail_sym.clone()], span.clone());
                                let compiled_sub = this.compile_match_pattern(
                                    sub,
                                    target,
                                    ok_call.clone(),
                                    &fail_call,
                                    span,
                                )?;
                                cont = Datum::list(
                                    vec![
                                        Datum::symbol("let", span.clone()),
                                        Datum::list(
                                            vec![Datum::list(
                                                vec![
                                                    fail_sym,
                                                    Datum::list(
                                                        vec![
                                                            Datum::symbol("lambda", span.clone()),
                                                            Datum::list(vec![], span.clone()),
                                                            cont,
                                                        ],
                                                        span.clone(),
                                                    ),
                                                ],
                                                span.clone(),
                                            )],
                                            span.clone(),
                                        ),
                                        compiled_sub,
                                    ],
                                    span.clone(),
                                );
                            } else {
                                cont = this.compile_match_pattern(
                                    sub,
                                    target,
                                    ok_call.clone(),
                                    &cont,
                                    span,
                                )?;
                            }
                        }

                        if let Some((ok_sym, ok_lambda)) = wrap_ok {
                            Ok(Datum::list(
                                vec![
                                    Datum::symbol("let", span.clone()),
                                    Datum::list(
                                        vec![Datum::list(vec![ok_sym, ok_lambda], span.clone())],
                                        span.clone(),
                                    ),
                                    cont,
                                ],
                                span.clone(),
                            ))
                        } else {
                            Ok(cont)
                        }
                    }
                    Some(struct_name) => {
                        let pred = format!("{struct_name}?");
                        this.compile_indexed_sequence_pattern(
                            &items[1..],
                            target,
                            &pred,
                            "%struct-arity",
                            "%struct-ref",
                            "field",
                            on_success,
                            on_fail,
                            span,
                        )
                    }
                    None => Err(SchemeError::macro_err(
                        "Unsupported pattern in match",
                        pat.span.clone(),
                    )),
                }
            }
            _ => Err(SchemeError::macro_err(
                "Unsupported pattern form in match",
                pat.span.clone(),
            )),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_indexed_sequence_pattern(
        &mut self,
        elem_pats: &[Datum],
        target: &Datum,
        predicate_name: &str,
        length_name: &str,
        ref_name: &str,
        var_prefix: &str,
        on_success: Datum,
        on_fail: &Datum,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        let mut cont = on_success;
        for (idx, elem_pat) in elem_pats.iter().enumerate().rev() {
            let v = self.gensym(var_prefix);
            let next = self.compile_match_pattern(elem_pat, &v, cont, on_fail, span)?;
            cont = Datum::list(
                vec![
                    Datum::symbol("let", span.clone()),
                    Datum::list(
                        vec![Datum::list(
                            vec![
                                v,
                                Datum::list(
                                    vec![
                                        Datum::symbol(ref_name, span.clone()),
                                        target.clone(),
                                        Datum::new(DatumKind::Int(idx as i64), span.clone()),
                                    ],
                                    span.clone(),
                                ),
                            ],
                            span.clone(),
                        )],
                        span.clone(),
                    ),
                    next,
                ],
                span.clone(),
            );
        }
        Ok(Datum::list(
            vec![
                Datum::symbol("if", span.clone()),
                Datum::list(
                    vec![
                        Datum::symbol("and", span.clone()),
                        Datum::list(
                            vec![Datum::symbol(predicate_name, span.clone()), target.clone()],
                            span.clone(),
                        ),
                        Datum::list(
                            vec![
                                Datum::symbol("=", span.clone()),
                                Datum::list(
                                    vec![Datum::symbol(length_name, span.clone()), target.clone()],
                                    span.clone(),
                                ),
                                Datum::new(DatumKind::Int(elem_pats.len() as i64), span.clone()),
                            ],
                            span.clone(),
                        ),
                    ],
                    span.clone(),
                ),
                cont,
                on_fail.clone(),
            ],
            span.clone(),
        ))
    }
}
