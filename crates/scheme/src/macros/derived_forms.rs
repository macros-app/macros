use crate::frontend::datum::{Datum, DatumKind};
use crate::frontend::{SchemeError, SchemeResult, SourceSpan};

use super::expander::MacroExpander;

impl MacroExpander {
    // --- Control Flow ---

    pub fn expand_and(&self, exprs: &[Datum], span: &SourceSpan) -> Datum {
        if exprs.is_empty() {
            return Datum::new(DatumKind::Bool(true), span.clone());
        }
        if exprs.len() == 1 {
            return exprs[0].clone();
        }
        let rest = self.expand_and(&exprs[1..], span);
        Datum::list(
            vec![
                Datum::symbol("if", span.clone()),
                exprs[0].clone(),
                rest,
                Datum::new(DatumKind::Bool(false), span.clone()),
            ],
            span.clone(),
        )
    }

    pub fn expand_or(&mut self, exprs: &[Datum], span: &SourceSpan) -> Datum {
        if exprs.is_empty() {
            return Datum::new(DatumKind::Bool(false), span.clone());
        }
        if exprs.len() == 1 {
            return exprs[0].clone();
        }
        let tmp = self.gensym("or");
        let rest = self.expand_or(&exprs[1..], span);
        Datum::list(
            vec![
                Datum::symbol("let", span.clone()),
                Datum::list(
                    vec![Datum::list(
                        vec![tmp.clone(), exprs[0].clone()],
                        span.clone(),
                    )],
                    span.clone(),
                ),
                Datum::list(
                    vec![Datum::symbol("if", span.clone()), tmp.clone(), tmp, rest],
                    span.clone(),
                ),
            ],
            span.clone(),
        )
    }

    pub fn expand_cond(&mut self, clauses: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        let Some(first) = clauses.first() else {
            return Ok(Datum::list(
                vec![Datum::symbol("begin", span.clone())],
                span.clone(),
            ));
        };
        let DatumKind::List(parts) = &first.kind else {
            return Err(SchemeError::macro_err(
                "Malformed cond clause",
                first.span.clone(),
            ));
        };
        if parts.is_empty() {
            return Err(SchemeError::macro_err(
                "Malformed cond clause",
                first.span.clone(),
            ));
        }
        let rest = &clauses[1..];

        if parts[0].symbol_name() == Some("else") {
            if !rest.is_empty() {
                return Err(SchemeError::macro_err(
                    "cond 'else' clause must be last",
                    first.span.clone(),
                ));
            }
            if parts.len() < 2 {
                return Err(SchemeError::macro_err(
                    "cond 'else' clause requires body",
                    first.span.clone(),
                ));
            }
            let mut out = vec![Datum::symbol("begin", first.span.clone())];
            out.extend_from_slice(&parts[1..]);
            return Ok(Datum::list(out, first.span.clone()));
        }

        let alt = self.expand_cond(rest, span)?;

        if parts.len() == 1 {
            let tmp = self.gensym("cond");
            return Ok(Datum::list(
                vec![
                    Datum::symbol("let", first.span.clone()),
                    Datum::list(
                        vec![Datum::list(
                            vec![tmp.clone(), parts[0].clone()],
                            first.span.clone(),
                        )],
                        first.span.clone(),
                    ),
                    Datum::list(
                        vec![
                            Datum::symbol("if", first.span.clone()),
                            tmp.clone(),
                            tmp,
                            alt,
                        ],
                        first.span.clone(),
                    ),
                ],
                first.span.clone(),
            ));
        }

        if parts.len() == 3 && parts[1].symbol_name() == Some("=>") {
            let tmp = self.gensym("cond");
            return Ok(Datum::list(
                vec![
                    Datum::symbol("let", first.span.clone()),
                    Datum::list(
                        vec![Datum::list(
                            vec![tmp.clone(), parts[0].clone()],
                            first.span.clone(),
                        )],
                        first.span.clone(),
                    ),
                    Datum::list(
                        vec![
                            Datum::symbol("if", first.span.clone()),
                            tmp.clone(),
                            Datum::list(vec![parts[2].clone(), tmp], first.span.clone()),
                            alt,
                        ],
                        first.span.clone(),
                    ),
                ],
                first.span.clone(),
            ));
        }

        let mut body_items = vec![Datum::symbol("begin", first.span.clone())];
        body_items.extend_from_slice(&parts[1..]);
        let body = Datum::list(body_items, first.span.clone());
        Ok(Datum::list(
            vec![
                Datum::symbol("if", first.span.clone()),
                parts[0].clone(),
                body,
                alt,
            ],
            first.span.clone(),
        ))
    }

