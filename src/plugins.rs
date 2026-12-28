//! Plugin manifest (`plugin.json`), persistence types, official catalog,
//! dependency ordering, and git/local management for the Settings → Plugins tab.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

use gpui::Global;
use serde::{Deserialize, Serialize};

use crate::script::steel_quote;
use crate::settings::OptionValue;
use crate::util::HideConsole;

/// Where a GUI-managed plugin comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PluginSource {
    Git {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        git_ref: Option<String>,
    },
    Local {
        path: String,
    },
}

/// One plugin persisted in `<config_dir>/settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPlugin {
    pub id: String,
    pub source: PluginSource,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_schema_version() -> u32 {
    1
}

/// Declared control type for a plugin configuration option.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginOptionKind {
    Bool,
    Int,
    Float,
    String,
    Enum,
    Secret,
}

impl PluginOptionKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bool" | "boolean" => Some(Self::Bool),
            "int" | "integer" => Some(Self::Int),
            "float" | "number" => Some(Self::Float),
            "string" | "str" | "text" => Some(Self::String),
            "enum" | "choice" | "select" => Some(Self::Enum),
            "secret" | "password" => Some(Self::Secret),
            _ => None,
        }
    }
}

/// One typed configuration option exposed by a plugin via `plugin.json` or
/// `(define-option …)` in Scheme.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginOptionSpec {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "type")]
    pub kind: PluginOptionKind,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub step: Option<f64>,
    #[serde(default)]
    pub section: Option<String>,
}

impl PluginOptionSpec {
    /// Convert the option's JSON `default` into an [`OptionValue`] coerced to
    /// its declared [`PluginOptionKind`].
    pub fn default_option_value(&self) -> Option<OptionValue> {
        let val = self.default.as_ref()?;
        json_to_plugin_option_value(val, self.kind)
    }
}

/// Payload delivered by the Scheme `(define-option …)` primitive.
#[derive(Debug, Clone, PartialEq)]
pub struct DefinedOption {
    pub plugin_id: String,
    pub spec: PluginOptionSpec,
}

/// One declarative tab/buffer-header icon declared in `plugin.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginIconSpec {
    /// Icon name (used by `new-buffer-menu`, `(set-buffer-icon …)`, and `manifest.icon`).
    pub name: String,
    /// Raster image path (PNG, WebP, JPEG, GIF) relative to the plugin directory.
    pub path: String,
    /// Optional light-theme image variant relative to the plugin directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<String>,
    /// Whether to apply the native 256×256 superellipse squircle mask (default: `true`).
    #[serde(default = "default_true")]
    pub squircle: bool,
    /// Major or special mode names that automatically display this icon.
    #[serde(default)]
    pub modes: Vec<String>,
    /// Buffer names or `*prefix-*` patterns that automatically display this icon.
    #[serde(default)]
    pub buffers: Vec<String>,
    /// Case-insensitive buffer name prefixes that automatically display this icon.
    #[serde(default)]
    pub buffer_prefixes: Vec<String>,
    /// File extensions (with or without leading `.`) that automatically display this icon.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Optional title-bar tab visibility tier (`"primary"`, `"companion"`, `"internal"`)
    /// applied to buffers matching this icon's `modes`, `buffers`, or `buffer_prefixes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<crate::tab_icons::PluginTabTier>,
}

/// Optional `plugin.json` manifest placed at the root of a Macros plugin repo.
/// Plugins without a manifest still work via zero-manifest fallback
/// (`entry = "<id>.scm"`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
    pub entry: Option<String>,
    /// Optional primary icon name (built-in or from `icons`) or relative image
    /// path representing this plugin in Settings → Plugins.
    pub icon: Option<String>,
    pub depends: Vec<String>,
    pub options: Vec<PluginOptionSpec>,
    /// Custom tab and buffer-header icons bundled with this plugin.
    pub icons: Vec<PluginIconSpec>,
}

impl PluginManifest {
    /// Human-friendly display name, falling back to `fallback_id`.
    pub fn display_name<'a>(&'a self, fallback_id: &'a str) -> &'a str {
        self.name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.id.as_deref().filter(|s| !s.trim().is_empty()))
            .unwrap_or(fallback_id)
    }

    /// Entry file relative to the plugin directory.
    pub fn entry_file(&self, fallback_id: &str, explicit_override: Option<&str>) -> String {
        if let Some(ov) = explicit_override.filter(|s| !s.trim().is_empty()) {
            return ov.to_string();
        }
        if let Some(e) = self.entry.as_deref().filter(|s| !s.trim().is_empty()) {
            return e.to_string();
        }
        format!("{fallback_id}.scm")
    }
}

