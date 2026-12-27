use crate::frontend::datum::{Datum, DatumKind};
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
        remaining: &[Datum],
        target_var: &Datum,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        let Some(clause) = remaining.first() else {
            return Ok(Datum::list(
                vec![
                    Datum::symbol("error", span.clone()),
                    Datum::new(
                        DatumKind::String("match: no matching clause".to_string()),
                        span.clone(),
                    ),
                    target_var.clone(),
                ],
                span.clone(),
            ));
        };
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

        let rest_expr = self.build_match_clauses(&remaining[1..], target_var, span)?;
        let mut success_items = vec![Datum::symbol("begin", clause.span.clone())];
        success_items.extend_from_slice(body_exprs);
        let success_body = Datum::list(success_items, clause.span.clone());

        let needs_fail_thunk = guard_expr.is_some() || Self::pattern_has_multiple_fail_sites(pat);
        if !needs_fail_thunk {
            return self.compile_match_pattern(
                pat,
                target_var,
                success_body,
                rest_expr,
                &clause.span,
            );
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

        let compiled_pat =
            self.compile_match_pattern(pat, target_var, guarded_success, fail_call, &clause.span)?;

        Ok(Datum::list(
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
        ))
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
                    Some("list") | Some("vector") => items[1..].iter().any(|p| !is_irrefutable(p)),
                    Some("?") => items.len() == 3 && !is_irrefutable(&items[2]),
                    Some("and") | Some("or") => true,
                    _ => items[1..].iter().any(|p| !is_irrefutable(p)),
                }
            }
            _ => true,
        }
    }

    fn compile_match_pattern(
        &mut self,
        pat: &Datum,
        target: &Datum,
        on_success: Datum,
        on_fail: Datum,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        match &pat.kind {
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
                    on_fail,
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
                            on_fail,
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
                                on_fail,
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
                        let car_var = self.gensym("car");
                        let cdr_var = self.gensym("cdr");
                        let inner_cdr = self.compile_match_pattern(
                            &items[2],
                            &cdr_var,
                            on_success,
                            on_fail.clone(),
                            span,
                        )?;
                        let inner_car = self.compile_match_pattern(
                            &items[1],
                            &car_var,
                            inner_cdr,
                            on_fail.clone(),
                            span,
                        )?;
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
                                on_fail,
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
                                    on_fail,
                                ],
                                span.clone(),
                            ));
                        }
                        let mut nested = Datum::list(
                            vec![
                                Datum::symbol("quote", span.clone()),
                                Datum::list(vec![], span.clone()),
                            ],
                            span.clone(),
                        );
                        for p in elem_pats.iter().rev() {
                            nested = Datum::list(
                                vec![Datum::symbol("cons", span.clone()), p.clone(), nested],
                                span.clone(),
                            );
                        }
                        self.compile_match_pattern(&nested, target, on_success, on_fail, span)
                    }
                    Some("vector") => self.compile_indexed_sequence_pattern(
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
                            self.compile_match_pattern(
                                &items[2],
                                target,
                                on_success,
                                on_fail.clone(),
                                span,
                            )?
                        } else {
                            on_success
                        };
                        Ok(Datum::list(
                            vec![
                                Datum::symbol("if", span.clone()),
                                Datum::list(vec![items[1].clone(), target.clone()], span.clone()),
                                next_success,
                                on_fail,
                            ],
                            span.clone(),
                        ))
                    }
                    Some("and") => {
                        let mut cont = on_success;
                        for sub in items[1..].iter().rev() {
                            cont = self.compile_match_pattern(
                                sub,
                                target,
                                cont,
                                on_fail.clone(),
                                span,
                            )?;
                        }
                        Ok(cont)
                    }
                    Some("or") => {
                        let mut cont = on_fail;
                        for sub in items[1..].iter().rev() {
                            cont = self.compile_match_pattern(
                                sub,
                                target,
                                on_success.clone(),
                                cont,
                                span,
                            )?;
                        }
                        Ok(cont)
                    }
                    Some(struct_name) => {
                        let pred = format!("{struct_name}?");
                        self.compile_indexed_sequence_pattern(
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
        }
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
        on_fail: Datum,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        let mut cont = on_success;
        for (idx, elem_pat) in elem_pats.iter().enumerate().rev() {
            let v = self.gensym(var_prefix);
            let next = self.compile_match_pattern(elem_pat, &v, cont, on_fail.clone(), span)?;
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
                on_fail,
            ],
            span.clone(),
        ))
    }
}