    pub fn expand_case(&mut self, args: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if args.len() < 2 {
            return Err(SchemeError::macro_err(
                "case expects a key expression and at least one clause",
                span.clone(),
            ));
        }
        let key_expr = &args[0];
        let clauses = &args[1..];
        let key_var = self.gensym("case");

        fn build_clauses(
            remaining: &[Datum],
            key_var: &Datum,
            span: &SourceSpan,
        ) -> SchemeResult<Datum> {
            let Some(clause) = remaining.first() else {
                return Ok(Datum::list(
                    vec![Datum::symbol("begin", span.clone())],
                    span.clone(),
                ));
            };
            let DatumKind::List(parts) = &clause.kind else {
                return Err(SchemeError::macro_err(
                    "Malformed case clause",
                    clause.span.clone(),
                ));
            };
            if parts.len() < 2 {
                return Err(SchemeError::macro_err(
                    "Malformed case clause",
                    clause.span.clone(),
                ));
            }
            let rest = &remaining[1..];

            if parts[0].symbol_name() == Some("else") {
                if parts.len() == 3 && parts[1].symbol_name() == Some("=>") {
                    return Ok(Datum::list(
                        vec![parts[2].clone(), key_var.clone()],
                        clause.span.clone(),
                    ));
                }
                let mut out = vec![Datum::symbol("begin", clause.span.clone())];
                out.extend_from_slice(&parts[1..]);
                return Ok(Datum::list(out, clause.span.clone()));
            }

            let DatumKind::List(datums) = &parts[0].kind else {
                return Err(SchemeError::macro_err(
                    "case clause datums must be a list",
                    parts[0].span.clone(),
                ));
            };
            let mut checks = vec![Datum::symbol("or", clause.span.clone())];
            for d in datums {
                checks.push(Datum::list(
                    vec![
                        Datum::symbol("eqv?", clause.span.clone()),
                        key_var.clone(),
                        Datum::list(
                            vec![Datum::symbol("quote", d.span.clone()), d.clone()],
                            d.span.clone(),
                        ),
                    ],
                    d.span.clone(),
                ));
            }
            let cond_expr = Datum::list(checks, clause.span.clone());
            let consequent = if parts.len() == 3 && parts[1].symbol_name() == Some("=>") {
                Datum::list(vec![parts[2].clone(), key_var.clone()], clause.span.clone())
            } else {
                let mut out = vec![Datum::symbol("begin", clause.span.clone())];
                out.extend_from_slice(&parts[1..]);
                Datum::list(out, clause.span.clone())
            };
            let alt = build_clauses(rest, key_var, span)?;
            Ok(Datum::list(
                vec![
                    Datum::symbol("if", clause.span.clone()),
                    cond_expr,
                    consequent,
                    alt,
                ],
                clause.span.clone(),
            ))
        }

        let body = build_clauses(clauses, &key_var, span)?;
        Ok(Datum::list(
            vec![
                Datum::symbol("let", span.clone()),
                Datum::list(
                    vec![Datum::list(vec![key_var, key_expr.clone()], span.clone())],
                    span.clone(),
                ),
                body,
            ],
            span.clone(),
        ))
    }

    pub fn expand_do(&mut self, args: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if args.len() < 2 {
            return Err(SchemeError::macro_err("Malformed do loop", span.clone()));
        }
        let DatumKind::List(var_specs) = &args[0].kind else {
            return Err(SchemeError::macro_err("Malformed do loop", span.clone()));
        };
        let DatumKind::List(test_spec) = &args[1].kind else {
            return Err(SchemeError::macro_err("Malformed do loop", span.clone()));
        };
        if test_spec.is_empty() {
            return Err(SchemeError::macro_err("Malformed do loop", span.clone()));
        }

        let loop_name = self.gensym("do");
        let mut bindings = Vec::with_capacity(var_specs.len());
        let mut step_args = Vec::with_capacity(var_specs.len());

        for spec in var_specs {
            let DatumKind::List(parts) = &spec.kind else {
                return Err(SchemeError::macro_err(
                    "Malformed do variable spec",
                    spec.span.clone(),
                ));
            };
            if (parts.len() != 2 && parts.len() != 3) || parts[0].symbol_value().is_none() {
                return Err(SchemeError::macro_err(
                    "Malformed do variable spec",
                    spec.span.clone(),
                ));
            }
            bindings.push(Datum::list(
                vec![parts[0].clone(), parts[1].clone()],
                spec.span.clone(),
            ));
            step_args.push(if parts.len() == 3 {
                parts[2].clone()
            } else {
                parts[0].clone()
            });
        }

        let test_expr = test_spec[0].clone();
        let result_body = if test_spec.len() > 1 {
            let mut out = vec![Datum::symbol("begin", args[1].span.clone())];
            out.extend_from_slice(&test_spec[1..]);
            Datum::list(out, args[1].span.clone())
        } else {
            Datum::list(
                vec![Datum::symbol("begin", args[1].span.clone())],
                args[1].span.clone(),
            )
        };

        let mut recurse_items = vec![loop_name.clone()];
        recurse_items.extend(step_args);
        let recurse = Datum::list(recurse_items, span.clone());

        let mut iter_items = vec![Datum::symbol("begin", span.clone())];
        iter_items.extend_from_slice(&args[2..]);
        iter_items.push(recurse);
        let iter_branch = Datum::list(iter_items, span.clone());

        Ok(Datum::list(
            vec![
                Datum::symbol("let", span.clone()),
                loop_name,
                Datum::list(bindings, args[0].span.clone()),
                Datum::list(
                    vec![
                        Datum::symbol("if", span.clone()),
                        test_expr,
                        result_body,
                        iter_branch,
                    ],
                    span.clone(),
                ),
            ],
            span.clone(),
        ))
    }

