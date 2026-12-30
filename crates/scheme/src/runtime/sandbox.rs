use std::ops::{BitOr, BitOrAssign};
use std::path::{Component, Path, PathBuf};

use crate::frontend::{SchemeError, SchemeResult};
#[cfg(feature = "json")]
use crate::stdlib::json::{JsonValue, parse_json, stringify_json};

/// Capability flags controlling what host side effects Scheme code may perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SandboxCapabilities {
    pub bits: u32,
}

impl SandboxCapabilities {
    pub const NONE: Self = Self { bits: 0 };
    pub const STANDARD_IO: Self = Self { bits: 1 << 0 };
    pub const FILE_READ: Self = Self { bits: 1 << 1 };
    pub const FILE_WRITE: Self = Self { bits: 1 << 2 };
    pub const ENVIRONMENT: Self = Self { bits: 1 << 3 };
    pub const CLOCK: Self = Self { bits: 1 << 4 };
    pub const NETWORK: Self = Self { bits: 1 << 5 };

    pub const SANDBOXED: Self = Self::NONE;
    pub const ALL: Self = Self {
        bits: Self::STANDARD_IO.bits
            | Self::FILE_READ.bits
            | Self::FILE_WRITE.bits
            | Self::ENVIRONMENT.bits
            | Self::CLOCK.bits
            | Self::NETWORK.bits,
    };

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.bits & other.bits) == other.bits
    }

    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.bits |= other.bits;
    }

    pub fn to_names(self) -> Vec<&'static str> {
        let mut names = Vec::new();
        if self.contains(Self::STANDARD_IO) {
            names.push("standardIO");
        }
        if self.contains(Self::FILE_READ) {
            names.push("fileRead");
        }
        if self.contains(Self::FILE_WRITE) {
            names.push("fileWrite");
        }
        if self.contains(Self::ENVIRONMENT) {
            names.push("environment");
        }
        if self.contains(Self::CLOCK) {
            names.push("clock");
        }
        if self.contains(Self::NETWORK) {
            names.push("network");
        }
        names
    }

    pub fn from_names(names: &[String]) -> SchemeResult<Self> {
        let mut caps = Self::NONE;
        for name in names {
            match name.as_str() {
                "standardIO" => caps.insert(Self::STANDARD_IO),
                "fileRead" => caps.insert(Self::FILE_READ),
                "fileWrite" => caps.insert(Self::FILE_WRITE),
                "environment" => caps.insert(Self::ENVIRONMENT),
                "clock" => caps.insert(Self::CLOCK),
                "network" => caps.insert(Self::NETWORK),
                "all" => caps.insert(Self::ALL),
                "none" => {}
                other => {
                    return Err(SchemeError::ffi(format!(
                        "Unknown sandbox capability '{other}'. Valid values: standardIO, fileRead, fileWrite, environment, clock, network, all, none."
                    )));
                }
            }
        }
        Ok(caps)
    }
}

impl BitOr for SandboxCapabilities {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self::Output {
        Self {
            bits: self.bits | rhs.bits,
        }
    }
}

impl BitOrAssign for SandboxCapabilities {
    fn bitor_assign(&mut self, rhs: Self) {
        self.bits |= rhs.bits;
    }
}

/// Fine-grained filesystem access rules applied alongside `FILE_READ` / `FILE_WRITE`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FilesystemPolicy {
    pub allow_read: Option<Vec<String>>,
    pub allow_write: Option<Vec<String>>,
}

impl FilesystemPolicy {
    /// Canonicalizes a path safely, expanding `~`, normalizing `..`, and resolving symlinks
    /// on the target or its nearest existing ancestor (for files not yet created).
    pub fn canonicalize_path(raw_path: &str) -> PathBuf {
        let expanded = if let Some(rest) = raw_path.strip_prefix("~/") {
            if let Ok(home) = std::env::var("HOME") {
                PathBuf::from(home).join(rest)
            } else {
                PathBuf::from(raw_path)
            }
        } else if raw_path == "~" {
            if let Ok(home) = std::env::var("HOME") {
                PathBuf::from(home)
            } else {
                PathBuf::from(raw_path)
            }
        } else {
            PathBuf::from(raw_path)
        };

        let abs = if expanded.is_absolute() {
            expanded
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("/"))
                .join(expanded)
        };