/// Curated catalog of official `macros-app` packages.
/// Resolve the conventional `macros-*` entry-file ID for known first-party
/// repositories under `github.com/macros-app` when pasted as a Git URL.
pub fn known_plugin_id_for_url(url: &str) -> Option<&'static str> {
    match url.trim().trim_end_matches('/').trim_end_matches(".git") {
        "https://github.com/macros-app/agent-shell" => Some("macros-agent-shell"),
        "https://github.com/macros-app/email-client" => Some("macros-email-client"),
        "https://github.com/macros-app/feeds" => Some("macros-feeds"),
        "https://github.com/macros-app/k8s-dashboard" => Some("macros-k8s"),
        "https://github.com/macros-app/psql-dashboard" => Some("macros-psql-dashboard"),
        _ => None,
    }
}

/// Runtime lifecycle status for one plugin in the current session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginStatus {
    Loaded,
    Disabled,
    /// Was loaded during this session, then disabled in Settings (Steel has no
    /// general module unload, so a restart drops its bindings cleanly).
    PendingRestart,
    NotInstalled,
    Failed(String),
}

impl PluginStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Loaded => "Loaded".into(),
            Self::Disabled => "Disabled".into(),
            Self::PendingRestart => "Restart to unload".into(),
            Self::NotInstalled => "Not installed".into(),
            Self::Failed(e) => format!("Error: {e}"),
        }
    }
}

/// Process-wide GPUI global tracking installed plugin manifests, runtime load
/// statuses, and dynamically declared `(define-option …)` specs.
#[derive(Debug, Clone, Default)]
pub struct PluginRegistry {
    pub statuses: HashMap<String, PluginStatus>,
    pub manifests: HashMap<String, PluginManifest>,
    /// Options registered at runtime via `(define-option …)`, keyed by plugin id.
    pub dynamic_options: HashMap<String, Vec<PluginOptionSpec>>,
    /// Default values for plugin options (manifest + dynamic), used by Reset.
    pub option_defaults: HashMap<String, OptionValue>,
}

impl Global for PluginRegistry {}

impl PluginRegistry {
    /// Record a dynamically defined option from Scheme `(define-option …)`.
    pub fn register_dynamic_option(&mut self, defined: DefinedOption) {
        if let Some(def) = defined.spec.default_option_value() {
            self.option_defaults.insert(defined.spec.key.clone(), def);
        }
        let list = self.dynamic_options.entry(defined.plugin_id).or_default();
        if let Some(existing) = list.iter_mut().find(|o| o.key == defined.spec.key) {
            *existing = defined.spec;
        } else {
            list.push(defined.spec);
        }
    }

    /// Register a plugin's parsed manifest and seed its option defaults.
    pub fn register_manifest(&mut self, id: String, manifest: PluginManifest) {
        for opt in &manifest.options {
            if let Some(def) = opt.default_option_value() {
                self.option_defaults.entry(opt.key.clone()).or_insert(def);
            }
        }
        self.manifests.insert(id, manifest);
    }

    /// Merged list of GUI-configurable options for `plugin_id` (`plugin.json`
    /// options plus any dynamic `(define-option …)` declarations, deduplicated
    /// by key with dynamic definitions winning).
    pub fn effective_options(&self, plugin_id: &str) -> Vec<PluginOptionSpec> {
        let mut out: Vec<PluginOptionSpec> = self
            .manifests
            .get(plugin_id)
            .map(|m| m.options.clone())
            .unwrap_or_default();
        if let Some(dyn_opts) = self.dynamic_options.get(plugin_id) {
            for spec in dyn_opts {
                if let Some(existing) = out.iter_mut().find(|o| o.key == spec.key) {
                    *existing = spec.clone();
                } else {
                    out.push(spec.clone());
                }
            }
        }
        out
    }

    /// Return all dynamic plugin ids that declared options via `(define-option …)`
    /// even if not managed in `settings.json` (e.g. loaded from `init.scm`).
    pub fn extra_option_plugin_ids(&self, saved: &[SavedPlugin]) -> Vec<String> {
        let known: HashSet<&str> = saved.iter().map(|p| p.id.as_str()).collect();
        let mut ids: Vec<String> = self
            .dynamic_options
            .keys()
            .filter(|id| !known.contains(id.as_str()))
            .cloned()
            .collect();
        ids.sort();
        ids
    }
}

/// Directory where Macros clones Git plugins (`<config_dir>/packages`).
pub fn packages_dir() -> PathBuf {
    crate::runtime::config_directory().join("packages")
}