    pub fn expand_let_values(
        &mut self,
        args: &[Datum],
        sequential: bool,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        let form_name = if sequential {
            "let*-values"
        } else {
            "let-values"
        };
        if args.len() < 2 {
            return Err(SchemeError::macro_err(
                format!("Malformed {form_name}"),
                span.clone(),
            ));
        }
        let DatumKind::List(clauses) = &args[0].kind else {
            return Err(SchemeError::macro_err(
                format!("Malformed {form_name}"),
                span.clone(),
            ));
        };
        let body_exprs = &args[1..];
        let mut body_items = vec![Datum::symbol("begin", span.clone())];
        body_items.extend_from_slice(body_exprs);
        let body_form = Datum::list(body_items, span.clone());

        if clauses.is_empty() {
            let mut out = vec![
                Datum::symbol("let", span.clone()),
                Datum::list(vec![], span.clone()),
            ];
            out.extend_from_slice(body_exprs);
            return Ok(Datum::list(out, span.clone()));
        }

        if sequential {
            let mut current = body_form;
            for clause in clauses.iter().rev() {
                let DatumKind::List(parts) = &clause.kind else {
                    return Err(SchemeError::macro_err(
                        "Malformed let*-values binding clause",
                        clause.span.clone(),
                    ));
                };
                if parts.len() != 2 {
                    return Err(SchemeError::macro_err(
                        "Malformed let*-values binding clause",
                        clause.span.clone(),
                    ));
                }
                let producer = Datum::list(
                    vec![
                        Datum::symbol("lambda", clause.span.clone()),
                        Datum::list(vec![], clause.span.clone()),
                        parts[1].clone(),
                    ],
                    clause.span.clone(),
                );
                let consumer = Datum::list(
                    vec![
                        Datum::symbol("lambda", clause.span.clone()),
                        parts[0].clone(),
                        current,
                    ],
                    clause.span.clone(),
                );
                current = Datum::list(
                    vec![
                        Datum::symbol("call-with-values", clause.span.clone()),
                        producer,
                        consumer,
                    ],
                    clause.span.clone(),
                );
            }
            return Ok(current);
        }

        let mut parsed = Vec::with_capacity(clauses.len());
        for clause in clauses {
            let DatumKind::List(parts) = &clause.kind else {
                return Err(SchemeError::macro_err(
                    "Malformed let-values binding clause",
                    clause.span.clone(),
                ));
            };
            if parts.len() != 2 {
                return Err(SchemeError::macro_err(
                    "Malformed let-values binding clause",
                    clause.span.clone(),
                ));
            }
            parsed.push((
                parts[0].clone(),
                parts[1].clone(),
                self.gensym("lv"),
                clause.span.clone(),
            ));
        }

        let mut inner = body_form;
        for (formals, _, tmp, cspan) in parsed.iter().rev() {
            let consumer = Datum::list(
                vec![
                    Datum::symbol("lambda", cspan.clone()),
                    formals.clone(),
                    inner,
                ],
                cspan.clone(),
            );
            inner = Datum::list(
                vec![Datum::symbol("apply", cspan.clone()), consumer, tmp.clone()],
                cspan.clone(),
            );
        }

        let mut temp_bindings = Vec::with_capacity(parsed.len());
        for (_, expr, tmp, cspan) in &parsed {
            let producer = Datum::list(
                vec![
                    Datum::symbol("lambda", cspan.clone()),
                    Datum::list(vec![], cspan.clone()),
                    expr.clone(),
                ],
                cspan.clone(),
            );
            let capture = Datum::list(
                vec![
                    Datum::symbol("call-with-values", cspan.clone()),
                    producer,
                    Datum::symbol("list", cspan.clone()),
                ],
                cspan.clone(),
            );
            temp_bindings.push(Datum::list(vec![tmp.clone(), capture], cspan.clone()));
        }

        Ok(Datum::list(
            vec![
                Datum::symbol("let", span.clone()),
                Datum::list(temp_bindings, span.clone()),
                inner,
            ],
            span.clone(),
        ))
    }