        let normalized = Self::lexically_normalize(&abs);
        if let Ok(canon) = std::fs::canonicalize(&normalized) {
            return canon;
        }

        // Resolve symlinks on the nearest existing ancestor for non-existent paths (e.g. write targets).
        let mut tail = Vec::new();
        let mut cursor = normalized.as_path();
        while !cursor.exists() {
            if let Some(name) = cursor.file_name() {
                tail.push(name.to_os_string());
            } else {
                break;
            }
            let Some(parent) = cursor.parent() else {
                break;
            };
            if parent == cursor {
                break;
            }
            cursor = parent;
        }
        let mut resolved = std::fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
        for comp in tail.into_iter().rev() {
            resolved.push(comp);
        }
        Self::lexically_normalize(&resolved)
    }

    fn lexically_normalize(path: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for comp in path.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        out
    }

    /// Returns `true` if `candidate_path` is allowed under `allowed_prefixes` (or if `None`).
    pub fn is_path_allowed(candidate_path: &str, allowed_prefixes: Option<&[String]>) -> bool {
        let Some(prefixes) = allowed_prefixes else {
            return true;
        };
        if prefixes.is_empty() {
            return false;
        }
        let target = Self::canonicalize_path(candidate_path);
        for prefix in prefixes {
            let canon_prefix = Self::canonicalize_path(prefix);
            if target == canon_prefix || target.starts_with(&canon_prefix) {
                return true;
            }
        }
        false
    }
}

/// Fine-grained environment variable allowlist applied alongside `ENVIRONMENT`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnvironmentPolicy {
    pub allow_variables: Option<Vec<String>>,
}

impl EnvironmentPolicy {
    pub fn allows(&self, name: &str) -> bool {
        match &self.allow_variables {
            None => true,
            Some(list) => list.iter().any(|v| v == name),
        }
    }
}

/// Fine-grained module loading rules for `(require ...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModulePolicy {
    pub allow_virtual: bool,
    pub allow_filesystem: bool,
    pub allowed: Option<Vec<String>>,
    pub search_paths: Option<Vec<String>>,
}

impl Default for ModulePolicy {
    fn default() -> Self {
        Self {
            allow_virtual: true,
            allow_filesystem: true,
            allowed: None,
            search_paths: None,
        }
    }
}

impl ModulePolicy {
    pub fn allows_module_name(&self, name: &str) -> bool {
        match &self.allowed {
            None => true,
            Some(list) => list.iter().any(|m| m == name),
        }
    }
}

/// Fine-grained outbound HTTP/HTTPS rules applied alongside `NETWORK`.
/// Enforced on both initial requests and HTTP redirects to prevent SSRF bypasses.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkPolicy {
    pub allow_hosts: Option<Vec<String>>,
    pub allow_schemes: Vec<String>,
    pub max_response_bytes: Option<usize>,
    pub timeout_seconds: f64,
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self {
            allow_hosts: None,
            allow_schemes: vec!["https".to_string(), "http".to_string()],
            max_response_bytes: Some(10 * 1024 * 1024),
            timeout_seconds: 30.0,
        }
    }
}

