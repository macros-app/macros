//! Plugins tab for the native Settings window: install Git/local plugins,
//! browse official Macros packages, and edit declared plugin options live.

use std::path::PathBuf;

use gpui::{AnyElement, ColorExt, Context, PathPromptOptions, SharedString, div, prelude::*, px};

use crate::gui_settings::GuiSettingsState;
use crate::plugins::{
    OFFICIAL_PLUGINS, PluginOptionKind, PluginOptionSpec, PluginRegistry, PluginSource,
    PluginStatus, SavedPlugin, derive_plugin_id_from_path, derive_plugin_id_from_url,
    load_manifest, plugin_dir,
};
use crate::settings::{OptionValue, Settings};

use super::controls::{
    ButtonStyle, DropdownItem, Palette, action_button, dropdown, number_stepper, override_badge,
    reset_button, section_card, setting_row, text_input, toggle_switch,
};
use super::{
    DropdownId, FieldId, PendingPluginInstall, SettingsWindow, StatusNote, TextFieldState,
    apply_option_all_windows, load_plugin_all_windows, remove_plugin_all_windows,
    reset_option_all_windows, save_plugins_list, set_plugin_enabled_all_windows,
};

impl SettingsWindow {
    /// Start installing a confirmed plugin (cloning Git repos off-thread, or
    /// registering a local directory immediately), then load it live across all
    /// open editor windows.
    pub(super) fn execute_pending_plugin_install(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_plugin_install.take() else {
            return;
        };
        let plugin = SavedPlugin {
            id: pending.id.clone(),
            source: pending.source.clone(),
            enabled: true,
            entry: None,
        };

        match &pending.source {
            PluginSource::Local { path } => {
                let dir = PathBuf::from(crate::util::expand_tilde(path));
                if !dir.is_dir() {
                    self.status_note = Some(StatusNote::Info(
                        format!("Local plugin directory not found: {}", dir.display()).into(),
                    ));
                    cx.notify();
                    return;
                }
                self.finish_plugin_install(plugin, cx);
            }
            PluginSource::Git { url, git_ref } => {
                let url = url.clone();
                let id = pending.id.clone();
                let git_ref = git_ref.clone();
                self.plugin_busy = Some(format!("Cloning {id}…"));
                cx.notify();

                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            crate::plugins::clone_git_plugin(&url, &id, git_ref.as_deref())
                        })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        view.plugin_busy = None;
                        match result {
                            Ok(_) => view.finish_plugin_install(plugin, cx),
                            Err(err) => {
                                view.status_note =
                                    Some(StatusNote::Info(format!("Install failed: {err}").into()));
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn finish_plugin_install(&mut self, plugin: SavedPlugin, cx: &mut Context<Self>) {
        let mut plugins = cx
            .try_global::<GuiSettingsState>()
            .map(|s| s.saved.plugins.clone())
            .unwrap_or_default();
        if let Some(existing) = plugins.iter_mut().find(|p| p.id == plugin.id) {
            *existing = plugin.clone();
        } else {
            plugins.push(plugin.clone());
        }
        save_plugins_list(plugins, cx);

        let load_res = load_plugin_all_windows(&plugin, cx);
        self.fields
            .insert(FieldId::PluginUrl, TextFieldState::default());
        self.fields
            .insert(FieldId::PluginRef, TextFieldState::default());
        self.expanded_plugin = Some(plugin.id.clone());
        self.sync_plugin_option_fields(&plugin.id, cx);

        self.status_note = Some(StatusNote::Info(
            match load_res {
                Ok(()) => format!("Installed and loaded plugin \"{}\"", plugin.id),
                Err(err) => format!("Installed \"{}\", but load reported: {err}", plugin.id),
            }
            .into(),
        ));
        cx.notify();
    }

    /// Update an installed Git plugin on a background thread and reload it.
    fn update_git_plugin_async(&mut self, plugin: SavedPlugin, cx: &mut Context<Self>) {
        let PluginSource::Git { ref git_ref, .. } = plugin.source else {
            return;
        };
        let dir = plugin_dir(&plugin);
        let git_ref = git_ref.clone();
        let id = plugin.id.clone();
        self.plugin_busy = Some(format!("Updating {id}…"));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crate::plugins::update_git_plugin(&dir, git_ref.as_deref()) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.plugin_busy = None;
                match result {
                    Ok(msg) => {
                        if plugin.enabled {
                            let _ = load_plugin_all_windows(&plugin, cx);
                        }
                        view.status_note = Some(StatusNote::Info(format!("{id}: {msg}").into()));
                    }
                    Err(err) => {
                        view.status_note = Some(StatusNote::Info(
                            format!("Update {id} failed: {err}").into(),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Prompt for a local folder using the native OS picker and stage it for
    /// trust confirmation.
    fn browse_local_plugin_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select Plugin Folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                let id = derive_plugin_id_from_path(&path);
                let display = path.to_string_lossy().to_string();
                view.pending_plugin_install = Some(PendingPluginInstall {
                    id,
                    source: PluginSource::Local { path: display },
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Queue a Git URL from the install form for trust confirmation.
    pub(super) fn stage_git_plugin_from_fields(&mut self, cx: &mut Context<Self>) {
        let url = self
            .fields
            .get(&FieldId::PluginUrl)
            .map(|f| f.text.trim().to_string())
            .unwrap_or_default();
        if url.is_empty() {
            self.status_note = Some(StatusNote::Info(
                "Enter a Git repository URL to install a plugin.".into(),
            ));
            cx.notify();
            return;
        }
        let git_ref = self
            .fields
            .get(&FieldId::PluginRef)
            .map(|f| f.text.trim().to_string())
            .filter(|s| !s.is_empty());
        let id = OFFICIAL_PLUGINS
            .iter()
            .find(|o| o.url == url.trim_end_matches(".git").trim_end_matches('/'))
            .map(|o| o.id.to_string())
            .unwrap_or_else(|| derive_plugin_id_from_url(&url));

        self.pending_plugin_install = Some(PendingPluginInstall {
            id,
            source: PluginSource::Git { url, git_ref },
        });
        cx.notify();
    }

    /// Populate text field buffers for string options of `plugin_id`.
    pub(super) fn sync_plugin_option_fields(&mut self, plugin_id: &str, cx: &Context<Self>) {
        let specs = cx
            .try_global::<PluginRegistry>()
            .map(|r| r.effective_options(plugin_id))
            .unwrap_or_default();
        let settings = cx.global::<Settings>();
        for spec in specs {
            if spec.kind == PluginOptionKind::String {
                let fid = FieldId::PluginOption(spec.key.clone());
                if self.active_field.as_ref() != Some(&fid) {
                    let cur = match settings.get_raw(&spec.key) {
                        Some(OptionValue::Str(s)) | Some(OptionValue::Symbol(s)) => s.clone(),
                        _ => spec
                            .default_option_value()
                            .and_then(|v| match v {
                                OptionValue::Str(s) => Some(s),
                                _ => None,
                            })
                            .unwrap_or_default(),
                    };
                    self.fields.insert(fid, TextFieldState::new(cur));
                }
            }
        }
    }

    pub(super) fn render_plugins_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let saved_plugins = cx
            .try_global::<GuiSettingsState>()
            .map(|s| s.saved.plugins.clone())
            .unwrap_or_default();
        let extra_ids = cx
            .try_global::<PluginRegistry>()
            .map(|r| r.extra_option_plugin_ids(&saved_plugins))
            .unwrap_or_default();

        // 1. Install Plugin card
        let mut install_rows: Vec<AnyElement> = vec![
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(div().flex_1().child(text_input(
                            self,
                            p,
                            FieldId::PluginUrl,
                            "https://github.com/user/macros-plugin",
                            None,
                            cx,
                        )))
                        .child(text_input(
                            self,
                            p,
                            FieldId::PluginRef,
                            "ref / tag (optional)",
                            Some(150.),
                            cx,
                        ))
                        .child(action_button(
                            p,
                            "plugin-install-git",
                            "Install",
                            ButtonStyle::Primary,
                            |this, cx| this.stage_git_plugin_from_fields(cx),
                            cx,
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(p.fg_dim)
                                .child("Clones into ~/.config/macros/packages and loads automatically at startup."),
                        )
                        .child(action_button(
                            p,
                            "plugin-add-local",
                            "Add Local Folder…",
                            ButtonStyle::Secondary,
                            |this, cx| this.browse_local_plugin_folder(cx),
                            cx,
                        )),
                )
                .into_any_element(),
        ];

        if let Some(ref busy) = self.plugin_busy {
            install_rows.push(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(11.5))
                    .text_color(p.accent)
                    .child(busy.clone())
                    .into_any_element(),
            );
        }

        if let Some(ref pending) = self.pending_plugin_install {
            let source_desc = match &pending.source {
                PluginSource::Git { url, git_ref } => match git_ref {
                    Some(r) => format!("{url} @ {r}"),
                    None => url.clone(),
                },
                PluginSource::Local { path } => format!("Local folder: {path}"),
            };
            install_rows.push(
                div()
                    .w_full()
                    .p(px(9.))
                    .rounded(px(6.))
                    .bg(p.warning.opacity(0.12))
                    .border_1()
                    .border_color(p.warning.opacity(0.45))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.warning)
                            .child(format!("Trust & install \"{}\"?", pending.id)),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.fg_muted)
                            .child(format!(
                                "Plugins execute Steel code inside Macros with full editor access. Source: {source_desc}"
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(action_button(
                                p,
                                "plugin-confirm-install",
                                "Confirm & Install",
                                ButtonStyle::Primary,
                                |this, cx| this.execute_pending_plugin_install(cx),
                                cx,
                            ))
                            .child(action_button(
                                p,
                                "plugin-cancel-install",
                                "Cancel",
                                ButtonStyle::Secondary,
                                |this, cx| {
                                    this.pending_plugin_install = None;
                                    cx.notify();
                                },
                                cx,
                            )),
                    )
                    .into_any_element(),
            );
        }

        let install_card = section_card(p, "Install Plugin", install_rows);

        // 2. Installed Plugins section
        let installed_rows: Vec<AnyElement> = if saved_plugins.is_empty() {
            vec![
                div()
                    .py(px(6.))
                    .text_size(px(11.5))
                    .text_color(p.fg_dim)
                    .child("No GUI-managed plugins installed yet. Install one above or pick from Official Plugins below.")
                    .into_any_element(),
            ]
        } else {
            saved_plugins
                .iter()
                .map(|plugin| self.render_installed_plugin_row(p, plugin, cx))
                .collect()
        };
        let installed_card = section_card(p, "Installed Plugins", installed_rows);

        // 3. Optional section for plugins loaded via init.scm that called (define-option …)
        let extra_card = if extra_ids.is_empty() {
            None
        } else {
            let rows: Vec<AnyElement> = extra_ids
                .iter()
                .map(|pid| self.render_init_scm_plugin_row(p, pid, cx))
                .collect();
            Some(section_card(p, "Plugin Options from init.scm", rows))
        };

        // 4. Official Plugins catalog
        let official_rows: Vec<AnyElement> = OFFICIAL_PLUGINS
            .iter()
            .map(|item| {
                let already = saved_plugins.iter().any(|sp| sp.id == item.id);
                let id = item.id;
                let url = item.url;
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(p.fg)
                                            .child(item.name),
                                    )
                                    .child(
                                        div()
                                            .px(px(5.))
                                            .py(px(0.5))
                                            .rounded(px(4.))
                                            .bg(p.control_bg)
                                            .border_1()
                                            .border_color(p.border)
                                            .text_size(px(9.5))
                                            .text_color(p.fg_muted)
                                            .child(item.launch_command),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(p.fg_dim)
                                    .child(item.description),
                            ),
                    )
                    .child(if already {
                        div()
                            .px(px(8.))
                            .py(px(3.))
                            .rounded_full()
                            .bg(p.success.opacity(0.16))
                            .border_1()
                            .border_color(p.success.opacity(0.4))
                            .text_size(px(10.5))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(p.success)
                            .child("Installed")
                            .into_any_element()
                    } else {
                        action_button(
                            p,
                            format!("official-install-{id}"),
                            "Install",
                            ButtonStyle::Secondary,
                            move |this, cx| {
                                this.pending_plugin_install = Some(PendingPluginInstall {
                                    id: id.to_string(),
                                    source: PluginSource::Git {
                                        url: url.to_string(),
                                        git_ref: None,
                                    },
                                });
                                cx.notify();
                            },
                            cx,
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let official_card = section_card(p, "Official Plugins", official_rows);

        let mut col = div()
            .flex()
            .flex_col()
            .child(install_card)
            .child(installed_card);
        if let Some(extra) = extra_card {
            col = col.child(extra);
        }
        col.child(official_card).into_any_element()
    }

    fn render_installed_plugin_row(
        &self,
        p: &Palette,
        plugin: &SavedPlugin,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let reg = cx.try_global::<PluginRegistry>();
        let manifest = reg
            .and_then(|r| r.manifests.get(&plugin.id).cloned())
            .unwrap_or_else(|| load_manifest(&plugin_dir(plugin), &plugin.id));
        let status = reg
            .and_then(|r| r.statuses.get(&plugin.id).cloned())
            .unwrap_or(if plugin.enabled {
                PluginStatus::NotInstalled
            } else {
                PluginStatus::Disabled
            });
        let options = reg
            .map(|r| r.effective_options(&plugin.id))
            .unwrap_or_else(|| manifest.options.clone());

        let display_name = manifest.display_name(&plugin.id).to_string();
        let version_badge = manifest.version.clone().or_else(|| match &plugin.source {
            PluginSource::Git { git_ref, .. } => git_ref.clone(),
            PluginSource::Local { .. } => Some("local".into()),
        });
        let source_line = match &plugin.source {
            PluginSource::Git { url, .. } => url.clone(),
            PluginSource::Local { path } => path.clone(),
        };
        let description = manifest
            .description
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(source_line);

        let status_color = match &status {
            PluginStatus::Loaded => p.success,
            PluginStatus::Disabled => p.fg_dim,
            PluginStatus::PendingRestart | PluginStatus::NotInstalled => p.warning,
            PluginStatus::Failed(_) => p.danger,
        };
        let status_pill = div()
            .px(px(6.))
            .py(px(1.))
            .rounded_full()
            .bg(status_color.opacity(0.16))
            .border_1()
            .border_color(status_color.opacity(0.4))
            .text_size(px(9.5))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(status_color)
            .child(status.label());

        let expanded = self.expanded_plugin.as_deref() == Some(plugin.id.as_str());
        let expand_id = plugin.id.clone();
        let toggle_id = plugin.id.clone();
        let remove_id = plugin.id.clone();
        let reload_plugin = plugin.clone();
        let update_plugin = plugin.clone();
        let is_git = matches!(plugin.source, PluginSource::Git { .. });
        let opt_count = options.len();

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .id(SharedString::from(format!("plugin-expand-{}", plugin.id)))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.blur_active_field(cx);
                        if this.expanded_plugin.as_deref() == Some(expand_id.as_str()) {
                            this.expanded_plugin = None;
                        } else {
                            this.expanded_plugin = Some(expand_id.clone());
                            this.sync_plugin_option_fields(&expand_id, cx);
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
                                            .child(display_name),
                                    )
                                    .when_some(version_badge, |d, ver| {
                                        d.child(
                                            div()
                                                .px(px(5.))
                                                .py(px(0.5))
                                                .rounded(px(4.))
                                                .bg(p.control_bg)
                                                .border_1()
                                                .border_color(p.border)
                                                .text_size(px(9.5))
                                                .text_color(p.fg_muted)
                                                .child(ver),
                                        )
                                    })
                                    .child(status_pill),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(p.fg_dim)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(description),
                            ),
                    ),
            )
            .child(toggle_switch(
                p,
                format!("plugin-toggle-{}", plugin.id),
                plugin.enabled,
                move |this, checked, cx| {
                    let msg = set_plugin_enabled_all_windows(&toggle_id, checked, cx);
                    this.status_note = Some(StatusNote::Info(msg.into()));
                    cx.notify();
                },
                cx,
            ));

        let mut container = div().w_full().flex().flex_col().child(header);

        if expanded {
            let mut body = div()
                .mt(px(8.))
                .pt(px(8.))
                .pl(px(18.))
                .border_t_1()
                .border_color(p.border.opacity(0.5))
                .flex()
                .flex_col()
                .gap(px(8.));

            // Plugin toolbar (Update / Reload / Remove)
            let mut toolbar = div()
                .flex()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.));
            if is_git {
                toolbar = toolbar.child(action_button(
                    p,
                    format!("plugin-update-{}", plugin.id),
                    "Update",
                    ButtonStyle::Secondary,
                    move |this, cx| this.update_git_plugin_async(update_plugin.clone(), cx),
                    cx,
                ));
            }
            if plugin.enabled {
                toolbar = toolbar.child(action_button(
                    p,
                    format!("plugin-reload-{}", plugin.id),
                    "Reload",
                    ButtonStyle::Secondary,
                    move |this, cx| {
                        let res = load_plugin_all_windows(&reload_plugin, cx);
                        this.sync_plugin_option_fields(&reload_plugin.id, cx);
                        this.status_note = Some(StatusNote::Info(
                            match res {
                                Ok(()) => format!("Reloaded \"{}\"", reload_plugin.id),
                                Err(err) => format!("Reload failed: {err}"),
                            }
                            .into(),
                        ));
                        cx.notify();
                    },
                    cx,
                ));
            }
            toolbar = toolbar.child(action_button(
                p,
                format!("plugin-remove-{}", plugin.id),
                "Remove",
                ButtonStyle::Danger,
                move |this, cx| {
                    let msg = remove_plugin_all_windows(&remove_id, cx);
                    if this.expanded_plugin.as_deref() == Some(remove_id.as_str()) {
                        this.expanded_plugin = None;
                    }
                    this.status_note = Some(StatusNote::Info(msg.into()));
                    cx.notify();
                },
                cx,
            ));
            body = body.child(toolbar);

            // Auto-generated option rows from plugin.json / (define-option …)
            if opt_count == 0 {
                body = body.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(p.fg_dim)
                        .child("This plugin does not declare GUI options. You can still configure it via init.scm."),
                );
            } else {
                for spec in &options {
                    body = body.child(self.render_plugin_option_row(p, spec, cx));
                }
            }

            container = container.child(body);
        }

        container.into_any_element()
    }

    fn render_init_scm_plugin_row(
        &self,
        p: &Palette,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options = cx
            .try_global::<PluginRegistry>()
            .map(|r| r.effective_options(plugin_id))
            .unwrap_or_default();

        let mut col = div().w_full().flex().flex_col().gap(px(8.)).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(p.fg)
                        .child(plugin_id.to_string()),
                )
                .child(override_badge(p)),
        );

        for spec in &options {
            col = col.child(self.render_plugin_option_row(p, spec, cx));
        }

        col.into_any_element()
    }

    fn render_plugin_option_row(
        &self,
        p: &Palette,
        spec: &PluginOptionSpec,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = spec.key.clone();
        let (modified, overridden) = cx
            .try_global::<GuiSettingsState>()
            .map(|s| (s.is_option_modified(&key), s.is_option_overridden(&key)))
            .unwrap_or((false, false));
        let raw_val = cx.global::<Settings>().get_raw(&key).cloned();
        let current = raw_val.clone().or_else(|| spec.default_option_value());

        let reset = modified.then(|| {
            let rk = key.clone();
            let is_str = spec.kind == PluginOptionKind::String;
            reset_button(
                p,
                format!("reset-plugin-opt-{key}"),
                move |this, cx| {
                    reset_option_all_windows(&rk, cx);
                    if is_str {
                        let def = cx
                            .global::<Settings>()
                            .get_raw(&rk)
                            .and_then(|v| match v {
                                OptionValue::Str(s) => Some(s.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        this.fields
                            .insert(FieldId::PluginOption(rk.clone()), TextFieldState::new(def));
                    }
                },
                cx,
            )
        });

        let desc = if spec.description.is_empty() {
            format!("Option `{}`", spec.key)
        } else {
            spec.description.clone()
        };

        let control: AnyElement = match spec.kind {
            PluginOptionKind::Bool => {
                let checked = current.as_ref().is_some_and(OptionValue::truthy);
                let k = key.clone();
                toggle_switch(
                    p,
                    format!("plugin-opt-bool-{key}"),
                    checked,
                    move |_, next, cx| {
                        apply_option_all_windows(&k, OptionValue::Bool(next), cx);
                    },
                    cx,
                )
            }
            PluginOptionKind::Int => {
                let cur_val = match current {
                    Some(OptionValue::Int(i)) => i,
                    Some(OptionValue::Float(f)) => f.round() as i64,
                    Some(OptionValue::Str(ref s)) => s.trim().parse().unwrap_or(0),
                    _ => 0,
                };
                let step = spec.step.map(|s| s.round() as i64).unwrap_or(1).max(1);
                let min_v = spec.min.map(|m| m.round() as i64).unwrap_or(i64::MIN);
                let max_v = spec.max.map(|m| m.round() as i64).unwrap_or(i64::MAX);
                let can_dec = cur_val > min_v;
                let can_inc = cur_val < max_v;
                let k_dec = key.clone();
                let k_inc = key.clone();
                number_stepper(
                    p,
                    &format!("plugin-opt-int-{key}"),
                    cur_val.to_string(),
                    can_dec,
                    can_inc,
                    move |_, cx| {
                        let next = (cur_val.saturating_sub(step)).max(min_v);
                        apply_option_all_windows(&k_dec, OptionValue::Int(next), cx);
                    },
                    move |_, cx| {
                        let next = (cur_val.saturating_add(step)).min(max_v);
                        apply_option_all_windows(&k_inc, OptionValue::Int(next), cx);
                    },
                    cx,
                )
            }
            PluginOptionKind::Float => {
                let cur_val = match current {
                    Some(OptionValue::Float(f)) => f,
                    Some(OptionValue::Int(i)) => i as f64,
                    Some(OptionValue::Str(ref s)) => s.trim().parse().unwrap_or(0.0),
                    _ => 0.0,
                };
                let step = spec.step.unwrap_or(0.5).max(0.05);
                let min_v = spec.min.unwrap_or(f64::NEG_INFINITY);
                let max_v = spec.max.unwrap_or(f64::INFINITY);
                let can_dec = cur_val > min_v + 1e-6;
                let can_inc = cur_val < max_v - 1e-6;
                let k_dec = key.clone();
                let k_inc = key.clone();
                number_stepper(
                    p,
                    &format!("plugin-opt-flt-{key}"),
                    format!("{cur_val:.1}"),
                    can_dec,
                    can_inc,
                    move |_, cx| {
                        let next = ((cur_val - step).max(min_v) * 100.0).round() / 100.0;
                        apply_option_all_windows(&k_dec, OptionValue::Float(next), cx);
                    },
                    move |_, cx| {
                        let next = ((cur_val + step).min(max_v) * 100.0).round() / 100.0;
                        apply_option_all_windows(&k_inc, OptionValue::Float(next), cx);
                    },
                    cx,
                )
            }
            PluginOptionKind::Enum => {
                let cur_str = match current {
                    Some(OptionValue::Str(s)) | Some(OptionValue::Symbol(s)) => s,
                    _ => spec.choices.first().cloned().unwrap_or_default(),
                };
                let items: Vec<DropdownItem> = spec
                    .choices
                    .iter()
                    .map(|c| DropdownItem {
                        value: c.clone(),
                        label: c.clone(),
                    })
                    .collect();
                let k = key.clone();
                dropdown(
                    self,
                    p,
                    DropdownId::PluginOption(key.clone()),
                    cur_str,
                    items,
                    false,
                    170.,
                    move |_, val, cx| {
                        apply_option_all_windows(&k, OptionValue::Str(val), cx);
                    },
                    cx,
                )
            }
            PluginOptionKind::String => text_input(
                self,
                p,
                FieldId::PluginOption(key.clone()),
                "Enter value…",
                Some(200.),
                cx,
            ),
            PluginOptionKind::Secret => {
                let vault_entries = cx
                    .try_global::<crate::authinfo::SecretsVault>()
                    .map(crate::authinfo::SecretsVault::entries)
                    .unwrap_or_default();
                let current_label = match raw_val {
                    Some(OptionValue::Secret(r)) => r.label(),
                    _ => "Not linked".to_string(),
                };
                let mut row = div().flex().flex_row().items_center().gap(px(6.));
                if !vault_entries.is_empty() {
                    let items: Vec<DropdownItem> = vault_entries
                        .iter()
                        .map(|e| DropdownItem {
                            value: format!("{}\t{}\t{}", e.host, e.user, e.port),
                            label: e.label(),
                        })
                        .collect();
                    let k = key.clone();
                    row = row.child(dropdown(
                        self,
                        p,
                        DropdownId::PluginSecret(key.clone()),
                        current_label,
                        items,
                        false,
                        180.,
                        move |_, encoded, cx| {
                            let mut parts = encoded.splitn(3, '\t');
                            let host = parts.next().unwrap_or("").to_string();
                            let user = parts.next().unwrap_or("").to_string();
                            let port = parts.next().unwrap_or("").to_string();
                            apply_option_all_windows(
                                &k,
                                OptionValue::Secret(crate::authinfo::SecretRef {
                                    host,
                                    user,
                                    port,
                                }),
                                cx,
                            );
                        },
                        cx,
                    ));
                } else {
                    row = row.child(
                        div()
                            .px(px(7.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .bg(p.control_bg)
                            .border_1()
                            .border_color(p.border)
                            .text_size(px(10.5))
                            .text_color(p.fg_muted)
                            .child(current_label),
                    );
                }
                let hint_host = key.clone();
                row = row.child(action_button(
                    p,
                    format!("plugin-opt-secret-manage-{key}"),
                    "Secrets…",
                    ButtonStyle::Secondary,
                    move |this, cx| {
                        this.active_tab = super::SettingsTab::Secrets;
                        this.fields
                            .entry(FieldId::SecretHost)
                            .or_insert_with(|| TextFieldState::new(hint_host.clone()));
                        this.refresh_gpg_status(cx);
                        cx.notify();
                    },
                    cx,
                ));
                row.into_any_element()
            }
        };

        setting_row(p, spec.label.clone(), desc, overridden, reset, control)
    }
}
