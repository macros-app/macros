//! Secrets tab for the native Settings window: manages `~/.config/macros/authinfo.gpg`
//! via [`crate::authinfo`] (unlock/lock, list, reveal/copy, add/update, delete,
//! and master passphrase rotation). Plaintext secrets and master passphrases
//! live only in memory for the current session and are never persisted to
//! `settings.json`.

use gpui::{AnyElement, ClipboardItem, ColorExt, Context, SharedString, div, prelude::*, px};

use crate::authinfo::{
    AuthinfoSync, SecretEntrySummary, SecretsVault, UnlockedVault, check_gpg_available,
    default_authinfo_path, default_gpg_command, mask_secret_display, validate_secret_fields,
};
use crate::settings::Settings;

use super::controls::{
    ButtonStyle, Palette, action_button, password_input, section_card, text_input,
};
use super::{
    FieldId, SettingsWindow, StatusNote, TextFieldState, live_editors,
    sync_authinfo_all_windows_except,
};

/// Broadcast the current [`SecretsVault`] global state to every open editor's
/// ScriptEngine so Scheme packages (`secret-get`, `option-ensure`) see updates
/// immediately without re-running `gpg`.
fn sync_vault_to_editors(cx: &mut gpui::App) {
    let sync = cx
        .try_global::<SecretsVault>()
        .and_then(SecretsVault::sync_snapshot)
        .unwrap_or(AuthinfoSync::Locked);
    for ed in live_editors(cx) {
        ed.read(cx).sync_authinfo(sync.clone());
    }
    cx.refresh_windows();
}

