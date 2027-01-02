//! Persistent GUI settings (`settings.json`), built-in default snapshots, and
//! `init.scm` override tracking.
//!
//! Startup precedence (lowest → highest):
//!   1. Built-in defaults (Rust `OPTIONS` + bundled `scheme/init.scm`)
//!   2. GUI settings (`<config_dir>/settings.json`, sparse — only modified keys)
//!   3. User's `init.scm` (can override anything programmatically)
//!
//! Any setting touched while the user's `init.scm` evaluates is recorded in
//! [`UserConfigOverrides`] so the Settings GUI can display an "Overridden by
//! init.scm" badge instead of silently surprising users on restart.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{Global, WindowAppearance};
use serde::{Deserialize, Serialize};

use crate::settings::OptionValue;

pub const DEFAULT_DARK_THEME: &str = "macros-dark";
pub const DEFAULT_LIGHT_THEME: &str = "macros-light";

/// Whether an OS [`WindowAppearance`] represents a dark appearance.
pub fn is_dark_appearance(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// Appearance mode selectable in the Settings GUI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeMode {
    System,
    Light,
    #[default]
    Dark,
}

impl ThemeMode {
    pub const ALL: &'static [ThemeMode] = &[ThemeMode::System, ThemeMode::Light, ThemeMode::Dark];

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::System => "System",
            ThemeMode::Light => "Light",
            ThemeMode::Dark => "Dark",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// Top-level keyboard editing paradigm selectable in the Settings GUI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EditingMode {
    #[default]
    Emacs,
    Evil,
    Helix,
}

impl EditingMode {
    pub const ALL: &'static [EditingMode] =
        &[EditingMode::Emacs, EditingMode::Evil, EditingMode::Helix];

    pub fn label(self) -> &'static str {
        match self {
            EditingMode::Emacs => "Emacs",
            EditingMode::Evil => "Evil (Vim)",
            EditingMode::Helix => "Helix",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EditingMode::Emacs => "emacs",
            EditingMode::Evil => "evil",
            EditingMode::Helix => "helix",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "emacs" => Some(Self::Emacs),
            "evil" | "vim" => Some(Self::Evil),
            "helix" => Some(Self::Helix),
            _ => None,
        }
    }
}

fn default_true() -> bool {
    true
}

/// GUI-managed per-language LSP configuration persisted in `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedLspConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub format_on_save: bool,
    #[serde(default = "default_true")]
    pub inlay_hints: bool,
    pub code_lens: bool,
    pub semantic_tokens: bool,
}

impl Default for SavedLspConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            command: None,
            format_on_save: false,
            inlay_hints: true,
            code_lens: false,
            semantic_tokens: false,
        }
    }
}

/// Sparse GUI-managed settings persisted to `<config_dir>/settings.json`.
/// Only fields explicitly changed in the Settings UI are serialized so
/// untouched keys continue picking up future built-in default improvements.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuiSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editing_mode: Option<EditingMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme_mode: Option<ThemeMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dark_theme: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, serde_json::Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub lsp_languages: BTreeMap<String, SavedLspConfig>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<crate::plugins::SavedPlugin>,
}

impl GuiSettings {
    pub fn set_option(&mut self, key: impl Into<String>, value: &OptionValue) {
        let key = key.into();
        if key == "mode-line-position" {
            self.options.remove("mode-line");
            self.options.remove("buffer-header");
        }
        if let Some(json) = option_to_json(value) {
            self.options.insert(key, json);
        }
    }

    pub fn remove_option(&mut self, key: &str) -> bool {
        self.options.remove(key).is_some()
    }

    /// Fold legacy `buffer-header` / `mode-line` boolean options into the
    /// unified `mode-line-position` option (`"top"` or `"bottom"`).
    pub fn migrate_legacy_options(&mut self) {
        let legacy_mode_line = self
            .options
            .remove("mode-line")
            .and_then(|v| json_to_option(&v))
            .map(|v| v.truthy());
        let legacy_buffer_header = self
            .options
            .remove("buffer-header")
            .and_then(|v| json_to_option(&v))
            .map(|v| v.truthy());
        if self.options.contains_key("mode-line-position") {
            return;
        }
        let pos = match (legacy_mode_line, legacy_buffer_header) {
            (Some(true), _) | (None, Some(false)) => Some("bottom"),
            (Some(false), _) | (None, Some(true)) => Some("top"),
            (None, None) => None,
        };
        if let Some(pos) = pos {
            self.options.insert(
                "mode-line-position".to_string(),
                serde_json::Value::String(pos.to_string()),
            );
        }
    }