impl NetworkPolicy {
    pub fn allows_url(&self, url: &str) -> bool {
        let Some((scheme, rest)) = url.split_once("://") else {
            return false;
        };
        let scheme_lc = scheme.to_ascii_lowercase();
        if !self
            .allow_schemes
            .iter()
            .any(|s| s.eq_ignore_ascii_case(&scheme_lc))
        {
            return false;
        }
        let Some(allow_hosts) = &self.allow_hosts else {
            return true;
        };
        if allow_hosts.is_empty() {
            return false;
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        let host = if host_port.starts_with('[') {
            host_port
                .split(']')
                .next()
                .map(|s| s.trim_start_matches('['))
                .unwrap_or("")
        } else {
            host_port.split(':').next().unwrap_or("")
        };
        if host.is_empty() {
            return false;
        }
        let host_lc = host.to_ascii_lowercase();
        for pattern in allow_hosts {
            let p = pattern.to_ascii_lowercase();
            if p == "*" || p == host_lc {
                return true;
            }
            if let Some(suffix) = p.strip_prefix('*')
                && suffix.starts_with('.')
                && host_lc.ends_with(suffix)
                && host_lc.len() > suffix.len()
            {
                return true;
            }
        }
        false
    }
}

/// Resource, capability, and fine-grained permission policy enforced by the VM and GC heap.
#[derive(Debug, Clone, PartialEq)]
pub struct SandboxConfig {
    pub instruction_limit: Option<usize>,
    pub max_heap_bytes: Option<usize>,
    pub max_call_depth: usize,
    pub capabilities: SandboxCapabilities,
    pub filesystem: FilesystemPolicy,
    pub environment: EnvironmentPolicy,
    pub modules: ModulePolicy,
    pub network: NetworkPolicy,
}

impl Default for SandboxConfig {
    /// Deny-by-default: no host capabilities. This is the security invariant for any
    /// embedding that constructs a configuration without stating its intent — use
    /// [`SandboxConfig::strict`] for resource bounds or [`SandboxConfig::unrestricted`]
    /// for fully trusted scripts.
    fn default() -> Self {
        Self {
            instruction_limit: None,
            max_heap_bytes: None,
            max_call_depth: 4096,
            capabilities: SandboxCapabilities::SANDBOXED,
            filesystem: FilesystemPolicy::default(),
            environment: EnvironmentPolicy::default(),
            modules: ModulePolicy::default(),
            network: NetworkPolicy::default(),
        }
    }
}

impl SandboxConfig {
    /// Strict sandbox preset suitable for evaluating untrusted scripts (deny-by-default capabilities).
    pub fn strict(
        instruction_limit: usize,
        max_heap_bytes: usize,
        max_call_depth: usize,
        capabilities: SandboxCapabilities,
    ) -> Self {
        Self {
            instruction_limit: Some(instruction_limit),
            max_heap_bytes: Some(max_heap_bytes),
            max_call_depth,
            capabilities,
            filesystem: FilesystemPolicy::default(),
            environment: EnvironmentPolicy::default(),
            modules: ModulePolicy {
                allow_virtual: true,
                allow_filesystem: false,
                allowed: None,
                search_paths: None,
            },
            network: NetworkPolicy {
                allow_hosts: None,
                allow_schemes: vec!["https".to_string()],
                max_response_bytes: Some(10 * 1024 * 1024),
                timeout_seconds: 30.0,
            },
        }
    }

    /// Full-authority preset for **trusted** host scripts (file, network, environment,
    /// clock, stdio; no resource limits). This was the historical `Default`; it must be
    /// requested explicitly so an embedding can never fail open by accident.
    pub fn unrestricted() -> Self {
        Self {
            instruction_limit: None,
            max_heap_bytes: None,
            max_call_depth: 4096,
            capabilities: SandboxCapabilities::ALL,
            filesystem: FilesystemPolicy::default(),
            environment: EnvironmentPolicy::default(),
            modules: ModulePolicy::default(),
            network: NetworkPolicy::default(),
        }
    }