/// Derive a clean plugin id from a Git URL (matches `scheme/package.scm`).
pub fn derive_plugin_id_from_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    let last = trimmed.rsplit(['/', ':']).next().unwrap_or(trimmed);
    let base = last.strip_suffix(".git").unwrap_or(last);
    sanitize_plugin_id(base)
}

/// Derive a clean plugin id from a local folder path.
pub fn derive_plugin_id_from_path(path: &Path) -> String {
    let base = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("plugin");
    sanitize_plugin_id(base)
}

fn sanitize_plugin_id(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches(['.', '-', '_']);
    if trimmed.is_empty() {
        "plugin".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Resolve the on-disk directory of a [`SavedPlugin`].
pub fn plugin_dir(plugin: &SavedPlugin) -> PathBuf {
    match &plugin.source {
        PluginSource::Git { .. } => packages_dir().join(&plugin.id),
        PluginSource::Local { path } => PathBuf::from(crate::util::expand_tilde(path)),
    }
}

/// Read `<dir>/plugin.json` if present and valid, else return a zero-manifest
/// fallback (`entry = "<fallback_id>.scm"`).
pub fn load_manifest(dir: &Path, fallback_id: &str) -> PluginManifest {
    let path = dir.join("plugin.json");
    if let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(mut manifest) = serde_json::from_str::<PluginManifest>(&text)
    {
        if manifest.id.is_none() {
            manifest.id = Some(fallback_id.to_string());
        }
        return manifest;
    }
    PluginManifest {
        schema_version: 1,
        id: Some(fallback_id.to_string()),
        name: Some(fallback_id.to_string()),
        entry: Some(format!("{fallback_id}.scm")),
        ..Default::default()
    }
}

/// Topologically order enabled plugins according to `manifest.depends`
/// (Kahn's algorithm, preserving original order for ties). Any remaining
/// cyclic nodes are appended in their original order so nothing is silently
/// dropped.
pub fn order_plugins(
    plugins: &[SavedPlugin],
    manifests: &HashMap<String, PluginManifest>,
) -> Vec<SavedPlugin> {
    let enabled: Vec<&SavedPlugin> = plugins.iter().filter(|p| p.enabled).collect();
    let index_by_id: HashMap<&str, usize> = enabled
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id.as_str(), i))
        .collect();

    let n = enabled.len();
    let mut in_degree = vec![0usize; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (i, plugin) in enabled.iter().enumerate() {
        if let Some(m) = manifests.get(&plugin.id) {
            let mut seen_deps = HashSet::new();
            for dep in &m.depends {
                if let Some(&dep_idx) = index_by_id.get(dep.as_str())
                    && dep_idx != i
                    && seen_deps.insert(dep_idx)
                {
                    dependents[dep_idx].push(i);
                    in_degree[i] += 1;
                }
            }
        }
    }

    let mut ready: VecDeque<usize> = (0..n).filter(|&i| in_degree[i] == 0).collect();
    let mut ordered_idx = Vec::with_capacity(n);
    let mut visited = vec![false; n];

    while let Some(u) = ready.pop_front() {
        if visited[u] {
            continue;
        }
        visited[u] = true;
        ordered_idx.push(u);
        for &v in &dependents[u] {
            in_degree[v] = in_degree[v].saturating_sub(1);
            if in_degree[v] == 0 {
                ready.push_back(v);
            }
        }
    }

    for (i, &seen) in visited.iter().enumerate() {
        if !seen {
            ordered_idx.push(i);
        }
    }

    ordered_idx
        .into_iter()
        .map(|i| enabled[i].clone())
        .collect()
}

/// Convert a JSON value into an [`OptionValue`] coerced to `kind`.
pub fn json_to_plugin_option_value(
    val: &serde_json::Value,
    kind: PluginOptionKind,
) -> Option<OptionValue> {
    match kind {
        PluginOptionKind::Bool => match val {
            serde_json::Value::Bool(b) => Some(OptionValue::Bool(*b)),
            serde_json::Value::String(s) => Some(OptionValue::Bool(matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "true" | "t" | "yes" | "1" | "on"
            ))),
            serde_json::Value::Number(n) => {
                Some(OptionValue::Bool(n.as_f64().unwrap_or(0.0) != 0.0))
            }
            _ => None,
        },
        PluginOptionKind::Int => match val {
            serde_json::Value::Number(n) => n
                .as_i64()
                .or_else(|| n.as_f64().map(|f| f.round() as i64))
                .map(OptionValue::Int),
            serde_json::Value::String(s) => s.trim().parse::<i64>().ok().map(OptionValue::Int),
            _ => None,
        },
        PluginOptionKind::Float => match val {
            serde_json::Value::Number(n) => n.as_f64().map(OptionValue::Float),
            serde_json::Value::String(s) => s.trim().parse::<f64>().ok().map(OptionValue::Float),
            _ => None,
        },
        PluginOptionKind::String | PluginOptionKind::Enum => match val {
            serde_json::Value::String(s) => Some(OptionValue::Str(s.clone())),
            serde_json::Value::Number(n) => Some(OptionValue::Str(n.to_string())),
            serde_json::Value::Bool(b) => Some(OptionValue::Str(b.to_string())),
            _ => None,
        },
        PluginOptionKind::Secret => None,
    }
}