    pub fn has_theme_settings(&self) -> bool {
        self.theme_mode.is_some()
            || self.theme.is_some()
            || self.light_theme.is_some()
            || self.dark_theme.is_some()
    }

    /// Resolve the active [`ThemeMode`], preserving backward compatibility with
    /// legacy `settings.json` files that only set `theme`.
    pub fn effective_theme_mode(&self, builtin_theme: &str) -> ThemeMode {
        if let Some(mode) = self.theme_mode {
            return mode;
        }
        if let Some(theme) = &self.theme {
            return if crate::runtime::theme_is_light(theme) {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            };
        }
        if !builtin_theme.is_empty() && crate::runtime::theme_is_light(builtin_theme) {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        }
    }

    /// Resolve the theme used for Dark mode (or System mode when OS is Dark).
    pub fn effective_dark_theme<'a>(&'a self, builtin_theme: &'a str) -> &'a str {
        if let Some(name) = self.dark_theme.as_deref() {
            return name;
        }
        if let Some(name) = self.theme.as_deref()
            && !crate::runtime::theme_is_light(name)
        {
            return name;
        }
        if !builtin_theme.is_empty() && !crate::runtime::theme_is_light(builtin_theme) {
            return builtin_theme;
        }
        DEFAULT_DARK_THEME
    }

    /// Resolve the theme used for Light mode (or System mode when OS is Light).
    pub fn effective_light_theme<'a>(&'a self, builtin_theme: &'a str) -> &'a str {
        if let Some(name) = self.light_theme.as_deref() {
            return name;
        }
        if let Some(name) = self.theme.as_deref()
            && crate::runtime::theme_is_light(name)
        {
            return name;
        }
        if !builtin_theme.is_empty() && crate::runtime::theme_is_light(builtin_theme) {
            return builtin_theme;
        }
        DEFAULT_LIGHT_THEME
    }

    /// Resolve which theme should be active right now given OS dark/light state.
    pub fn resolve_theme<'a>(&'a self, system_is_dark: bool, builtin_theme: &'a str) -> &'a str {
        match self.effective_theme_mode(builtin_theme) {
            ThemeMode::System => {
                if system_is_dark {
                    self.effective_dark_theme(builtin_theme)
                } else {
                    self.effective_light_theme(builtin_theme)
                }
            }
            ThemeMode::Dark => self.effective_dark_theme(builtin_theme),
            ThemeMode::Light => self.effective_light_theme(builtin_theme),
        }
    }

    /// Resolve the theme to apply during startup, returning `None` if the user
    /// has not customized any theme settings in `settings.json`.
    pub fn resolve_startup_theme<'a>(
        &'a self,
        system_is_dark: bool,
        builtin_theme: &'a str,
    ) -> Option<&'a str> {
        if !self.has_theme_settings() {
            return None;
        }
        Some(self.resolve_theme(system_is_dark, builtin_theme))
    }

    pub fn is_empty(&self) -> bool {
        self.editing_mode.is_none()
            && !self.has_theme_settings()
            && self.options.is_empty()
            && self.lsp_languages.is_empty()
            && self.plugins.is_empty()
    }

    /// Whether any preference reset by "Reset GUI defaults" (everything except
    /// the installed plugin list) has been customized in `settings.json`.
    pub fn has_resettable_settings(&self) -> bool {
        self.editing_mode.is_some()
            || self.has_theme_settings()
            || !self.options.is_empty()
            || !self.lsp_languages.is_empty()
    }

    /// Iterate over saved options converted to [`OptionValue`].
    pub fn option_entries(&self) -> Vec<(String, OptionValue)> {
        self.options
            .iter()
            .filter_map(|(k, v)| json_to_option(v).map(|ov| (k.clone(), ov)))
            .collect()
    }
}

/// Which settings the user's `init.scm` explicitly touched during startup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserConfigOverrides {
    pub editing_mode: bool,
    pub theme: bool,
    pub options: HashSet<String>,
    pub lsp_languages: HashSet<String>,
}