    pub fn expand_define_values(
        &mut self,
        args: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        if args.len() != 2 {
            return Err(SchemeError::macro_err(
                "define-values expects formals and an expression",
                span.clone(),
            ));
        }
        let formals = &args[0];
        let expr = &args[1];

        let (names, tmp_params, is_rest) = match &formals.kind {
            DatumKind::Symbol(_) => (vec![formals.clone()], vec![self.gensym("dv")], true),
            DatumKind::List(syms) => {
                let tmps = (0..syms.len()).map(|_| self.gensym("dv")).collect();
                (syms.clone(), tmps, false)
            }
            DatumKind::DottedList(head, tail) => {
                let mut names = head.clone();
                names.push((**tail).clone());
                let tmps = (0..names.len()).map(|_| self.gensym("dv")).collect();
                (names, tmps, true)
            }
            _ => {
                return Err(SchemeError::macro_err(
                    "Invalid formals in define-values",
                    formals.span.clone(),
                ));
            }
        };

        let mut forms: Vec<Datum> = names
            .iter()
            .map(|sym| {
                Datum::list(
                    vec![
                        Datum::symbol("define", span.clone()),
                        sym.clone(),
                        Datum::new(DatumKind::Bool(false), span.clone()),
                    ],
                    span.clone(),
                )
            })
            .collect();

        let sets: Vec<Datum> = names
            .iter()
            .zip(tmp_params.iter())
            .map(|(sym, tmp)| {
                Datum::list(
                    vec![
                        Datum::symbol("set!", span.clone()),
                        sym.clone(),
                        tmp.clone(),
                    ],
                    span.clone(),
                )
            })
            .collect();

        let lambda_formals = if is_rest && tmp_params.len() == 1 {
            tmp_params[0].clone()
        } else if is_rest {
            Datum::new(
                DatumKind::DottedList(
                    tmp_params[..tmp_params.len() - 1].to_vec(),
                    Box::new(tmp_params.last().unwrap().clone()),
                ),
                span.clone(),
            )
        } else {
            Datum::list(tmp_params, span.clone())
        };

        let producer = Datum::list(
            vec![
                Datum::symbol("lambda", span.clone()),
                Datum::list(vec![], span.clone()),
                expr.clone(),
            ],
            span.clone(),
        );
        let mut consumer_items = vec![Datum::symbol("lambda", span.clone()), lambda_formals];
        if sets.is_empty() {
            consumer_items.push(Datum::list(
                vec![Datum::symbol("void", span.clone())],
                span.clone(),
            ));
        } else {
            consumer_items.extend(sets);
        }
        let consumer = Datum::list(consumer_items, span.clone());

        forms.push(Datum::list(
            vec![
                Datum::symbol("call-with-values", span.clone()),
                producer,
                consumer,
            ],
            span.clone(),
        ));
        let mut out = vec![Datum::symbol("begin", span.clone())];
        out.extend(forms);
        Ok(Datum::list(out, span.clone()))
    }

    pub fn expand_parameterize(
        &mut self,
        args: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        if args.len() < 2 {
            return Err(SchemeError::macro_err(
                "Malformed parameterize form",
                span.clone(),
            ));
        }
        let DatumKind::List(bindings) = &args[0].kind else {
            return Err(SchemeError::macro_err(
                "Malformed parameterize form",
                span.clone(),
            ));
        };
        let body_exprs = &args[1..];
        if bindings.is_empty() {
            let mut out = vec![Datum::symbol("begin", span.clone())];
            out.extend_from_slice(body_exprs);
            return Ok(Datum::list(out, span.clone()));
        }

        let mut param_bindings = Vec::with_capacity(bindings.len());
        let mut value_bindings = Vec::with_capacity(bindings.len());
        let mut before_swaps = Vec::with_capacity(bindings.len());
        let mut after_swaps = Vec::with_capacity(bindings.len());

        for b in bindings {
            let DatumKind::List(pair) = &b.kind else {
                return Err(SchemeError::macro_err(
                    "Each parameterize binding must be (param expr)",
                    b.span.clone(),
                ));
            };
            if pair.len() != 2 {
                return Err(SchemeError::macro_err(
                    "Each parameterize binding must be (param expr)",
                    b.span.clone(),
                ));
            }
            let p_sym = self.gensym("param");
            let v_sym = self.gensym("pval");
            param_bindings.push(Datum::list(
                vec![p_sym.clone(), pair[0].clone()],
                b.span.clone(),
            ));
            value_bindings.push(Datum::list(
                vec![
                    v_sym.clone(),
                    Datum::list(
                        vec![
                            Datum::symbol("%parameter-convert", b.span.clone()),
                            p_sym.clone(),
                            pair[1].clone(),
                        ],
                        b.span.clone(),
                    ),
                ],
                b.span.clone(),
            ));
            let swap_expr = Datum::list(
                vec![
                    Datum::symbol("set!", b.span.clone()),
                    v_sym.clone(),
                    Datum::list(
                        vec![
                            Datum::symbol("%parameter-swap!", b.span.clone()),
                            p_sym,
                            v_sym,
                        ],
                        b.span.clone(),
                    ),
                ],
                b.span.clone(),
            );
            before_swaps.push(swap_expr.clone());
            after_swaps.insert(0, swap_expr);
        }

        let mut before_items = vec![
            Datum::symbol("lambda", span.clone()),
            Datum::list(vec![], span.clone()),
        ];
        before_items.extend(before_swaps);
        let before_thunk = Datum::list(before_items, span.clone());

        let mut body_items = vec![
            Datum::symbol("lambda", span.clone()),
            Datum::list(vec![], span.clone()),
        ];
        body_items.extend_from_slice(body_exprs);
        let body_thunk = Datum::list(body_items, span.clone());

        let mut after_items = vec![
            Datum::symbol("lambda", span.clone()),
            Datum::list(vec![], span.clone()),
        ];
        after_items.extend(after_swaps);
        let after_thunk = Datum::list(after_items, span.clone());

        let wind_call = Datum::list(
            vec![
                Datum::symbol("dynamic-wind", span.clone()),
                before_thunk,
                body_thunk,
                after_thunk,
            ],
            span.clone(),
        );
        let inner_let = Datum::list(
            vec![
                Datum::symbol("let", span.clone()),
                Datum::list(value_bindings, span.clone()),
                wind_call,
            ],
            span.clone(),
        );
        Ok(Datum::list(
            vec![
                Datum::symbol("let", span.clone()),
                Datum::list(param_bindings, span.clone()),
                inner_let,
            ],
            span.clone(),
        ))
    }