/// Build the Scheme code to load one plugin inside an [`Editor`](crate::editor::Editor).
/// Uses `package.scm`'s `pkg--load` so `*package-directory*`, doc indexing,
/// `*packages-loaded*`, and error isolation match `package-install` identically.
pub fn plugin_load_scheme(plugin: &SavedPlugin, dir: &Path, entry: &str) -> String {
    let dir_str = dir.to_string_lossy();
    let mut expr = String::new();
    if matches!(plugin.source, PluginSource::Local { .. }) {
        expr.push_str(&format!(
            "(register-macros-scheme-dir {})\n",
            steel_quote(&dir_str)
        ));
    }
    expr.push_str(&format!(
        "(pkg--load {} {} {} #f)",
        steel_quote(&plugin.id),
        steel_quote(&dir_str),
        steel_quote(entry)
    ));
    expr
}

/// Resolve a relative asset path inside a plugin directory, rejecting absolute
/// paths, parent-directory traversal, and symlinks that escape `dir`.
pub fn resolve_plugin_asset_path(dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim();
    if trimmed.is_empty() {
        return Err("asset path cannot be empty".to_string());
    }
    let rel_path = Path::new(trimmed);
    if rel_path.is_absolute() {
        return Err(format!(
            "plugin icon path must be relative to the plugin directory: {trimmed}"
        ));
    }
    for comp in rel_path.components() {
        if matches!(
            comp,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        ) {
            return Err(format!(
                "plugin icon path cannot escape the plugin directory: {trimmed}"
            ));
        }
    }
    let canon_dir = std::fs::canonicalize(dir)
        .map_err(|e| format!("cannot access plugin dir '{}': {e}", dir.display()))?;
    let candidate = dir.join(rel_path);
    let canon_target = std::fs::canonicalize(&candidate)
        .map_err(|e| format!("cannot access plugin icon '{trimmed}': {e}"))?;
    if !canon_target.starts_with(&canon_dir) {
        return Err(format!(
            "plugin icon path escapes plugin directory: {trimmed}"
        ));
    }
    Ok(canon_target)
}

fn looks_like_image_path(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains('/')
        || lower.contains('\\')
        || lower.ends_with(".png")
        || lower.ends_with(".webp")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".gif")
}

/// Register all declarative icons declared in `manifest.icons` (and a path-based
/// `manifest.icon` if provided) into the global tab icon registry.
///
/// Returns any non-fatal warning strings (e.g. a missing or invalid image file)
/// so one bad icon never prevents the plugin itself from loading.
pub fn register_manifest_icons(
    plugin_id: &str,
    dir: &Path,
    manifest: &PluginManifest,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut registered_plugin_id = false;
    let norm_plugin_id = plugin_id.trim().to_ascii_lowercase();

    for spec in &manifest.icons {
        let resolved_path = match resolve_plugin_asset_path(dir, &spec.path) {
            Ok(p) => p,
            Err(err) => {
                warnings.push(format!("plugin '{plugin_id}' icon '{}': {err}", spec.name));
                continue;
            }
        };
        let resolved_light = match spec
            .light
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(light_rel) => match resolve_plugin_asset_path(dir, light_rel) {
                Ok(p) => Some(p),
                Err(err) => {
                    warnings.push(format!(
                        "plugin '{plugin_id}' icon '{}' light variant: {err}",
                        spec.name
                    ));
                    continue;
                }
            },
            None => None,
        };
        if spec.name.trim().to_ascii_lowercase() == norm_plugin_id {
            registered_plugin_id = true;
        }
        let custom_spec = crate::tab_icons::CustomIconSpec {
            name: spec.name.clone(),
            path: resolved_path,
            light_path: resolved_light,
            squircle: spec.squircle,
            modes: spec.modes.clone(),
            buffers: spec.buffers.clone(),
            buffer_prefixes: spec.buffer_prefixes.clone(),
            extensions: spec.extensions.clone(),
            tier: spec.tier,
        };
        if let Err(err) = crate::tab_icons::register_custom_icon(custom_spec) {
            warnings.push(format!("plugin '{plugin_id}' icon '{}': {err}", spec.name));
        }
    }

    if let Some(icon_field) = manifest
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && looks_like_image_path(icon_field)
        && !registered_plugin_id
    {
        match resolve_plugin_asset_path(dir, icon_field) {
            Ok(path) => {
                let custom_spec = crate::tab_icons::CustomIconSpec {
                    name: plugin_id.to_string(),
                    path,
                    light_path: None,
                    squircle: true,
                    modes: Vec::new(),
                    buffers: Vec::new(),
                    buffer_prefixes: Vec::new(),
                    extensions: Vec::new(),
                    tier: None,
                };
                if let Err(err) = crate::tab_icons::register_custom_icon(custom_spec) {
                    warnings.push(format!("plugin '{plugin_id}' icon: {err}"));
                }
            }
            Err(err) => warnings.push(format!("plugin '{plugin_id}' icon: {err}")),
        }
    }

    warnings
}