/// Process-wide GPUI global holding the persisted GUI settings, the built-in
/// default snapshot (captured right after embedded `scheme/*.scm`), and which
/// keys the user's `init.scm` overrode.
#[derive(Debug, Clone, Default)]
pub struct GuiSettingsState {
    pub saved: GuiSettings,
    pub builtin_options: HashMap<String, OptionValue>,
    pub builtin_theme: String,
    pub user_overrides: UserConfigOverrides,
}

impl Global for GuiSettingsState {}

impl GuiSettingsState {
    pub fn is_option_overridden(&self, key: &str) -> bool {
        self.user_overrides.options.contains(key)
    }

    pub fn is_lsp_overridden(&self, lang: &str) -> bool {
        self.user_overrides.lsp_languages.contains(lang)
    }

    pub fn is_theme_overridden(&self) -> bool {
        self.user_overrides.theme
    }

    pub fn is_editing_mode_overridden(&self) -> bool {
        self.user_overrides.editing_mode
    }

    pub fn is_option_modified(&self, key: &str) -> bool {
        self.saved.options.contains_key(key)
    }

    pub fn builtin_theme_name(&self) -> &str {
        if self.builtin_theme.is_empty() {
            DEFAULT_DARK_THEME
        } else {
            &self.builtin_theme
        }
    }

    pub fn effective_theme_mode(&self) -> ThemeMode {
        self.saved.effective_theme_mode(self.builtin_theme_name())
    }

    pub fn effective_dark_theme(&self) -> &str {
        self.saved.effective_dark_theme(self.builtin_theme_name())
    }

    pub fn effective_light_theme(&self) -> &str {
        self.saved.effective_light_theme(self.builtin_theme_name())
    }

    pub fn resolve_theme(&self, system_is_dark: bool) -> &str {
        self.saved
            .resolve_theme(system_is_dark, self.builtin_theme_name())
    }
}

pub fn settings_path(config_dir: &Path) -> PathBuf {
    config_dir.join("settings.json")
}

pub fn load_from(config_dir: &Path) -> GuiSettings {
    let path = settings_path(config_dir);
    let mut cfg: GuiSettings = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    cfg.migrate_legacy_options();
    cfg
}

pub fn load() -> GuiSettings {
    load_from(&crate::runtime::config_directory())
}

pub fn save_to(config_dir: &Path, settings: &GuiSettings) -> Result<(), String> {
    let path = settings_path(config_dir);
    crate::multiplexer::write_json_atomic(&path, settings)
}

pub fn save(settings: &GuiSettings) -> Result<(), String> {
    save_to(&crate::runtime::config_directory(), settings)
}

pub fn option_to_json(val: &OptionValue) -> Option<serde_json::Value> {
    match val {
        OptionValue::Bool(b) => Some(serde_json::Value::Bool(*b)),
        OptionValue::Int(i) => Some(serde_json::Value::Number((*i).into())),
        OptionValue::Float(f) => serde_json::Number::from_f64(*f).map(serde_json::Value::Number),
        OptionValue::Str(s) | OptionValue::Symbol(s) => Some(serde_json::Value::String(
            crate::util::trim_trailing_line_breaks(s).to_string(),
        )),
        // Only the (host, user, port) reference is persisted — never the secret.
        OptionValue::Secret(r) => Some(serde_json::json!({
            "$secret": {
                "host": r.host,
                "user": r.user,
                "port": r.port,
            }
        })),
        _ => None,
    }
}

pub fn json_to_option(val: &serde_json::Value) -> Option<OptionValue> {
    match val {
        serde_json::Value::Bool(b) => Some(OptionValue::Bool(*b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(OptionValue::Int(i))
            } else {
                n.as_f64().map(OptionValue::Float)
            }
        }
        serde_json::Value::String(s) => Some(OptionValue::Str(
            crate::util::trim_trailing_line_breaks(s).to_string(),
        )),
        serde_json::Value::Object(map) => {
            let inner = map.get("$secret")?.as_object()?;
            let host = inner.get("host")?.as_str()?.to_string();
            let user = inner
                .get("user")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let port = inner
                .get("port")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Some(OptionValue::Secret(crate::authinfo::SecretRef {
                host,
                user,
                port,
            }))
        }
        _ => None,
    }
}