    /// Decodes a declarative sandbox policy from a JSON string.
    /// Security default: any omitted `"capabilities"` field defaults to `SANDBOXED` (`[]`, deny-by-default).
    #[cfg(feature = "json")]
    pub fn from_json(json_str: &str) -> SchemeResult<Self> {
        let val = parse_json(json_str)
            .map_err(|e| SchemeError::ffi(format!("Invalid sandbox policy JSON: {e}")))?;
        let JsonValue::Object(obj) = val else {
            return Err(SchemeError::ffi("Sandbox policy JSON must be an object"));
        };

        let get_str_array =
            |map: &[(String, JsonValue)], key: &str| -> SchemeResult<Option<Vec<String>>> {
                let Some((_, v)) = map.iter().find(|(k, _)| k == key) else {
                    return Ok(None);
                };
                match v {
                    JsonValue::Null => Ok(None),
                    JsonValue::Array(items) => {
                        let mut out = Vec::with_capacity(items.len());
                        for item in items {
                            if let JsonValue::String(s) = item {
                                out.push(s.clone());
                            } else {
                                return Err(SchemeError::ffi(format!(
                                    "Sandbox JSON '{key}' elements must be strings"
                                )));
                            }
                        }
                        Ok(Some(out))
                    }
                    _ => Err(SchemeError::ffi(format!(
                        "Sandbox JSON '{key}' must be an array of strings"
                    ))),
                }
            };

        let get_opt_usize =
            |map: &[(String, JsonValue)], key: &str| -> SchemeResult<Option<usize>> {
                let Some((_, v)) = map.iter().find(|(k, _)| k == key) else {
                    return Ok(None);
                };
                match v {
                    JsonValue::Null => Ok(None),
                    JsonValue::Int(n) if *n >= 0 => Ok(Some(*n as usize)),
                    _ => Err(SchemeError::ffi(format!(
                        "Sandbox JSON '{key}' must be a non-negative integer"
                    ))),
                }
            };

        let instruction_limit = get_opt_usize(&obj, "instructionLimit")?;
        let max_heap_bytes = get_opt_usize(&obj, "maxHeapBytes")?;
        let max_call_depth = get_opt_usize(&obj, "maxCallDepth")?.unwrap_or(1024);
        if max_call_depth == 0 {
            return Err(SchemeError::ffi("maxCallDepth must be positive"));
        }

        let capabilities = match get_str_array(&obj, "capabilities")? {
            Some(names) => SandboxCapabilities::from_names(&names)?,
            None => SandboxCapabilities::SANDBOXED,
        };

        let filesystem = if let Some((_, JsonValue::Object(fs_obj))) =
            obj.iter().find(|(k, _)| k == "filesystem")
        {
            FilesystemPolicy {
                allow_read: get_str_array(fs_obj, "allowRead")?,
                allow_write: get_str_array(fs_obj, "allowWrite")?,
            }
        } else {
            FilesystemPolicy::default()
        };

        let environment = if let Some((_, JsonValue::Object(env_obj))) =
            obj.iter().find(|(k, _)| k == "environment")
        {
            EnvironmentPolicy {
                allow_variables: get_str_array(env_obj, "allowVariables")?,
            }
        } else {
            EnvironmentPolicy::default()
        };

        let modules = if let Some((_, JsonValue::Object(mod_obj))) =
            obj.iter().find(|(k, _)| k == "modules")
        {
            let allow_virtual = mod_obj
                .iter()
                .find(|(k, _)| k == "allowVirtual")
                .and_then(|(_, v)| match v {
                    JsonValue::Bool(b) => Some(*b),
                    _ => None,
                })
                .unwrap_or(true);
            let allow_filesystem = mod_obj
                .iter()
                .find(|(k, _)| k == "allowFilesystem")
                .and_then(|(_, v)| match v {
                    JsonValue::Bool(b) => Some(*b),
                    _ => None,
                })
                .unwrap_or(false);
            ModulePolicy {
                allow_virtual,
                allow_filesystem,
                allowed: get_str_array(mod_obj, "allowed")?,
                search_paths: get_str_array(mod_obj, "searchPaths")?,
            }
        } else {
            ModulePolicy {
                allow_virtual: true,
                allow_filesystem: capabilities.contains(SandboxCapabilities::FILE_READ),
                allowed: None,
                search_paths: None,
            }
        };

        let network = if let Some((_, JsonValue::Object(net_obj))) =
            obj.iter().find(|(k, _)| k == "network")
        {
            let allow_hosts = get_str_array(net_obj, "allowHosts")?;
            let allow_schemes = get_str_array(net_obj, "allowSchemes")?
                .unwrap_or_else(|| vec!["https".to_string()]);
            let max_response_bytes = match net_obj.iter().find(|(k, _)| k == "maxResponseBytes") {
                None => Some(10 * 1024 * 1024),
                Some((_, JsonValue::Null)) => None,
                Some((_, JsonValue::Int(n))) if *n >= 0 => Some(*n as usize),
                _ => {
                    return Err(SchemeError::ffi(
                        "maxResponseBytes must be a non-negative integer",
                    ));
                }
            };
            let timeout_seconds = match net_obj.iter().find(|(k, _)| k == "timeoutSeconds") {
                None => 30.0,
                Some((_, JsonValue::Float(f))) if *f > 0.0 => *f,
                Some((_, JsonValue::Int(n))) if *n > 0 => *n as f64,
                _ => {
                    return Err(SchemeError::ffi("timeoutSeconds must be positive"));
                }
            };
            NetworkPolicy {
                allow_hosts,
                allow_schemes,
                max_response_bytes,
                timeout_seconds,
            }
        } else {
            NetworkPolicy {
                allow_hosts: None,
                allow_schemes: vec!["https".to_string()],
                max_response_bytes: Some(10 * 1024 * 1024),
                timeout_seconds: 30.0,
            }
        };

        Ok(Self {
            instruction_limit,
            max_heap_bytes,
            max_call_depth,
            capabilities,
            filesystem,
            environment,
            modules,
            network,
        })
    }