    pub fn expand_guard(&mut self, args: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if args.len() < 2 {
            return Err(SchemeError::macro_err(
                "Malformed guard expression",
                span.clone(),
            ));
        }
        let DatumKind::List(clause_spec) = &args[0].kind else {
            return Err(SchemeError::macro_err(
                "Malformed guard expression",
                span.clone(),
            ));
        };
        if clause_spec.len() < 2 || clause_spec[0].symbol_value().is_none() {
            return Err(SchemeError::macro_err(
                "Malformed guard expression",
                span.clone(),
            ));
        }
        let ex_var = clause_spec[0].clone();
        let mut full_clauses = clause_spec[1..].to_vec();
        let body_exprs = &args[1..];

        let has_else = full_clauses.last().is_some_and(|last| {
            matches!(&last.kind, DatumKind::List(l) if l.first().and_then(Datum::symbol_name) == Some("else"))
        });
        if !has_else {
            full_clauses.push(Datum::list(
                vec![
                    Datum::symbol("else", span.clone()),
                    Datum::list(
                        vec![Datum::symbol("raise", span.clone()), ex_var.clone()],
                        span.clone(),
                    ),
                ],
                span.clone(),
            ));
        }

        let k_var = self.gensym("guard_k");
        let res_var = self.gensym("guard_res");

        let mut cond_items = vec![Datum::symbol("cond", span.clone())];
        cond_items.extend(full_clauses);
        let cond_thunk = Datum::list(
            vec![
                Datum::symbol("lambda", span.clone()),
                Datum::list(vec![], span.clone()),
                Datum::list(cond_items, span.clone()),
            ],
            span.clone(),
        );
        let handler_lambda = Datum::list(
            vec![
                Datum::symbol("lambda", span.clone()),
                Datum::list(vec![ex_var], span.clone()),
                Datum::list(vec![k_var.clone(), cond_thunk], span.clone()),
            ],
            span.clone(),
        );

        let mut begin_body = vec![Datum::symbol("begin", span.clone())];
        begin_body.extend_from_slice(body_exprs);
        let body_thunk = Datum::list(
            vec![
                Datum::symbol("lambda", span.clone()),
                Datum::list(vec![], span.clone()),
                Datum::list(
                    vec![
                        Datum::symbol("let", span.clone()),
                        Datum::list(
                            vec![Datum::list(
                                vec![res_var.clone(), Datum::list(begin_body, span.clone())],
                                span.clone(),
                            )],
                            span.clone(),
                        ),
                        Datum::list(
                            vec![
                                Datum::symbol("lambda", span.clone()),
                                Datum::list(vec![], span.clone()),
                                res_var,
                            ],
                            span.clone(),
                        ),
                    ],
                    span.clone(),
                ),
            ],
            span.clone(),
        );

        let call_cc = Datum::list(
            vec![
                Datum::symbol("call/cc", span.clone()),
                Datum::list(
                    vec![
                        Datum::symbol("lambda", span.clone()),
                        Datum::list(vec![k_var], span.clone()),
                        Datum::list(
                            vec![
                                Datum::symbol("with-exception-handler", span.clone()),
                                handler_lambda,
                                body_thunk,
                            ],
                            span.clone(),
                        ),
                    ],
                    span.clone(),
                ),
            ],
            span.clone(),
        );
        Ok(Datum::list(vec![call_cc], span.clone()))
    }

    // --- Quasiquote ---

    pub fn expand_quasiquote(
        &self,
        datum: &Datum,
        depth: usize,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        self.expand_quasiquote_nested(datum, depth, 0, span)
    }