impl SettingsWindow {
    /// Check `gpg` availability on a background thread when entering the
    /// Secrets tab.
    pub(super) fn refresh_gpg_status(&mut self, cx: &mut Context<Self>) {
        let gpg_cmd = default_gpg_command(cx.global::<Settings>());
        cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async move { check_gpg_available(&gpg_cmd) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.secrets_gpg_status = Some(status);
                cx.notify();
            });
        })
        .detach();
    }

    /// If the unlocked `authinfo.gpg` changed on disk out-of-band (e.g. edited
    /// externally via `gpg` or another Macros instance), re-decrypt it on a
    /// background thread and refresh the UI and open editors.
    pub(super) fn refresh_secrets_from_disk(&mut self, cx: &mut Context<Self>) {
        if self.secrets_busy {
            return;
        }
        let Some((path, gpg_cmd, passphrase)) = cx
            .try_global::<SecretsVault>()
            .and_then(|s| s.vault.as_ref())
            .filter(|v| v.needs_disk_reload())
            .map(|v| {
                (
                    v.path().to_path_buf(),
                    v.gpg_command().to_string(),
                    v.passphrase().to_string(),
                )
            })
        else {
            return;
        };

        let expected_path = path.clone();
        let expected_pass = passphrase.clone();
        self.secrets_busy = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { UnlockedVault::unlock(path, gpg_cmd, passphrase) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.secrets_busy = false;
                let still_same_vault = cx
                    .try_global::<SecretsVault>()
                    .and_then(|s| s.vault.as_ref())
                    .is_some_and(|v| v.path() == expected_path && v.passphrase() == expected_pass);
                if still_same_vault {
                    match result {
                        Ok(vault) => {
                            cx.default_global::<SecretsVault>().vault = Some(vault);
                            sync_vault_to_editors(cx);
                        }
                        Err(err) => {
                            view.status_note = Some(StatusNote::Info(
                                format!(
                                    "authinfo.gpg changed on disk and could not be reloaded: {err}"
                                )
                                .into(),
                            ));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Clear all sensitive in-memory input fields and revealed rows (called on
    /// Lock and when navigating away from the Secrets tab).
    pub(super) fn clear_sensitive_secret_fields(&mut self) {
        self.revealed_secret = None;
        self.secrets_show_change_pass = false;
        for id in [
            FieldId::SecretsPassphrase,
            FieldId::SecretPassword,
            FieldId::SecretsNewPassphrase,
            FieldId::SecretsConfirmPassphrase,
        ] {
            if let Some(f) = self.fields.get_mut(&id) {
                f.clear();
            }
        }
    }

    /// Unlock (or initialize) `authinfo.gpg` using `FieldId::SecretsPassphrase`.
    pub(super) fn submit_secrets_unlock(&mut self, cx: &mut Context<Self>) {
        if self.secrets_busy {
            return;
        }
        let passphrase = self
            .fields
            .get(&FieldId::SecretsPassphrase)
            .map(|f| f.text.clone())
            .unwrap_or_default();
        if passphrase.is_empty() {
            self.status_note = Some(StatusNote::Info("Enter your master passphrase.".into()));
            cx.notify();
            return;
        }
        // Clear the input field immediately so the passphrase doesn't linger.
        self.fields
            .insert(FieldId::SecretsPassphrase, TextFieldState::default());
        self.active_field = None;

        let settings = cx.global::<Settings>();
        let path = default_authinfo_path(settings);
        let gpg_cmd = default_gpg_command(settings);
        let existed = path.exists();
        self.secrets_busy = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { UnlockedVault::unlock(path, gpg_cmd, passphrase) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.secrets_busy = false;
                match result {
                    Ok(vault) => {
                        let count = vault.entries().len();
                        cx.default_global::<SecretsVault>().vault = Some(vault);
                        sync_vault_to_editors(cx);
                        view.status_note = Some(StatusNote::Info(
                            if existed {
                                format!("Unlocked authinfo.gpg ({count} entries)")
                            } else {
                                "Initialized new authinfo.gpg store — add your first secret below."
                                    .to_string()
                            }
                            .into(),
                        ));
                    }
                    Err(err) => {
                        view.status_note =
                            Some(StatusNote::Info(format!("Unlock failed: {err}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Lock the store, wiping the UI vault and every open editor's store.
    pub(super) fn lock_secrets_store(&mut self, cx: &mut Context<Self>) {
        self.clear_sensitive_secret_fields();
        sync_authinfo_all_windows_except(AuthinfoSync::Locked, None, cx);
        self.status_note = Some(StatusNote::Info(
            "Locked authinfo.gpg and cleared session memory.".into(),
        ));
        cx.notify();
    }

    /// Save (add or update) the secret entered in the Add / Update Secret form.
    pub(super) fn submit_secret_save(&mut self, cx: &mut Context<Self>) {
        if self.secrets_busy {
            return;
        }
        let host = self
            .fields
            .get(&FieldId::SecretHost)
            .map(|f| f.text.trim().to_string())
            .unwrap_or_default();
        let user = self
            .fields
            .get(&FieldId::SecretUser)
            .map(|f| f.text.trim().to_string())
            .unwrap_or_default();
        let port = self
            .fields
            .get(&FieldId::SecretPort)
            .map(|f| f.text.trim().to_string())
            .unwrap_or_default();
        let password = self
            .fields
            .get(&FieldId::SecretPassword)
            .map(|f| f.text.clone())
            .unwrap_or_default();

        if let Err(err) = validate_secret_fields(&host, &user, &port, &password) {
            self.status_note = Some(StatusNote::Info(err.into()));
            cx.notify();
            return;
        }

        let res = cx
            .try_global::<SecretsVault>()
            .is_some_and(SecretsVault::is_unlocked);
        if !res {
            self.status_note = Some(StatusNote::Info("Unlock authinfo.gpg first.".into()));
            cx.notify();
            return;
        }

        let save_result = cx.update_global::<SecretsVault, _>(|state, _| {
            let res = state
                .vault
                .as_mut()
                .ok_or_else(|| "authinfo is locked".to_string())
                .and_then(|v| v.upsert_and_save(&host, &user, &port, &password));
            if res.is_ok() {
                state.remove_session_exact(&host, &user, &port);
            }
            res
        });

        // Clear password input regardless of result.
        self.fields
            .insert(FieldId::SecretPassword, TextFieldState::default());

        match save_result {
            Ok(()) => {
                sync_vault_to_editors(cx);
                let label = SecretEntrySummary {
                    host: host.clone(),
                    user: user.clone(),
                    port: port.clone(),
                }
                .label();
                self.fields
                    .insert(FieldId::SecretHost, TextFieldState::default());
                self.fields
                    .insert(FieldId::SecretUser, TextFieldState::default());
                self.fields
                    .insert(FieldId::SecretPort, TextFieldState::default());
                self.active_field = None;
                self.status_note = Some(StatusNote::Info(format!("Saved secret {label}").into()));
            }
            Err(err) => {
                self.status_note = Some(StatusNote::Info(format!("Save failed: {err}").into()));
            }
        }
        cx.notify();
    }

    fn delete_secret_entry(&mut self, entry: SecretEntrySummary, cx: &mut Context<Self>) {
        let key = entry.reveal_key(false);
        if self.revealed_secret.as_ref() == Some(&key) {
            self.revealed_secret = None;
        }
        let res = cx.update_global::<SecretsVault, _>(|state, _| {
            state
                .vault
                .as_mut()
                .ok_or_else(|| "authinfo is locked".to_string())
                .and_then(|v| v.delete_and_save(&entry.host, &entry.user, &entry.port))
        });
        match res {
            Ok(true) => {
                sync_vault_to_editors(cx);
                self.status_note = Some(StatusNote::Info(
                    format!("Deleted secret {}", entry.label()).into(),
                ));
            }
            Ok(false) => {}
            Err(err) => {
                self.status_note = Some(StatusNote::Info(format!("Delete failed: {err}").into()));
            }
        }
        cx.notify();
    }

    /// Persist a session-only (unsaved) secret into the unlocked `authinfo.gpg`
    /// store and sync all editors.
    fn persist_session_secret(&mut self, entry: SecretEntrySummary, cx: &mut Context<Self>) {
        let key = entry.reveal_key(true);
        if self.revealed_secret.as_ref() == Some(&key) {
            self.revealed_secret = None;
        }
        let res = cx.update_global::<SecretsVault, _>(|state, _| {
            let pw = state
                .lookup_session_exact(&entry.host, &entry.user, &entry.port)
                .ok_or_else(|| "Session secret is no longer present".to_string())?;
            let vault = state
                .vault
                .as_mut()
                .ok_or_else(|| "Unlock authinfo.gpg first.".to_string())?;
            vault.upsert_and_save(&entry.host, &entry.user, &entry.port, &pw)?;
            state.remove_session_exact(&entry.host, &entry.user, &entry.port);
            Ok::<(), String>(())
        });
        match res {
            Ok(()) => {
                sync_vault_to_editors(cx);
                self.status_note = Some(StatusNote::Info(
                    format!("Saved {} to authinfo.gpg", entry.label()).into(),
                ));
            }
            Err(err) => {
                self.status_note = Some(StatusNote::Info(format!("Save failed: {err}").into()));
            }
        }
        cx.notify();
    }

    /// Drop a session-only (unsaved) secret from memory across Settings and all
    /// open editors.
    fn forget_session_secret(&mut self, entry: SecretEntrySummary, cx: &mut Context<Self>) {
        let key = entry.reveal_key(true);
        if self.revealed_secret.as_ref() == Some(&key) {
            self.revealed_secret = None;
        }
        let removed = cx.update_global::<SecretsVault, _>(|state, _| {
            state.remove_session_exact(&entry.host, &entry.user, &entry.port)
        });
        if removed {
            sync_vault_to_editors(cx);
            self.status_note = Some(StatusNote::Info(
                format!("Forgot session secret {}", entry.label()).into(),
            ));
        }
        cx.notify();
    }

    pub(super) fn submit_change_passphrase(&mut self, cx: &mut Context<Self>) {
        let p1 = self
            .fields
            .get(&FieldId::SecretsNewPassphrase)
            .map(|f| f.text.clone())
            .unwrap_or_default();
        let p2 = self
            .fields
            .get(&FieldId::SecretsConfirmPassphrase)
            .map(|f| f.text.clone())
            .unwrap_or_default();
        self.fields
            .insert(FieldId::SecretsNewPassphrase, TextFieldState::default());
        self.fields
            .insert(FieldId::SecretsConfirmPassphrase, TextFieldState::default());
        self.active_field = None;

        if p1.is_empty() {
            self.status_note = Some(StatusNote::Info("Enter a new passphrase.".into()));
            cx.notify();
            return;
        }
        if p1 != p2 {
            self.status_note = Some(StatusNote::Info("Passphrases do not match.".into()));
            cx.notify();
            return;
        }

        let res = cx.update_global::<SecretsVault, _>(|state, _| {
            state
                .vault
                .as_mut()
                .ok_or_else(|| "authinfo is locked".to_string())
                .and_then(|v| v.change_passphrase(&p1))
        });
        match res {
            Ok(()) => {
                sync_vault_to_editors(cx);
                self.secrets_show_change_pass = false;
                self.status_note = Some(StatusNote::Info(
                    "Updated master passphrase and re-encrypted authinfo.gpg.".into(),
                ));
            }
            Err(err) => {
                self.status_note = Some(StatusNote::Info(
                    format!("Passphrase change failed: {err}").into(),
                ));
            }
        }
        cx.notify();
    }

    pub(super) fn render_secrets_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let (is_unlocked, entries, session_entries, unlocked_path) = cx
            .try_global::<SecretsVault>()
            .map(|v| {
                (
                    v.is_unlocked(),
                    v.entries(),
                    v.session_entries(),
                    v.vault.as_ref().map(|u| u.path().to_path_buf()),
                )
            })
            .unwrap_or((false, Vec::new(), Vec::new(), None));
        let authinfo_path =
            unlocked_path.unwrap_or_else(|| default_authinfo_path(cx.global::<Settings>()));
        let file_exists = authinfo_path.exists();

        let gpg_err = match &self.secrets_gpg_status {
            Some(Err(e)) => Some(e.clone()),
            _ => None,
        };

        // 1. Store Status & Unlock/Lock card
        let (badge_text, badge_col) = if is_unlocked {
            (
                SharedString::from(format!("Unlocked ({})", entries.len())),
                p.success,
            )
        } else if gpg_err.is_some() {
            (SharedString::from("gpg not found"), p.danger)
        } else if file_exists {
            (SharedString::from("Locked"), p.warning)
        } else {
            (SharedString::from("Not created yet"), p.fg_dim)
        };

        let status_header = div()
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
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                gpui::svg()
                                    .path("icons/lock.svg")
                                    .size(px(13.))
                                    .text_color(if is_unlocked { p.success } else { p.fg_muted }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .child("authinfo.gpg"),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(badge_col.opacity(0.16))
                                    .border_1()
                                    .border_color(badge_col.opacity(0.4))
                                    .text_size(px(9.5))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(badge_col)
                                    .child(badge_text),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.fg_dim)
                            .child(authinfo_path.display().to_string()),
                    ),
            )
            .when(is_unlocked, |row| {
                row.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(action_button(
                            p,
                            "secrets-toggle-change-pass",
                            "Change Passphrase",
                            ButtonStyle::Secondary,
                            |this, cx| {
                                this.secrets_show_change_pass = !this.secrets_show_change_pass;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(action_button(
                            p,
                            "secrets-lock",
                            "Lock Store",
                            ButtonStyle::Danger,
                            |this, cx| this.lock_secrets_store(cx),
                            cx,
                        )),
                )
            })
            .into_any_element();

        let mut store_rows: Vec<AnyElement> = vec![status_header];

        if let Some(err) = gpg_err {
            store_rows.push(
                div()
                    .w_full()
                    .text_size(px(10.5))
                    .text_color(p.danger)
                    .child(format!(
                        "{err}. Install GnuPG (e.g. `brew install gnupg`, `apt install gnupg`, or Gpg4win) or set the `gpg-command` option in init.scm."
                    ))
                    .into_any_element(),
            );
        }

        if !is_unlocked {
            let unlock_label = if self.secrets_busy {
                "Unlocking…"
            } else if file_exists {
                "Unlock"
            } else {
                "Create Store"
            };
            store_rows.push(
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
                            .child(div().flex_1().child(password_input(
                                self,
                                p,
                                FieldId::SecretsPassphrase,
                                if file_exists {
                                    "Enter master passphrase to unlock…"
                                } else {
                                    "Choose a master passphrase for a new authinfo.gpg…"
                                },
                                None,
                                cx,
                            )))
                            .child(action_button(
                                p,
                                "secrets-unlock-submit",
                                unlock_label,
                                ButtonStyle::Primary,
                                |this, cx| this.submit_secrets_unlock(cx),
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.fg_dim)
                            .child("Master passphrases stay in memory for this session only and are never saved to settings.json."),
                    )
                    .into_any_element(),
            );
        } else if self.secrets_show_change_pass {
            store_rows.push(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1().child(password_input(
                        self,
                        p,
                        FieldId::SecretsNewPassphrase,
                        "New master passphrase",
                        None,
                        cx,
                    )))
                    .child(div().flex_1().child(password_input(
                        self,
                        p,
                        FieldId::SecretsConfirmPassphrase,
                        "Confirm passphrase",
                        None,
                        cx,
                    )))
                    .child(action_button(
                        p,
                        "secrets-save-new-pass",
                        "Update",
                        ButtonStyle::Primary,
                        |this, cx| this.submit_change_passphrase(cx),
                        cx,
                    ))
                    .into_any_element(),
            );
        }

        let store_card = section_card(p, "Encrypted Store", store_rows);

        let session_card = (!session_entries.is_empty()).then(|| {
            let rows: Vec<AnyElement> = session_entries
                .into_iter()
                .enumerate()
                .map(|(idx, entry)| self.render_session_secret_row(p, idx, entry, is_unlocked, cx))
                .collect();
            section_card(p, "Session Only (Unsaved)", rows)
        });

        if !is_unlocked {
            let hint_card = section_card(
                p,
                "How Secrets Work in Macros",
                vec![
                    div()
                        .text_size(px(11.))
                        .text_color(p.fg_muted)
                        .child("Packages and plugins ask the store via `(secret-get \"host\" \"user\")` or plugin secret options. Unlock once per session here (or with `M-x secrets-unlock`) to inspect, add, copy, or remove entries.")
                        .into_any_element(),
                ],
            );
            let mut col = div().flex().flex_col().child(store_card);
            if let Some(card) = session_card {
                col = col.child(card);
            }
            return col.child(hint_card).into_any_element();
        }

        // 2. Saved Secrets list card
        let filter_q = self
            .fields
            .get(&FieldId::SecretsFilter)
            .map(|f| f.text.trim().to_ascii_lowercase())
            .unwrap_or_default();

        let mut list_rows: Vec<AnyElement> = vec![
            div()
                .w_full()
                .child(text_input(
                    self,
                    p,
                    FieldId::SecretsFilter,
                    "Filter secrets by host, user, or port…",
                    None,
                    cx,
                ))
                .into_any_element(),
        ];

        let total_entries = entries.len();
        let filtered: Vec<SecretEntrySummary> = entries
            .into_iter()
            .filter(|e| {
                filter_q.is_empty()
                    || e.host.to_ascii_lowercase().contains(&filter_q)
                    || e.user.to_ascii_lowercase().contains(&filter_q)
                    || e.port.to_ascii_lowercase().contains(&filter_q)
            })
            .collect();
        let filtered_count = filtered.len();

        if filtered.is_empty() {
            list_rows.push(
                div()
                    .py(px(6.))
                    .text_size(px(11.5))
                    .text_color(p.fg_dim)
                    .child(if filter_q.is_empty() {
                        "No entries in authinfo.gpg yet. Add one below."
                    } else {
                        "No secrets match your filter."
                    })
                    .into_any_element(),
            );
        } else {
            for (idx, entry) in filtered.into_iter().enumerate() {
                list_rows.push(self.render_secret_entry_row(p, idx, entry, cx));
            }
        }

        let entries_title = if filter_q.is_empty() {
            "Saved Entries".to_string()
        } else {
            format!("Saved Entries ({filtered_count} of {total_entries})")
        };
        let entries_card = section_card(p, entries_title, list_rows);

        // 3. Add / Update Secret card
        let add_card = section_card(
            p,
            "Add or Update Secret",
            vec![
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
                                FieldId::SecretHost,
                                "Host / machine (e.g. api.openai.com)",
                                None,
                                cx,
                            )))
                            .child(text_input(
                                self,
                                p,
                                FieldId::SecretUser,
                                "User / login (optional)",
                                Some(150.),
                                cx,
                            ))
                            .child(text_input(
                                self,
                                p,
                                FieldId::SecretPort,
                                "Port",
                                Some(80.),
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_1().child(password_input(
                                self,
                                p,
                                FieldId::SecretPassword,
                                "Password, API key, or token",
                                None,
                                cx,
                            )))
                            .child(action_button(
                                p,
                                "secrets-save-entry",
                                "Save Secret",
                                ButtonStyle::Primary,
                                |this, cx| this.submit_secret_save(cx),
                                cx,
                            )),
                    )
                    .into_any_element(),
            ],
        );

        let mut col = div()
            .flex()
            .flex_col()
            .child(store_card)
            .child(entries_card);
        if let Some(card) = session_card {
            col = col.child(card);
        }
        col.child(add_card).into_any_element()
    }

    fn render_secret_entry_row(
        &self,
        p: &Palette,
        idx: usize,
        entry: SecretEntrySummary,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = entry.reveal_key(false);
        let is_revealed = self.revealed_secret.as_ref() == Some(&key);
        let secret_text = cx
            .try_global::<SecretsVault>()
            .and_then(|v| v.vault.as_ref())
            .and_then(|v| v.lookup_exact(&entry.host, &entry.user, &entry.port))
            .unwrap_or_default();
        let display_pw = if is_revealed {
            secret_text.clone()
        } else {
            mask_secret_display(secret_text.chars().count())
        };

        let reveal_key = key.clone();
        let copy_label = entry.label();
        let copy_secret = secret_text;
        let edit_entry = entry.clone();
        let del_entry = entry.clone();

        div()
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
                    .gap(px(2.))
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
                                    .child(entry.host.clone()),
                            )
                            .when(!entry.user.is_empty(), |d| {
                                d.child(
                                    div()
                                        .px(px(5.))
                                        .py(px(0.5))
                                        .rounded(px(4.))
                                        .bg(p.control_bg)
                                        .border_1()
                                        .border_color(p.border)
                                        .text_size(px(10.))
                                        .text_color(p.fg_muted)
                                        .child(entry.user.clone()),
                                )
                            })
                            .when(!entry.port.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(p.fg_dim)
                                        .child(format!(":{}", entry.port)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(if is_revealed { p.fg } else { p.fg_dim })
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(display_pw),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.))
                    .child(action_button(
                        p,
                        format!("secret-reveal-{idx}"),
                        if is_revealed { "Hide" } else { "Reveal" },
                        ButtonStyle::Secondary,
                        move |this, cx| {
                            if this.revealed_secret.as_ref() == Some(&reveal_key) {
                                this.revealed_secret = None;
                            } else {
                                this.revealed_secret = Some(reveal_key.clone());
                            }
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(action_button(
                        p,
                        format!("secret-copy-{idx}"),
                        "Copy",
                        ButtonStyle::Secondary,
                        move |this, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_secret.clone()));
                            this.status_note = Some(StatusNote::Info(
                                format!("Copied secret for {copy_label} to clipboard").into(),
                            ));
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(action_button(
                        p,
                        format!("secret-edit-{idx}"),
                        "Edit",
                        ButtonStyle::Secondary,
                        move |this, cx| {
                            this.fields.insert(
                                FieldId::SecretHost,
                                TextFieldState::new(edit_entry.host.clone()),
                            );
                            this.fields.insert(
                                FieldId::SecretUser,
                                TextFieldState::new(edit_entry.user.clone()),
                            );
                            this.fields.insert(
                                FieldId::SecretPort,
                                TextFieldState::new(edit_entry.port.clone()),
                            );
                            this.fields
                                .insert(FieldId::SecretPassword, TextFieldState::default());
                            this.active_field = Some(FieldId::SecretPassword);
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(action_button(
                        p,
                        format!("secret-delete-{idx}"),
                        "Delete",
                        ButtonStyle::Danger,
                        move |this, cx| this.delete_secret_entry(del_entry.clone(), cx),
                        cx,
                    )),
            )
            .into_any_element()
    }

    fn render_session_secret_row(
        &self,
        p: &Palette,
        idx: usize,
        entry: SecretEntrySummary,
        store_unlocked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = entry.reveal_key(true);
        let is_revealed = self.revealed_secret.as_ref() == Some(&key);
        let secret_text = cx
            .try_global::<SecretsVault>()
            .and_then(|v| v.lookup_session_exact(&entry.host, &entry.user, &entry.port))
            .unwrap_or_default();
        let display_pw = if is_revealed {
            secret_text.clone()
        } else {
            mask_secret_display(secret_text.chars().count())
        };

        let reveal_key = key.clone();
        let copy_label = entry.label();
        let copy_secret = secret_text;
        let save_entry = entry.clone();
        let forget_entry = entry.clone();

        div()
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
                    .gap(px(2.))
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
                                    .child(entry.host.clone()),
                            )
                            .when(!entry.user.is_empty(), |d| {
                                d.child(
                                    div()
                                        .px(px(5.))
                                        .py(px(0.5))
                                        .rounded(px(4.))
                                        .bg(p.control_bg)
                                        .border_1()
                                        .border_color(p.border)
                                        .text_size(px(10.))
                                        .text_color(p.fg_muted)
                                        .child(entry.user.clone()),
                                )
                            })
                            .when(!entry.port.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(p.fg_dim)
                                        .child(format!(":{}", entry.port)),
                                )
                            })
                            .child(
                                div()
                                    .px(px(5.))
                                    .py(px(0.5))
                                    .rounded_full()
                                    .bg(p.warning.opacity(0.16))
                                    .border_1()
                                    .border_color(p.warning.opacity(0.4))
                                    .text_size(px(9.5))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(p.warning)
                                    .child("session only"),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(if is_revealed { p.fg } else { p.fg_dim })
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(display_pw),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.))
                    .child(action_button(
                        p,
                        format!("session-secret-reveal-{idx}"),
                        if is_revealed { "Hide" } else { "Reveal" },
                        ButtonStyle::Secondary,
                        move |this, cx| {
                            if this.revealed_secret.as_ref() == Some(&reveal_key) {
                                this.revealed_secret = None;
                            } else {
                                this.revealed_secret = Some(reveal_key.clone());
                            }
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(action_button(
                        p,
                        format!("session-secret-copy-{idx}"),
                        "Copy",
                        ButtonStyle::Secondary,
                        move |this, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_secret.clone()));
                            this.status_note = Some(StatusNote::Info(
                                format!("Copied secret for {copy_label} to clipboard").into(),
                            ));
                            cx.notify();
                        },
                        cx,
                    ))
                    .when(store_unlocked, |row| {
                        row.child(action_button(
                            p,
                            format!("session-secret-save-{idx}"),
                            "Save",
                            ButtonStyle::Primary,
                            move |this, cx| this.persist_session_secret(save_entry.clone(), cx),
                            cx,
                        ))
                    })
                    .child(action_button(
                        p,
                        format!("session-secret-forget-{idx}"),
                        "Forget",
                        ButtonStyle::Danger,
                        move |this, cx| this.forget_session_secret(forget_entry.clone(), cx),
                        cx,
                    )),
            )
            .into_any_element()
    }
}