/// Unregister all declarative icons declared by `manifest` (called when a
/// plugin is disabled or removed in Settings → Plugins).
pub fn unregister_manifest_icons(plugin_id: &str, manifest: &PluginManifest) {
    for spec in &manifest.icons {
        crate::tab_icons::unregister_custom_icon(&spec.name);
    }
    if let Some(icon_field) = manifest
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && looks_like_image_path(icon_field)
    {
        crate::tab_icons::unregister_custom_icon(plugin_id);
    }
}

/// Resolve the display [`TabIcon`](crate::tab_icons::TabIcon) for a plugin card
/// in Settings → Plugins (from `manifest.icon`, an icon named after `plugin_id`,
/// or the plugin's first declared `manifest.icons` entry).
pub fn manifest_display_icon(
    plugin_id: &str,
    manifest: &PluginManifest,
) -> Option<crate::tab_icons::TabIcon> {
    if let Some(icon_field) = manifest
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if looks_like_image_path(icon_field) {
            if let Some(icon) = crate::tab_icons::TabIcon::from_name(plugin_id) {
                return Some(icon);
            }
        } else if let Some(icon) = crate::tab_icons::TabIcon::from_name(icon_field) {
            return Some(icon);
        }
    }
    if let Some(first) = manifest.icons.first()
        && let Some(icon) = crate::tab_icons::TabIcon::from_name(&first.name)
    {
        return Some(icon);
    }
    None
}

/// Validate a plugin directory & entry file on disk before loading.
pub fn resolve_plugin_entry(
    plugin: &SavedPlugin,
    manifest: &PluginManifest,
) -> Result<(PathBuf, String), String> {
    let dir = plugin_dir(plugin);
    if !dir.is_dir() {
        return Err(format!("directory not found: {}", dir.display()));
    }
    let entry = manifest.entry_file(&plugin.id, plugin.entry.as_deref());
    let entry_path = dir.join(&entry);
    if !entry_path.is_file() {
        return Err(format!("entry file not found: {entry}"));
    }
    Ok((dir, entry))
}

/// Run a `git` subprocess off-thread and return stdout on success or first
/// stderr line on failure.
fn run_git(args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    crate::process::apply_global(&mut cmd);
    cmd.args(args).hide_console();
    let output = cmd
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("git command failed")
            .trim()
            .to_string();
        Err(first)
    }
}

fn validate_plugin_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.contains(['/', '\\']) || id == "." || id == ".." {
        return Err("invalid plugin id".to_string());
    }
    Ok(())
}

fn validate_git_arg(label: &str, value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.contains('\0') {
        return Err(format!("invalid {label}: {trimmed:?}"));
    }
    Ok(())
}

/// Clone `url` into `<packages_dir>/<id>` (if not already present) and check
/// out `git_ref` when provided. Intended to run on `background_executor()`.
pub fn clone_git_plugin(url: &str, id: &str, git_ref: Option<&str>) -> Result<PathBuf, String> {
    validate_plugin_id(id)?;
    let url = url.trim();
    validate_git_arg("git url", url)?;
    if let Some(r) = git_ref.map(str::trim).filter(|s| !s.is_empty()) {
        validate_git_arg("git ref", r)?;
    }
    let root = packages_dir();
    std::fs::create_dir_all(&root).map_err(|e| format!("cannot create packages dir: {e}"))?;
    let dir = root.join(id);
    if !dir.is_dir() {
        let dir_s = dir.to_string_lossy();
        run_git(&["clone", "--quiet", "--", url, &dir_s])?;
    }
    if let Some(r) = git_ref.map(str::trim).filter(|s| !s.is_empty()) {
        let dir_s = dir.to_string_lossy();
        run_git(&["-C", &dir_s, "fetch", "--quiet"])?;
        run_git(&["-C", &dir_s, "checkout", "--quiet", r, "--"])?;
    }
    Ok(dir)
}