    #[cfg(feature = "json")]
    pub fn from_file(path: impl AsRef<Path>) -> SchemeResult<Self> {
        let text = std::fs::read_to_string(path.as_ref())
            .map_err(|e| SchemeError::ffi(format!("Failed to read sandbox policy file: {e}")))?;
        Self::from_json(&text)
    }

    #[cfg(feature = "json")]
    pub fn to_json(&self, pretty: bool) -> String {
        let opt_str_arr = |v: &Option<Vec<String>>| -> JsonValue {
            match v {
                None => JsonValue::Null,
                Some(items) => {
                    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
                }
            }
        };

        let mut root = Vec::new();
        root.push((
            "capabilities".to_string(),
            JsonValue::Array(
                self.capabilities
                    .to_names()
                    .into_iter()
                    .map(|s| JsonValue::String(s.to_string()))
                    .collect(),
            ),
        ));
        root.push((
            "environment".to_string(),
            JsonValue::Object(vec![(
                "allowVariables".to_string(),
                opt_str_arr(&self.environment.allow_variables),
            )]),
        ));
        root.push((
            "filesystem".to_string(),
            JsonValue::Object(vec![
                (
                    "allowRead".to_string(),
                    opt_str_arr(&self.filesystem.allow_read),
                ),
                (
                    "allowWrite".to_string(),
                    opt_str_arr(&self.filesystem.allow_write),
                ),
            ]),
        ));
        if let Some(lim) = self.instruction_limit {
            root.push(("instructionLimit".to_string(), JsonValue::Int(lim as i64)));
        }
        root.push((
            "maxCallDepth".to_string(),
            JsonValue::Int(self.max_call_depth as i64),
        ));
        if let Some(heap) = self.max_heap_bytes {
            root.push(("maxHeapBytes".to_string(), JsonValue::Int(heap as i64)));
        }
        root.push((
            "modules".to_string(),
            JsonValue::Object(vec![
                (
                    "allowFilesystem".to_string(),
                    JsonValue::Bool(self.modules.allow_filesystem),
                ),
                (
                    "allowVirtual".to_string(),
                    JsonValue::Bool(self.modules.allow_virtual),
                ),
                ("allowed".to_string(), opt_str_arr(&self.modules.allowed)),
                (
                    "searchPaths".to_string(),
                    opt_str_arr(&self.modules.search_paths),
                ),
            ]),
        ));
        root.push((
            "network".to_string(),
            JsonValue::Object(vec![
                (
                    "allowHosts".to_string(),
                    opt_str_arr(&self.network.allow_hosts),
                ),
                (
                    "allowSchemes".to_string(),
                    JsonValue::Array(
                        self.network
                            .allow_schemes
                            .iter()
                            .cloned()
                            .map(JsonValue::String)
                            .collect(),
                    ),
                ),
                (
                    "maxResponseBytes".to_string(),
                    match self.network.max_response_bytes {
                        Some(n) => JsonValue::Int(n as i64),
                        None => JsonValue::Null,
                    },
                ),
                (
                    "timeoutSeconds".to_string(),
                    JsonValue::Float(self.network.timeout_seconds),
                ),
            ]),
        ));

        stringify_json(&JsonValue::Object(root), pretty)
    }
}