    fn expand_quasiquote_nested(
        &self,
        datum: &Datum,
        depth: usize,
        nesting: usize,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        const MAX_QQ_NESTING: usize = 128;
        if nesting >= MAX_QQ_NESTING {
            return Err(SchemeError::macro_err(
                "Maximum quasiquote nesting depth exceeded",
                datum.span.clone(),
            ));
        }
        match &datum.kind {
            DatumKind::List(items) => {
                if items.len() == 2
                    && let Some(head) = items[0].symbol_name()
                {
                    if head == "unquote" {
                        if depth == 1 {
                            return Ok(items[1].clone());
                        }
                        let inner = self.expand_quasiquote_nested(
                            &items[1],
                            depth - 1,
                            nesting + 1,
                            &datum.span,
                        )?;
                        return Ok(Datum::list(
                            vec![
                                Datum::symbol("list", datum.span.clone()),
                                Datum::list(
                                    vec![
                                        Datum::symbol("quote", datum.span.clone()),
                                        Datum::symbol("unquote", datum.span.clone()),
                                    ],
                                    datum.span.clone(),
                                ),
                                inner,
                            ],
                            datum.span.clone(),
                        ));
                    }
                    if head == "quasiquote" {
                        let inner = self.expand_quasiquote_nested(
                            &items[1],
                            depth + 1,
                            nesting + 1,
                            &datum.span,
                        )?;
                        return Ok(Datum::list(
                            vec![
                                Datum::symbol("list", datum.span.clone()),
                                Datum::list(
                                    vec![
                                        Datum::symbol("quote", datum.span.clone()),
                                        Datum::symbol("quasiquote", datum.span.clone()),
                                    ],
                                    datum.span.clone(),
                                ),
                                inner,
                            ],
                            datum.span.clone(),
                        ));
                    }
                }
                self.expand_quasiquote_list(items, None, depth, nesting + 1, &datum.span)
            }
            DatumKind::DottedList(head, tail) => self.expand_quasiquote_list(
                head,
                Some(tail.as_ref()),
                depth,
                nesting + 1,
                &datum.span,
            ),
            DatumKind::Vector(items) => {
                let as_list =
                    self.expand_quasiquote_list(items, None, depth, nesting + 1, &datum.span)?;
                Ok(Datum::list(
                    vec![Datum::symbol("list->vector", datum.span.clone()), as_list],
                    datum.span.clone(),
                ))
            }
            _ => Ok(Datum::list(
                vec![Datum::symbol("quote", span.clone()), datum.clone()],
                datum.span.clone(),
            )),
        }
    }

    fn expand_quasiquote_list(
        &self,
        items: &[Datum],
        tail: Option<&Datum>,
        depth: usize,
        nesting: usize,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        let mut result = if let Some(t) = tail {
            self.expand_quasiquote_nested(t, depth, nesting + 1, &t.span)?
        } else {
            Datum::list(
                vec![
                    Datum::symbol("quote", span.clone()),
                    Datum::list(vec![], span.clone()),
                ],
                span.clone(),
            )
        };

        for item in items.iter().rev() {
            if depth == 1
                && let DatumKind::List(sub) = &item.kind
                && sub.len() == 2
                && sub[0].symbol_name() == Some("unquote-splicing")
            {
                result = Datum::list(
                    vec![
                        Datum::symbol("append", item.span.clone()),
                        sub[1].clone(),
                        result,
                    ],
                    item.span.clone(),
                );
            } else {
                let expanded_item =
                    self.expand_quasiquote_nested(item, depth, nesting + 1, &item.span)?;
                result = Datum::list(
                    vec![
                        Datum::symbol("cons", item.span.clone()),
                        expanded_item,
                        result,
                    ],
                    item.span.clone(),
                );
            }
        }
        Ok(result)
    }

    // --- Structs & R7RS Record Types ---

    pub fn expand_struct(&self, args: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if args.len() < 2 {
            return Err(SchemeError::macro_err(
                "struct expects (struct Name (field ...) [#:transparent] [#:mutable])",
                span.clone(),
            ));
        }
        let Some(type_name) = args[0].symbol_name() else {
            return Err(SchemeError::macro_err(
                "struct expects (struct Name (field ...) [#:transparent] [#:mutable])",
                span.clone(),
            ));
        };
        let DatumKind::List(field_datums) = &args[1].kind else {
            return Err(SchemeError::macro_err(
                "struct expects (struct Name (field ...) [#:transparent] [#:mutable])",
                span.clone(),
            ));
        };
        let field_names: Vec<String> = field_datums
            .iter()
            .map(|f| {
                f.symbol_name().map(str::to_string).ok_or_else(|| {
                    SchemeError::macro_err("Struct field name must be a symbol", f.span.clone())
                })
            })
            .collect::<SchemeResult<Vec<_>>>()?;

        let mut is_transparent = false;
        let mut is_mutable = false;
        for opt in &args[2..] {
            match opt.keyword_name() {
                Some("transparent") => is_transparent = true,
                Some("mutable") => is_mutable = true,
                other => {
                    return Err(SchemeError::macro_err(
                        format!("Unknown struct option: {}", other.unwrap_or("non-keyword")),
                        opt.span.clone(),
                    ));
                }
            }
        }

        let accessors: Vec<(usize, String)> = field_names
            .iter()
            .enumerate()
            .map(|(i, f)| (i, format!("{type_name}-{f}")))
            .collect();
        let mutators: Vec<(usize, String)> = if is_mutable {
            field_names
                .iter()
                .enumerate()
                .map(|(i, f)| (i, format!("set-{type_name}-{f}!")))
                .collect()
        } else {
            Vec::new()
        };

        Ok(Self::emit_struct_definitions(
            type_name,
            "__struct_type_",
            type_name,
            &format!("{type_name}?"),
            &field_names,
            &accessors,
            &mutators,
            is_transparent,
            is_mutable,
            span,
        ))
    }

