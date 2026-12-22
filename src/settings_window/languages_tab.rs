//! Languages & LSP tab for the native Settings window.

use std::collections::{BTreeSet, HashMap};

use gpui::{AnyElement, ColorExt, Context, SharedString, div, prelude::*, px};

use crate::gui_settings::{GuiSettingsState, SavedLspConfig};
use crate::lsp_catalog::{self, LspRuntimeStatus};
use crate::settings::{OptionValue, Settings};

use super::controls::{
    ButtonStyle, Palette, action_button, override_badge, reset_button, section_card, setting_row,
    text_input, toggle_switch,
};
use super::{
    FieldId, SettingsWindow, StatusNote, TextFieldState, apply_lsp_all_windows,
    apply_option_all_windows, live_editors, open_lsp_log_in_workspace, reset_lsp_all_windows,
    reset_option_all_windows, restart_lsp_all_windows,
};

impl SettingsWindow {
    /// Spawn a background PATH scan for all catalog language servers.
    pub(super) fn trigger_lsp_path_scan(&mut self, cx: &mut Context<Self>) {
        if self.lsp_scanning {
            return;
        }
        self.lsp_scanning = true;
        let saved = cx
            .try_global::<GuiSettingsState>()
            .map(|s| s.saved.lsp_languages.clone())
            .unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let detected = cx
                .background_executor()
                .spawn(async move { lsp_catalog::scan_catalog_paths(&saved) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.lsp_detected_paths = detected;
                view.lsp_scanning = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Merge live LSP runtime status across all open editor windows.
    fn merged_lsp_runtime(&self, cx: &Context<Self>) -> HashMap<String, LspRuntimeStatus> {
        let mut merged: HashMap<String, LspRuntimeStatus> = HashMap::new();
        for ed in live_editors(cx) {
            for (lang, st) in ed.read(cx).lsp_status_snapshot() {
                merged
                    .entry(lang)
                    .and_modify(|cur| {
                        if cur.command.is_empty() && !st.command.is_empty() {
                            cur.command = st.command.clone();
                        }
                        cur.running |= st.running;
                        cur.ready |= st.ready;
                        cur.format_on_save |= st.format_on_save;
                    })
                    .or_insert(st);
            }
        }
        merged
    }

    /// Effective LSP configuration for `lang`: saved `settings.json` entry if
    /// present, else catalog defaults reflected against live runtime state.
    pub(super) fn effective_lsp_config(
        &self,
        lang: &str,
        runtime: Option<&LspRuntimeStatus>,
        cx: &Context<Self>,
    ) -> SavedLspConfig {
        if let Some(saved) = cx
            .try_global::<GuiSettingsState>()
            .and_then(|s| s.saved.lsp_languages.get(lang))
            .cloned()
        {
            return saved;
        }
        let mut cfg = lsp_catalog::default_config_for(lang);
        if let Some(rt) = runtime
            && !rt.command.is_empty()
        {
            cfg.enabled = true;
            cfg.command = Some(rt.command.clone());
            cfg.format_on_save = rt.format_on_save;
        }
        cfg
    }

    pub(super) fn render_languages_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let runtime = self.merged_lsp_runtime(cx);
        let (saved_lsp_map, lsp_log_modified, lsp_log_overridden) = cx
            .try_global::<GuiSettingsState>()
            .map(|s| {
                (
                    s.saved.lsp_languages.clone(),
                    s.is_option_modified("lsp-log-on-start"),
                    s.is_option_overridden("lsp-log-on-start"),
                )
            })
            .unwrap_or_default();
        let lsp_log_on_start = cx.global::<Settings>().lsp_log_on_start();

        let running_count = runtime.values().filter(|s| s.running).count();
        let detected_count = self
            .lsp_detected_paths
            .values()
            .filter(|p| p.is_some())
            .count();

        let scan_label = if self.lsp_scanning {
            "Scanning…"
        } else {
            "Re-scan PATH"
        };

        let summary_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(p.fg)
                            .child(format!(
                                "{running_count} running · {detected_count} server binaries found on PATH"
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.fg_dim)
                            .child("Syntax highlighting uses bundled tree-sitter grammars and is always on. External LSP servers are opt-in."),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(action_button(
                        p,
                        "lsp-rescan-path",
                        scan_label,
                        ButtonStyle::Secondary,
                        |this, cx| {
                            this.trigger_lsp_path_scan(cx);
                            this.status_note = Some(StatusNote::Info(
                                "Scanning PATH for language servers…".into(),
                            ));
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(action_button(
                        p,
                        "lsp-open-log",
                        "Open *lsp-log*",
                        ButtonStyle::Secondary,
                        |_, cx| open_lsp_log_in_workspace(cx),
                        cx,
                    )),
            )
            .into_any_element();

        let lsp_log_row = setting_row(
            p,
            "Open *lsp-log* on server start",
            "Automatically show the LSP stderr split when an external language server starts.",
            lsp_log_overridden,
            lsp_log_modified.then(|| {
                reset_button(
                    p,
                    "reset-lsp-log-on-start",
                    |_, cx| reset_option_all_windows("lsp-log-on-start", cx),
                    cx,
                )
            }),
            toggle_switch(
                p,
                "toggle-lsp-log-on-start",
                lsp_log_on_start,
                |_, checked, cx| {
                    apply_option_all_windows("lsp-log-on-start", OptionValue::Bool(checked), cx);
                },
                cx,
            ),
        );

        let filter_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().child(text_input(
                self,
                p,
                FieldId::LspFilter,
                "Filter languages (e.g. rust, python, ts)…",
                None,
                cx,
            )))
            .into_any_element();

        let overview_card = section_card(
            p,
            "LSP Overview",
            vec![summary_row, lsp_log_row, filter_row],
        );

        // Build full language list: catalog order first, then any custom
        // languages configured in init.scm or settings.json.
        let mut lang_ids: Vec<String> = lsp_catalog::CATALOG
            .iter()
            .map(|s| s.id.to_string())
            .collect();
        let mut extra: BTreeSet<String> = BTreeSet::new();
        for k in runtime.keys() {
            if k != "macros-scheme" && lsp_catalog::find_spec(k).is_none() {
                extra.insert(k.clone());
            }
        }
        for k in saved_lsp_map.keys() {
            if lsp_catalog::find_spec(k).is_none() {
                extra.insert(k.clone());
            }
        }
        lang_ids.extend(extra);

        let filter_q = self
            .fields
            .get(&FieldId::LspFilter)
            .map(|f| f.text.trim().to_ascii_lowercase())
            .unwrap_or_default();

        let mut rows: Vec<AnyElement> = Vec::new();
        for lang_id in lang_ids {
            let spec = lsp_catalog::find_spec(&lang_id);
            let label = spec.map(|s| s.label).unwrap_or(&lang_id);
            let exts_text = spec
                .map(|s| {
                    s.extensions
                        .iter()
                        .map(|e| format!(".{e}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();

            if !filter_q.is_empty() {
                let cmd_preview =
                    lsp_catalog::effective_command(&lang_id, saved_lsp_map.get(&lang_id));
                let hay =
                    format!("{lang_id} {label} {exts_text} {cmd_preview}").to_ascii_lowercase();
                if !hay.contains(&filter_q) {
                    continue;
                }
            }

            rows.push(self.render_lsp_row(p, &lang_id, runtime.get(&lang_id), cx));
        }

        if rows.is_empty() {
            rows.push(
                div()
                    .py(px(6.))
                    .text_size(px(11.5))
                    .text_color(p.fg_dim)
                    .child("No languages match your filter.")
                    .into_any_element(),
            );
        }

        let servers_card = section_card(p, "Language Servers", rows);

        div()
            .flex()
            .flex_col()
            .child(overview_card)
            .child(servers_card)
            .into_any_element()
    }

    fn render_lsp_row(
        &self,
        p: &Palette,
        lang_id: &str,
        runtime: Option<&LspRuntimeStatus>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let spec = lsp_catalog::find_spec(lang_id);
        let label = spec.map(|s| s.label).unwrap_or(lang_id).to_string();
        let is_builtin = spec.is_some_and(|s| s.builtin);
        let gui_state = cx.try_global::<GuiSettingsState>();
        let is_saved = gui_state.is_some_and(|s| s.saved.lsp_languages.contains_key(lang_id));
        let overridden = gui_state.is_some_and(|s| s.is_lsp_overridden(lang_id));
        let cfg = self.effective_lsp_config(lang_id, runtime, cx);
        let cmd_str = lsp_catalog::effective_command(lang_id, Some(&cfg));
        let detected = self
            .lsp_detected_paths
            .get(lang_id)
            .and_then(|p| p.as_ref());
        let expanded = self.expanded_lsp.as_deref() == Some(lang_id);

        let exts_text = spec
            .map(|s| {
                s.extensions
                    .iter()
                    .map(|e| format!(".{e}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();

        // Status pill
        let (badge_text, badge_color): (SharedString, gpui::Hsla) =
            if runtime.is_some_and(|r| r.ready) {
                ("Running".into(), p.success)
            } else if runtime.is_some_and(|r| r.running) {
                ("Starting".into(), p.accent)
            } else if is_builtin {
                ("Built-in".into(), p.accent)
            } else if detected.is_some() {
                ("On PATH".into(), p.success)
            } else if self.lsp_scanning {
                ("Scanning…".into(), p.fg_dim)
            } else {
                ("Not found".into(), p.warning)
            };

        let status_pill = div()
            .px(px(6.))
            .py(px(1.))
            .rounded_full()
            .bg(badge_color.opacity(0.16))
            .border_1()
            .border_color(badge_color.opacity(0.4))
            .text_size(px(9.5))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(badge_color)
            .child(badge_text);

        let toggle_lang = lang_id.to_string();
        let toggle_cfg = cfg.clone();
        let expand_lang = lang_id.to_string();
        let expand_cmd = cmd_str.clone();

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .id(SharedString::from(format!("lsp-expand-{lang_id}")))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.blur_active_field(cx);
                        if this.expanded_lsp.as_deref() == Some(expand_lang.as_str()) {
                            this.expanded_lsp = None;
                        } else {
                            this.expanded_lsp = Some(expand_lang.clone());
                            this.fields.insert(
                                FieldId::LspCommand,
                                TextFieldState::new(expand_cmd.clone()),
                            );
                        }
                        cx.notify();
                    }))
                    .child(
                        gpui::svg()
                            .path(if expanded {
                                "icons/chevron-down.svg"
                            } else {
                                "icons/chevron-right.svg"
                            })
                            .size(px(12.))
                            .text_color(p.fg_muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(p.fg)
                                            .child(label),
                                    )
                                    .when(!exts_text.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(p.fg_dim)
                                                .child(exts_text),
                                        )
                                    })
                                    .child(status_pill)
                                    .when(overridden, |d| d.child(override_badge(p))),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(p.fg_dim)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(if cmd_str.is_empty() {
                                        "No command configured".to_string()
                                    } else {
                                        cmd_str.clone()
                                    }),
                            ),
                    ),
            )
            .child(toggle_switch(
                p,
                format!("lsp-toggle-{lang_id}"),
                cfg.enabled,
                move |this, checked, cx| {
                    let mut next = toggle_cfg.clone();
                    next.enabled = checked;
                    apply_lsp_all_windows(&toggle_lang, next, cx);
                    this.status_note = Some(StatusNote::Info(
                        if checked {
                            format!("Enabled LSP for {toggle_lang}")
                        } else {
                            format!("Disabled LSP for {toggle_lang}")
                        }
                        .into(),
                    ));
                    cx.notify();
                },
                cx,
            ));

        let mut container = div().w_full().flex().flex_col().child(header);

        if expanded {
            let mut details = div()
                .mt(px(8.))
                .pt(px(8.))
                .pl(px(18.))
                .border_t_1()
                .border_color(p.border.opacity(0.5))
                .flex()
                .flex_col()
                .gap(px(8.));

            // Detected path or install hint
            let info_text = if let Some(path) = detected {
                if is_builtin {
                    "Built-in in-process Steel language server.".to_string()
                } else {
                    format!("Binary detected: {}", path.display())
                }
            } else if let Some(s) = spec {
                format!("Not found on PATH — install with: {}", s.install_hint)
            } else {
                "Binary not found on PATH.".to_string()
            };
            details = details.child(
                div()
                    .text_size(px(10.5))
                    .text_color(if detected.is_some() {
                        p.fg_muted
                    } else {
                        p.warning
                    })
                    .child(info_text),
            );

            // Command editor row
            let apply_cmd_lang = lang_id.to_string();
            let apply_cmd_cfg = cfg.clone();
            details = details.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .w(px(68.))
                            .text_size(px(11.))
                            .text_color(p.fg_muted)
                            .child("Command"),
                    )
                    .child(div().flex_1().child(text_input(
                        self,
                        p,
                        FieldId::LspCommand,
                        spec.map(|s| s.default_command).unwrap_or("server --stdio"),
                        None,
                        cx,
                    )))
                    .child(action_button(
                        p,
                        format!("lsp-apply-cmd-{lang_id}"),
                        "Apply",
                        ButtonStyle::Secondary,
                        move |this, cx| {
                            let val = this
                                .fields
                                .get(&FieldId::LspCommand)
                                .map(|f| f.text.trim().to_string())
                                .unwrap_or_default();
                            let mut next = apply_cmd_cfg.clone();
                            next.command = (!val.is_empty()).then_some(val);
                            apply_lsp_all_windows(&apply_cmd_lang, next, cx);
                            this.trigger_lsp_path_scan(cx);
                            this.status_note = Some(StatusNote::Info(
                                format!("Updated server command for {apply_cmd_lang}").into(),
                            ));
                            cx.notify();
                        },
                        cx,
                    )),
            );

            // Feature toggles row
            let fos_lang = lang_id.to_string();
            let fos_cfg = cfg.clone();
            let inlay_lang = lang_id.to_string();
            let inlay_cfg = cfg.clone();
            let lens_lang = lang_id.to_string();
            let lens_cfg = cfg.clone();
            let sem_lang = lang_id.to_string();
            let sem_cfg = cfg.clone();

            details = details
                .child(setting_row(
                    p,
                    "Format on save (LSP)",
                    "Ask the language server to format the buffer before saving.",
                    false,
                    None,
                    toggle_switch(
                        p,
                        format!("lsp-fos-{lang_id}"),
                        cfg.format_on_save,
                        move |_, checked, cx| {
                            let mut next = fos_cfg.clone();
                            next.format_on_save = checked;
                            apply_lsp_all_windows(&fos_lang, next, cx);
                        },
                        cx,
                    ),
                ))
                .child(setting_row(
                    p,
                    "Inlay hints",
                    "Display inline parameter and inferred type hints.",
                    false,
                    None,
                    toggle_switch(
                        p,
                        format!("lsp-inlay-{lang_id}"),
                        cfg.inlay_hints,
                        move |_, checked, cx| {
                            let mut next = inlay_cfg.clone();
                            next.inlay_hints = checked;
                            apply_lsp_all_windows(&inlay_lang, next, cx);
                        },
                        cx,
                    ),
                ))
                .child(setting_row(
                    p,
                    "Code lens",
                    "Show server-provided actionable code lenses above declarations.",
                    false,
                    None,
                    toggle_switch(
                        p,
                        format!("lsp-lens-{lang_id}"),
                        cfg.code_lens,
                        move |_, checked, cx| {
                            let mut next = lens_cfg.clone();
                            next.code_lens = checked;
                            apply_lsp_all_windows(&lens_lang, next, cx);
                        },
                        cx,
                    ),
                ))
                .child(setting_row(
                    p,
                    "Semantic tokens",
                    "Layer server semantic highlighting over tree-sitter highlights.",
                    false,
                    None,
                    toggle_switch(
                        p,
                        format!("lsp-sem-{lang_id}"),
                        cfg.semantic_tokens,
                        move |_, checked, cx| {
                            let mut next = sem_cfg.clone();
                            next.semantic_tokens = checked;
                            apply_lsp_all_windows(&sem_lang, next, cx);
                        },
                        cx,
                    ),
                ));

            // Footer actions: Restart / Reset
            let mut actions_row = div().flex().flex_row().items_center().gap(px(6.));
            if runtime.is_some_and(|r| r.running) {
                let restart_lang = lang_id.to_string();
                actions_row = actions_row.child(action_button(
                    p,
                    format!("lsp-restart-{lang_id}"),
                    "Restart Server",
                    ButtonStyle::Secondary,
                    move |this, cx| {
                        restart_lsp_all_windows(&restart_lang, cx);
                        this.status_note = Some(StatusNote::Info(
                            format!("Restarted {restart_lang} language server").into(),
                        ));
                        cx.notify();
                    },
                    cx,
                ));
            }
            if is_saved {
                let reset_lang = lang_id.to_string();
                actions_row = actions_row.child(action_button(
                    p,
                    format!("lsp-reset-{lang_id}"),
                    "Reset to Default",
                    ButtonStyle::Secondary,
                    move |this, cx| {
                        reset_lsp_all_windows(&reset_lang, cx);
                        let def_cmd = lsp_catalog::effective_command(&reset_lang, None);
                        this.fields
                            .insert(FieldId::LspCommand, TextFieldState::new(def_cmd));
                        this.trigger_lsp_path_scan(cx);
                        this.status_note = Some(StatusNote::Info(
                            format!("Reset {reset_lang} LSP settings to default").into(),
                        ));
                        cx.notify();
                    },
                    cx,
                ));
            }
            details = details.child(actions_row);
            container = container.child(details);
        }

        container.into_any_element()
    }
}