/// Starter template written when a user clicks "Open init.scm" and no file
/// exists yet. Keeps the file empty of active overrides so GUI settings remain
/// in effect until the user uncomments or adds forms.
pub const INIT_SCM_TEMPLATE: &str = r#";; Macros user configuration (~/.config/macros/init.scm)
;;
;; This file runs AFTER built-in defaults and Settings GUI preferences, so
;; anything you set here overrides the Settings window.
;;
;; Examples (uncomment to use):
;;   (load-theme 'macros-dark)
;;   (evil-mode)                           ; or (helix-mode)
;;   (set-option "font-family" "Lilex")
;;   (set-option "font-size" 14)
;;   (set-option "line-height" 21)
;;
;; Language server example:
;;   (lsp-language "rust"
;;     'extensions     '("rs")
;;     'command        "rust-analyzer"
;;     'format-on-save 'lsp)
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_json_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("macros-gui-settings-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let mut cfg = GuiSettings::default();
        assert!(cfg.is_empty());

        cfg.editing_mode = Some(EditingMode::Helix);
        cfg.theme = Some("macros-light".into());
        cfg.set_option("font-size", &OptionValue::Float(16.0));
        cfg.set_option("tab-width", &OptionValue::Int(2));
        cfg.set_option("word-wrap", &OptionValue::Bool(false));
        cfg.set_option("font-family", &OptionValue::Str("JetBrains Mono".into()));

        save_to(&dir, &cfg).expect("save should succeed");
        let loaded = load_from(&dir);
        assert_eq!(loaded, cfg);

        let entries: HashMap<String, OptionValue> = loaded.option_entries().into_iter().collect();
        assert!(
            matches!(entries.get("font-size"), Some(OptionValue::Float(f)) if (*f - 16.0).abs() < 1e-6)
        );
        assert!(matches!(
            entries.get("tab-width"),
            Some(OptionValue::Int(2))
        ));
        assert!(matches!(
            entries.get("word-wrap"),
            Some(OptionValue::Bool(false))
        ));
        assert!(
            matches!(entries.get("font-family"), Some(OptionValue::Str(s)) if s == "JetBrains Mono")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_settings_file_returns_empty_default() {
        let dir = std::env::temp_dir().join(format!(
            "macros-gui-settings-missing-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load_from(&dir), GuiSettings::default());
    }

    #[test]
    fn lsp_and_plugins_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "macros-gui-settings-lsp-plugins-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let mut cfg = GuiSettings::default();
        cfg.lsp_languages.insert(
            "rust".into(),
            SavedLspConfig {
                enabled: true,
                command: Some("rust-analyzer".into()),
                format_on_save: true,
                inlay_hints: true,
                code_lens: false,
                semantic_tokens: true,
            },
        );
        cfg.plugins.push(crate::plugins::SavedPlugin {
            id: "macros-feeds".into(),
            source: crate::plugins::PluginSource::Git {
                url: "https://github.com/macros-app/feeds".into(),
                git_ref: Some("v1.0.0".into()),
            },
            enabled: true,
            entry: None,
        });
        assert!(!cfg.is_empty());

        save_to(&dir, &cfg).expect("save should succeed");
        let loaded = load_from(&dir);
        assert_eq!(loaded, cfg);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn secret_ref_round_trips_without_storing_plaintext() {
        let mut cfg = GuiSettings::default();
        let secret_ref = crate::authinfo::SecretRef {
            host: "api.example.com".into(),
            user: "kyle".into(),
            port: "443".into(),
        };
        cfg.set_option("my-api-key", &OptionValue::Secret(secret_ref.clone()));

        let json_str = serde_json::to_string(&cfg).unwrap();
        assert!(json_str.contains("\"$secret\""));
        assert!(json_str.contains("api.example.com"));
        assert!(!json_str.contains("password"));

        let entries: HashMap<String, OptionValue> = cfg.option_entries().into_iter().collect();
        assert!(matches!(
            entries.get("my-api-key"),
            Some(OptionValue::Secret(r)) if r == &secret_ref
        ));
    }

    #[test]
    fn editing_mode_parse_variants() {
        assert_eq!(EditingMode::parse("emacs"), Some(EditingMode::Emacs));
        assert_eq!(EditingMode::parse("evil"), Some(EditingMode::Evil));
        assert_eq!(EditingMode::parse("vim"), Some(EditingMode::Evil));
        assert_eq!(EditingMode::parse("Helix"), Some(EditingMode::Helix));
        assert_eq!(EditingMode::parse("unknown"), None);
    }

    #[test]
    fn theme_mode_parse_and_resolution() {
        assert_eq!(ThemeMode::parse("system"), Some(ThemeMode::System));
        assert_eq!(ThemeMode::parse("auto"), Some(ThemeMode::System));
        assert_eq!(ThemeMode::parse("Light"), Some(ThemeMode::Light));
        assert_eq!(ThemeMode::parse("DARK"), Some(ThemeMode::Dark));
        assert_eq!(ThemeMode::parse("bogus"), None);

        // Empty settings do not touch startup theme and default to builtin Dark.
        let empty = GuiSettings::default();
        assert_eq!(empty.resolve_startup_theme(true, "macros-dark"), None);
        assert_eq!(empty.resolve_startup_theme(false, "macros-dark"), None);
        assert_eq!(empty.effective_theme_mode("macros-dark"), ThemeMode::Dark);
        assert_eq!(empty.effective_dark_theme("macros-dark"), "macros-dark");
        assert_eq!(empty.effective_light_theme("macros-dark"), "macros-light");

        // Legacy `theme` only -> infers Light/Dark mode and preserves value.
        let legacy_light = GuiSettings {
            theme: Some("macros-light".into()),
            ..Default::default()
        };
        assert_eq!(
            legacy_light.effective_theme_mode("macros-dark"),
            ThemeMode::Light
        );
        assert_eq!(
            legacy_light.resolve_startup_theme(true, "macros-dark"),
            Some("macros-light")
        );

        // System mode switches between dark_theme and light_theme by OS state.
        let system = GuiSettings {
            theme_mode: Some(ThemeMode::System),
            dark_theme: Some("macros-dark".into()),
            light_theme: Some("macros-light".into()),
            ..Default::default()
        };
        assert!(!system.is_empty());
        assert_eq!(
            system.resolve_startup_theme(true, "macros-dark"),
            Some("macros-dark")
        );
        assert_eq!(
            system.resolve_startup_theme(false, "macros-dark"),
            Some("macros-light")
        );

        // Round-trip serialization of theme_mode + light_theme + dark_theme.
        let json = serde_json::to_string(&system).unwrap();
        let decoded: GuiSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, system);
    }

    #[test]
    fn migrates_legacy_mode_line_and_buffer_header_options() {
        let mut cfg = GuiSettings::default();
        cfg.options
            .insert("buffer-header".into(), serde_json::Value::Bool(false));
        cfg.options
            .insert("mode-line".into(), serde_json::Value::Bool(true));
        cfg.migrate_legacy_options();
        assert!(!cfg.options.contains_key("buffer-header"));
        assert!(!cfg.options.contains_key("mode-line"));
        assert_eq!(
            cfg.options.get("mode-line-position"),
            Some(&serde_json::Value::String("bottom".into()))
        );

        let mut header_off_only = GuiSettings::default();
        header_off_only
            .options
            .insert("buffer-header".into(), serde_json::Value::Bool(false));
        header_off_only.migrate_legacy_options();
        assert_eq!(
            header_off_only.options.get("mode-line-position"),
            Some(&serde_json::Value::String("bottom".into()))
        );

        let mut mode_line_off_only = GuiSettings::default();
        mode_line_off_only
            .options
            .insert("mode-line".into(), serde_json::Value::Bool(false));
        mode_line_off_only.migrate_legacy_options();
        assert_eq!(
            mode_line_off_only.options.get("mode-line-position"),
            Some(&serde_json::Value::String("top".into()))
        );

        // Existing `mode-line-position` wins and strips legacy keys.
        let mut explicit = GuiSettings::default();
        explicit.options.insert(
            "mode-line-position".into(),
            serde_json::Value::String("top".into()),
        );
        explicit
            .options
            .insert("mode-line".into(), serde_json::Value::Bool(true));
        explicit.migrate_legacy_options();
        assert!(!explicit.options.contains_key("mode-line"));
        assert_eq!(
            explicit.options.get("mode-line-position"),
            Some(&serde_json::Value::String("top".into()))
        );
    }

    #[test]
    fn json_option_strips_trailing_line_breaks() {
        let loaded = json_to_option(&serde_json::Value::String("zone-abc\r\n".into()));
        assert!(matches!(loaded, Some(OptionValue::Str(s)) if s == "zone-abc"));

        let saved = option_to_json(&OptionValue::Str("zone-def\n".into()));
        assert_eq!(saved, Some(serde_json::Value::String("zone-def".into())));
    }
}