    pub fn expand_define_record_type(
        &self,
        args: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        if args.len() < 3 {
            return Err(SchemeError::macro_err(
                "Malformed define-record-type",
                span.clone(),
            ));
        }
        let Some(type_name) = args[0].symbol_name() else {
            return Err(SchemeError::macro_err(
                "Malformed define-record-type",
                span.clone(),
            ));
        };
        let DatumKind::List(ctor_spec) = &args[1].kind else {
            return Err(SchemeError::macro_err(
                "Malformed define-record-type",
                span.clone(),
            ));
        };
        let Some(ctor_name) = ctor_spec.first().and_then(Datum::symbol_name) else {
            return Err(SchemeError::macro_err(
                "Malformed define-record-type",
                span.clone(),
            ));
        };
        let Some(pred_name) = args[2].symbol_name() else {
            return Err(SchemeError::macro_err(
                "Malformed define-record-type",
                span.clone(),
            ));
        };

        let mut field_names = Vec::new();
        let mut accessors = Vec::new();
        let mut mutators = Vec::new();

        for (idx, spec) in args[3..].iter().enumerate() {
            let DatumKind::List(parts) = &spec.kind else {
                return Err(SchemeError::macro_err(
                    "Malformed field spec in define-record-type",
                    spec.span.clone(),
                ));
            };
            if parts.len() < 2 {
                return Err(SchemeError::macro_err(
                    "Malformed field spec in define-record-type",
                    spec.span.clone(),
                ));
            }
            let (Some(fname), Some(acc_name)) = (parts[0].symbol_name(), parts[1].symbol_name())
            else {
                return Err(SchemeError::macro_err(
                    "Malformed field spec in define-record-type",
                    spec.span.clone(),
                ));
            };
            field_names.push(fname.to_string());
            accessors.push((idx, acc_name.to_string()));
            if parts.len() == 3
                && let Some(mut_name) = parts[2].symbol_name()
            {
                mutators.push((idx, mut_name.to_string()));
            }
        }

        let is_mutable = !mutators.is_empty();
        Ok(Self::emit_struct_definitions(
            type_name,
            "__record_type_",
            ctor_name,
            pred_name,
            &field_names,
            &accessors,
            &mutators,
            true,
            is_mutable,
            span,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_struct_definitions(
        type_name: &str,
        type_var_prefix: &str,
        ctor_name: &str,
        pred_name: &str,
        field_names: &[String],
        accessors: &[(usize, String)],
        mutators: &[(usize, String)],
        is_transparent: bool,
        is_mutable: bool,
        span: &SourceSpan,
    ) -> Datum {
        let type_var = Datum::symbol(format!("{type_var_prefix}{type_name}"), span.clone());
        let quoted_fields = Datum::list(
            vec![
                Datum::symbol("quote", span.clone()),
                Datum::list(
                    field_names
                        .iter()
                        .map(|f| Datum::symbol(f.clone(), span.clone()))
                        .collect(),
                    span.clone(),
                ),
            ],
            span.clone(),
        );

        let def = |name: Datum, expr: Datum| {
            Datum::list(
                vec![Datum::symbol("define", span.clone()), name, expr],
                span.clone(),
            )
        };

        let mut forms = vec![
            def(
                type_var.clone(),
                Datum::list(
                    vec![
                        Datum::symbol("%make-struct-type", span.clone()),
                        Datum::list(
                            vec![
                                Datum::symbol("quote", span.clone()),
                                Datum::symbol(type_name, span.clone()),
                            ],
                            span.clone(),
                        ),
                        quoted_fields,
                        Datum::new(DatumKind::Bool(is_transparent), span.clone()),
                        Datum::new(DatumKind::Bool(is_mutable), span.clone()),
                    ],
                    span.clone(),
                ),
            ),
            def(
                Datum::symbol(ctor_name, span.clone()),
                Datum::list(
                    vec![
                        Datum::symbol("%make-struct-constructor", span.clone()),
                        type_var.clone(),
                    ],
                    span.clone(),
                ),
            ),
            def(
                Datum::symbol(pred_name, span.clone()),
                Datum::list(
                    vec![
                        Datum::symbol("%make-struct-predicate", span.clone()),
                        type_var.clone(),
                    ],
                    span.clone(),
                ),
            ),
        ];

        for (idx, acc_name) in accessors {
            forms.push(def(
                Datum::symbol(acc_name.clone(), span.clone()),
                Datum::list(
                    vec![
                        Datum::symbol("%make-struct-accessor", span.clone()),
                        type_var.clone(),
                        Datum::new(DatumKind::Int(*idx as i64), span.clone()),
                    ],
                    span.clone(),
                ),
            ));
        }
        for (idx, mut_name) in mutators {
            forms.push(def(
                Datum::symbol(mut_name.clone(), span.clone()),
                Datum::list(
                    vec![
                        Datum::symbol("%make-struct-mutator", span.clone()),
                        type_var.clone(),
                        Datum::new(DatumKind::Int(*idx as i64), span.clone()),
                    ],
                    span.clone(),
                ),
            ));
        }

        let mut out = vec![Datum::symbol("begin", span.clone())];
        out.extend(forms);
        Datum::list(out, span.clone())
    }

    pub fn expand_with_handler(
        &mut self,
        args: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        if args.len() < 2 {
            return Err(SchemeError::macro_err(
                "with-handler expects a handler expression and at least one body expression",
                span.clone(),
            ));
        }
        let handler = args[0].clone();
        let mut thunk_items = vec![
            Datum::symbol("lambda", span.clone()),
            Datum::list(vec![], span.clone()),
        ];
        thunk_items.extend_from_slice(&args[1..]);
        let thunk = Datum::list(thunk_items, span.clone());
        Ok(Datum::list(
            vec![Datum::symbol("%with-handler", span.clone()), handler, thunk],
            span.clone(),
        ))
    }

    pub fn expand_while(&mut self, args: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if args.len() < 2 {
            return Err(SchemeError::macro_err(
                "while expects a test expression and at least one body expression",
                span.clone(),
            ));
        }
        let loop_sym = self.gensym("while");
        let mut when_items = vec![Datum::symbol("when", span.clone()), args[0].clone()];
        when_items.extend_from_slice(&args[1..]);
        when_items.push(Datum::list(vec![loop_sym.clone()], span.clone()));
        Ok(Datum::list(
            vec![
                Datum::symbol("let", span.clone()),
                loop_sym,
                Datum::list(vec![], span.clone()),
                Datum::list(when_items, span.clone()),
            ],
            span.clone(),
        ))
    }

    pub fn expand_case_lambda(
        &mut self,
        clauses: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        let args_sym = self.gensym("cl_args");
        let len_sym = self.gensym("cl_len");
        let mut cond_items = vec![Datum::symbol("cond", span.clone())];

        for clause in clauses {
            let DatumKind::List(parts) = &clause.kind else {
                return Err(SchemeError::macro_err(
                    "Malformed case-lambda clause",
                    clause.span.clone(),
                ));
            };
            if parts.len() < 2 {
                return Err(SchemeError::macro_err(
                    "case-lambda clause expects formals and body",
                    clause.span.clone(),
                ));
            }
            let formals = &parts[0];
            let test = match &formals.kind {
                DatumKind::List(params) => Datum::list(
                    vec![
                        Datum::symbol("=", clause.span.clone()),
                        len_sym.clone(),
                        Datum::new(DatumKind::Int(params.len() as i64), clause.span.clone()),
                    ],
                    clause.span.clone(),
                ),
                DatumKind::DottedList(fixed, _) => Datum::list(
                    vec![
                        Datum::symbol(">=", clause.span.clone()),
                        len_sym.clone(),
                        Datum::new(DatumKind::Int(fixed.len() as i64), clause.span.clone()),
                    ],
                    clause.span.clone(),
                ),
                DatumKind::Symbol(_) => Datum::new(DatumKind::Bool(true), clause.span.clone()),
                _ => {
                    return Err(SchemeError::macro_err(
                        "Invalid formals in case-lambda clause",
                        formals.span.clone(),
                    ));
                }
            };
            let mut lam_items = vec![
                Datum::symbol("lambda", clause.span.clone()),
                formals.clone(),
            ];
            lam_items.extend_from_slice(&parts[1..]);
            let apply_call = Datum::list(
                vec![
                    Datum::symbol("apply", clause.span.clone()),
                    Datum::list(lam_items, clause.span.clone()),
                    args_sym.clone(),
                ],
                clause.span.clone(),
            );
            cond_items.push(Datum::list(vec![test, apply_call], clause.span.clone()));
        }

        cond_items.push(Datum::list(
            vec![
                Datum::symbol("else", span.clone()),
                Datum::list(
                    vec![
                        Datum::symbol("error", span.clone()),
                        Datum::new(
                            DatumKind::String("case-lambda: no matching clause for arity".into()),
                            span.clone(),
                        ),
                        len_sym.clone(),
                    ],
                    span.clone(),
                ),
            ],
            span.clone(),
        ));

        Ok(Datum::list(
            vec![
                Datum::symbol("lambda", span.clone()),
                args_sym.clone(),
                Datum::list(
                    vec![
                        Datum::symbol("let", span.clone()),
                        Datum::list(
                            vec![Datum::list(
                                vec![
                                    len_sym,
                                    Datum::list(
                                        vec![Datum::symbol("length", span.clone()), args_sym],
                                        span.clone(),
                                    ),
                                ],
                                span.clone(),
                            )],
                            span.clone(),
                        ),
                        Datum::list(cond_items, span.clone()),
                    ],
                    span.clone(),
                ),
            ],
            span.clone(),
        ))
    }
}