/// Update an installed Git plugin in `dir`. Pinned refs fetch + checkout;
/// unpinned clones fast-forward with `git pull --ff-only`.
pub fn update_git_plugin(dir: &Path, git_ref: Option<&str>) -> Result<String, String> {
    if !dir.is_dir() {
        return Err(format!("plugin directory missing: {}", dir.display()));
    }
    let dir_s = dir.to_string_lossy();
    if let Some(r) = git_ref.map(str::trim).filter(|s| !s.is_empty()) {
        validate_git_arg("git ref", r)?;
        run_git(&["-C", &dir_s, "fetch", "--quiet"])?;
        run_git(&["-C", &dir_s, "checkout", "--quiet", r, "--"])?;
        Ok(format!("Checked out {r}"))
    } else {
        let out = run_git(&["-C", &dir_s, "pull", "--ff-only"])?;
        if out.is_empty() {
            Ok("Updated".to_string())
        } else {
            Ok(out.lines().next().unwrap_or("Updated").to_string())
        }
    }
}

/// Delete a Git-cloned plugin's directory under `<packages_dir>/<id>`.
/// Refuses to remove anything outside `packages_dir()`.
pub fn remove_git_plugin_dir(id: &str) -> Result<(), String> {
    validate_plugin_id(id)?;
    let dir = packages_dir().join(id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("failed to remove plugin dir: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_plugin_id_strips_git_and_trailing_slash() {
        assert_eq!(
            derive_plugin_id_from_url("https://github.com/macros-app/agent-shell.git"),
            "agent-shell"
        );
        assert_eq!(
            derive_plugin_id_from_url("https://github.com/user/macros-rainbow/"),
            "macros-rainbow"
        );
        assert_eq!(
            derive_plugin_id_from_url("git@github.com:user/my-plugin.git"),
            "my-plugin"
        );
    }

    #[test]
    fn load_manifest_parses_plugin_json_and_falls_back() {
        let dir = std::env::temp_dir().join(format!("macros-plugin-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Zero-manifest fallback.
        let fallback = load_manifest(&dir, "macros-demo");
        assert_eq!(fallback.display_name("macros-demo"), "macros-demo");
        assert_eq!(fallback.entry_file("macros-demo", None), "macros-demo.scm");

        // Full plugin.json.
        std::fs::write(
            dir.join("plugin.json"),
            r#"{
                "schema_version": 1,
                "id": "macros-demo",
                "name": "Demo Plugin",
                "version": "1.2.0",
                "description": "A demo plugin",
                "entry": "init.scm",
                "depends": ["core-lib"],
                "options": [
                    {
                        "key": "demo-enabled",
                        "label": "Enable Demo",
                        "type": "bool",
                        "default": true
                    },
                    {
                        "key": "demo-retries",
                        "label": "Retries",
                        "type": "int",
                        "default": 3,
                        "min": 0,
                        "max": 10
                    },
                    {
                        "key": "demo-mode",
                        "label": "Mode",
                        "type": "enum",
                        "default": "fast",
                        "choices": ["fast", "thorough"]
                    }
                ]
            }"#,
        )
        .unwrap();

        let parsed = load_manifest(&dir, "macros-demo");
        assert_eq!(parsed.display_name("macros-demo"), "Demo Plugin");
        assert_eq!(parsed.version.as_deref(), Some("1.2.0"));
        assert_eq!(parsed.entry_file("macros-demo", None), "init.scm");
        assert_eq!(parsed.depends, vec!["core-lib"]);
        assert_eq!(parsed.options.len(), 3);
        assert!(matches!(
            parsed.options[0].default_option_value(),
            Some(OptionValue::Bool(true))
        ));
        assert!(matches!(
            parsed.options[1].default_option_value(),
            Some(OptionValue::Int(3))
        ));
        assert!(matches!(
            parsed.options[2].default_option_value(),
            Some(OptionValue::Str(ref s)) if s == "fast"
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn order_plugins_respects_dependencies_and_skips_disabled() {
        let mk = |id: &str, enabled: bool| SavedPlugin {
            id: id.into(),
            source: PluginSource::Local {
                path: format!("/tmp/{id}"),
            },
            enabled,
            entry: None,
        };
        let plugins = vec![mk("app", true), mk("disabled", false), mk("base", true)];
        let mut manifests = HashMap::new();
        manifests.insert(
            "app".into(),
            PluginManifest {
                depends: vec!["base".into()],
                ..Default::default()
            },
        );
        manifests.insert("base".into(), PluginManifest::default());

        let ordered = order_plugins(&plugins, &manifests);
        let ids: Vec<&str> = ordered.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["base", "app"]);
    }

    #[test]
    fn registry_merges_manifest_and_dynamic_options() {
        let mut reg = PluginRegistry::default();
        reg.register_manifest(
            "demo".into(),
            PluginManifest {
                options: vec![PluginOptionSpec {
                    key: "demo-count".into(),
                    label: "Count".into(),
                    description: String::new(),
                    kind: PluginOptionKind::Int,
                    default: Some(serde_json::json!(5)),
                    choices: vec![],
                    min: Some(1.0),
                    max: Some(10.0),
                    step: Some(1.0),
                    section: None,
                }],
                ..Default::default()
            },
        );
        reg.register_dynamic_option(DefinedOption {
            plugin_id: "demo".into(),
            spec: PluginOptionSpec {
                key: "demo-flag".into(),
                label: "Flag".into(),
                description: "Dynamic option".into(),
                kind: PluginOptionKind::Bool,
                default: Some(serde_json::json!(true)),
                choices: vec![],
                min: None,
                max: None,
                step: None,
                section: None,
            },
        });

        let opts = reg.effective_options("demo");
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].key, "demo-count");
        assert_eq!(opts[1].key, "demo-flag");
        assert!(matches!(
            reg.option_defaults.get("demo-count"),
            Some(OptionValue::Int(5))
        ));
        assert!(matches!(
            reg.option_defaults.get("demo-flag"),
            Some(OptionValue::Bool(true))
        ));
    }

    #[test]
    fn scheme_define_option_and_option_watchers_work() {
        let (engine, _rx) = crate::script::ScriptEngine::new();
        for (idx, src) in crate::runtime::startup_scripts().iter().enumerate() {
            let (_, err) = engine.eval_collecting(src);
            let head: String = src.lines().take(3).collect::<Vec<_>>().join(" | ");
            assert!(
                err.is_none(),
                "startup script #{idx} ({head}) error: {err:?}"
            );
        }

        let (cmds, err) = engine.eval_collecting(
            r#"(define-option "demo-limit"
                 'plugin      "demo"
                 'label       "Max items"
                 'description "Maximum rows"
                 'type        "int"
                 'default     42
                 'min         1
                 'max         100
                 'step        5)"#,
        );
        assert!(err.is_none(), "unexpected error: {err:?}");
        let defined = cmds.iter().find_map(|c| match c {
            crate::script::EditorCommand::DefineOption(d) => Some(d.as_ref()),
            _ => None,
        });
        let defined = defined.expect("expected DefineOption command");
        assert_eq!(defined.plugin_id, "demo");
        assert_eq!(defined.spec.key, "demo-limit");
        assert_eq!(defined.spec.label, "Max items");
        assert_eq!(defined.spec.kind, PluginOptionKind::Int);
        assert_eq!(defined.spec.min, Some(1.0));
        assert_eq!(defined.spec.max, Some(100.0));
        assert_eq!(defined.spec.step, Some(5.0));
        assert!(matches!(
            defined.spec.default_option_value(),
            Some(OptionValue::Int(42))
        ));

        // Option watchers run when triggered with the option's updated value.
        let mut opts = HashMap::new();
        opts.insert("demo-limit".to_string(), OptionValue::Int(77));
        engine.set_options(opts);
        let (cmds, err) = engine.eval_collecting(
            r#"(define *seen* 0)
               (add-option-watcher "demo-limit" (lambda (v) (set! *seen* v)))
               (run-option-watchers "demo-limit")
               (message (number->string *seen*))"#,
        );
        assert!(err.is_none(), "unexpected error: {err:?}");
        assert!(cmds.iter().any(|c| matches!(
            c,
            crate::script::EditorCommand::Message(m) if m == "77"
        )));
    }

    #[test]
    fn clone_git_plugin_rejects_flag_injection_and_path_traversal() {
        assert!(clone_git_plugin("--upload-pack=sh", "demo", None).is_err());
        assert!(clone_git_plugin("https://example.com/a.git", "../escape", None).is_err());
        assert!(clone_git_plugin("https://example.com/a.git", "a/b", None).is_err());
        assert!(clone_git_plugin("https://example.com/a.git", "demo", Some("--detach")).is_err());
    }

    #[test]
    fn manifest_icons_parse_register_and_block_path_traversal() {
        let dir =
            std::env::temp_dir().join(format!("macros-plugin-icons-test-{}", uuid::Uuid::new_v4()));
        let assets = dir.join("assets");
        std::fs::create_dir_all(&assets).unwrap();

        let png = image::RgbaImage::from_pixel(32, 32, image::Rgba([240, 120, 40, 255]));
        png.save_with_format(assets.join("mail.png"), image::ImageFormat::Png)
            .unwrap();
        png.save_with_format(assets.join("mail-light.png"), image::ImageFormat::Png)
            .unwrap();

        let icon_name = "test-manifest-mail";
        std::fs::write(
            dir.join("plugin.json"),
            format!(
                r#"{{
                    "schema_version": 1,
                    "id": "macros-test-mail",
                    "name": "Test Mail",
                    "icon": "{icon_name}",
                    "icons": [
                        {{
                            "name": "{icon_name}",
                            "path": "assets/mail.png",
                            "light": "assets/mail-light.png",
                            "modes": ["test-mail-mode"],
                            "buffers": ["*test-mail*", "*test-mail-*"],
                            "extensions": ["testeml"],
                            "tier": "primary"
                        }},
                        {{
                            "name": "test-manifest-escape",
                            "path": "../outside.png"
                        }}
                    ]
                }}"#
            ),
        )
        .unwrap();

        let manifest = load_manifest(&dir, "macros-test-mail");
        assert_eq!(manifest.icons.len(), 2);
        assert_eq!(
            manifest.icons[0].tier,
            Some(crate::tab_icons::PluginTabTier::Primary)
        );

        let warnings = register_manifest_icons("macros-test-mail", &dir, &manifest);
        assert_eq!(
            warnings.len(),
            1,
            "expected exactly one warning for path traversal, got {warnings:?}"
        );
        assert!(warnings[0].contains("escape"));

        let registered = crate::tab_icons::TabIcon::from_name(icon_name)
            .expect("manifest icon should be registered");
        assert_eq!(
            manifest_display_icon("macros-test-mail", &manifest),
            Some(registered)
        );
        assert!(crate::tab_icons::TabIcon::from_name("test-manifest-escape").is_none());

        crate::tab_icons::unregister_custom_icon(icon_name);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scheme_define_icon_resolves_package_directory_and_emits_commands() {
        let (engine, _rx) = crate::script::ScriptEngine::new();
        for (idx, src) in crate::runtime::startup_scripts().iter().enumerate() {
            let (_, err) = engine.eval_collecting(src);
            let head: String = src.lines().take(3).collect::<Vec<_>>().join(" | ");
            assert!(
                err.is_none(),
                "startup script #{idx} ({head}) error: {err:?}"
            );
        }

        let (cmds, err) = engine.eval_collecting(
            r#"(set! *package-directory* "/tmp/my-k8s-plugin")
               (define-icon "k8s-scheme" "assets/k8s.png"
                 'light           "assets/k8s-light.png"
                 'squircle        #f
                 'modes           '("k8s-mode" "k8s-logs")
                 'buffers         '("*k8s*" "*k8s-*")
                 'buffer-prefixes '("*k8s:")
                 'extensions      '("kube" "k8s.yaml")
                 'tier            'primary)
               (set-buffer-icon "k8s-scheme")
               (set-buffer-tab-tier "companion")"#,
        );
        assert!(err.is_none(), "unexpected error: {err:?}");

        let spec = cmds
            .iter()
            .find_map(|c| match c {
                crate::script::EditorCommand::DefineTabIcon(s) => Some(s.as_ref()),
                _ => None,
            })
            .expect("expected DefineTabIcon command");
        assert_eq!(spec.name, "k8s-scheme");
        assert_eq!(
            spec.path,
            PathBuf::from("/tmp/my-k8s-plugin/assets/k8s.png")
        );
        assert_eq!(
            spec.light_path,
            Some(PathBuf::from("/tmp/my-k8s-plugin/assets/k8s-light.png"))
        );
        assert!(!spec.squircle);
        assert_eq!(spec.modes, vec!["k8s-mode", "k8s-logs"]);
        assert_eq!(spec.buffers, vec!["*k8s*", "*k8s-*"]);
        assert_eq!(spec.buffer_prefixes, vec!["*k8s:"]);
        assert_eq!(spec.extensions, vec!["kube", "k8s.yaml"]);
        assert_eq!(spec.tier, Some(crate::tab_icons::PluginTabTier::Primary));

        assert!(cmds.iter().any(|c| matches!(
            c,
            crate::script::EditorCommand::SetBufferIcon(name) if name == "k8s-scheme"
        )));
        assert!(cmds.iter().any(|c| matches!(
            c,
            crate::script::EditorCommand::SetBufferTabTier(t) if t == "companion"
        )));
    }
}
