//! Editor option primitives: `set-option`, `get-option` and the known option
//! names.

use macros_scheme::SchemeValue;

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared { queue, options, .. } = ctx;
    reg.section(Section::Options);
    {
        // `set-option` accepts a number, boolean, or string; the value is coerced
        // to the option's declared type when applied (see `Settings::set`).
        let q = queue.clone();
        reg.register_fn("set-option", move |key: String, value: SchemeValue| {
            q.push(EditorCommand::SetOption(key, option_from_steelval(&value)));
        });
    }
    {
        // `save-option` sets an editor option globally, persists it to
        // `settings.json`, and syncs every open window (including Settings).
        // Unlike `set-option`, changes survive restarts unless overridden in
        // the user's `init.scm`.
        let q = queue.clone();
        reg.register_fn("save-option", move |key: String, value: SchemeValue| {
            q.push(EditorCommand::SaveOption(key, option_from_steelval(&value)));
        });
    }
    {
        // Read-side bridge: `(get-option "name")` returns the option's current
        // value as a native bool / number / string, or #f if it isn't set.
        // An option set to a secret reference (`(secret-get host user)`)
        // reads as the secret once the store can answer, #f until then —
        // gate on `(option-ensure name k)` to prompt for it.
        let opts = options.clone();
        reg.register_fn("get-option", move |key: String| -> SchemeValue {
            let value = lock_recover(&opts).get(&key).cloned();
            match value {
                None => SchemeValue::Bool(false),
                Some(crate::settings::OptionValue::Secret(r)) => r.resolve().map_or(
                    SchemeValue::Bool(false),
                    |s| SchemeValue::String(crate::util::trim_trailing_line_breaks(&s).to_string()),
                ),
                Some(crate::settings::OptionValue::Str(s)) => {
                    SchemeValue::String(crate::util::trim_trailing_line_breaks(&s).to_string())
                }
                Some(v) => option_to_steelval(&v),
            }
        });
        // `(option-secret-ref "name")` → `(host user port)` when the option is
        // a secret reference, else #f.
        let opts = options.clone();
        reg.register_fn("option-secret-ref", move |key: String| -> SchemeValue {
            match lock_recover(&opts).get(&key) {
                Some(crate::settings::OptionValue::Secret(r)) => SchemeValue::List(vec![
                    SchemeValue::String(r.host.clone()),
                    SchemeValue::String(r.user.clone()),
                    SchemeValue::String(r.port.clone()),
                ]),
                _ => SchemeValue::Bool(false),
            }
        });
    }
    // `(option-list)` → every option key Rust knows about, so helm-apropos can
    // surface options ("font" → font-size) next to functions and variables.
    reg.register_fn("option-list", || -> Vec<String> {
        crate::settings::KNOWN_OPTIONS
            .iter()
            .map(|s| s.to_string())
            .collect()
    });
    // `(register-option-spec plugin key label desc kind default choices min max step)`
    // Backing primitive for Scheme's `(define-option …)`.
    {
        let q = queue.clone();
        reg.register_fn(
            "register-option-spec",
            move |plugin: String,
                  key: String,
                  label: String,
                  description: String,
                  kind_str: String,
                  default_str: String,
                  choices_nl: String,
                  min_str: String,
                  max_str: String,
                  step_str: String| {
                let kind = crate::plugins::PluginOptionKind::parse(&kind_str)
                    .unwrap_or(crate::plugins::PluginOptionKind::String);
                let default = if default_str.is_empty()
                    && !matches!(kind, crate::plugins::PluginOptionKind::String)
                {
                    None
                } else {
                    match kind {
                        crate::plugins::PluginOptionKind::Bool => Some(serde_json::Value::Bool(
                            matches!(
                                default_str.trim().to_ascii_lowercase().as_str(),
                                "true" | "t" | "#t" | "#true" | "yes" | "1" | "on"
                            ),
                        )),
                        crate::plugins::PluginOptionKind::Int => default_str
                            .trim()
                            .parse::<i64>()
                            .ok()
                            .map(|n| serde_json::Value::Number(n.into())),
                        crate::plugins::PluginOptionKind::Float => default_str
                            .trim()
                            .parse::<f64>()
                            .ok()
                            .and_then(serde_json::Number::from_f64)
                            .map(serde_json::Value::Number),
                        crate::plugins::PluginOptionKind::String
                        | crate::plugins::PluginOptionKind::Enum => Some(serde_json::Value::String(
                            crate::util::trim_trailing_line_breaks(&default_str).to_string(),
                        )),
                        crate::plugins::PluginOptionKind::Secret => None,
                    }
                };
                let choices: Vec<String> = choices_nl
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
                let spec = crate::plugins::PluginOptionSpec {
                    key,
                    label,
                    description,
                    kind,
                    default,
                    choices,
                    min: min_str.trim().parse::<f64>().ok(),
                    max: max_str.trim().parse::<f64>().ok(),
                    step: step_str.trim().parse::<f64>().ok(),
                    section: None,
                };
                q.push(EditorCommand::DefineOption(Box::new(
                    crate::plugins::DefinedOption {
                        plugin_id: plugin,
                        spec,
                    },
                )));
            },
        );
    }
}
