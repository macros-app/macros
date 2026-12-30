//! Key bindings and the command list: `define-key` plus its read-side shadow.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared {
        queue,
        registered_commands,
        ..
    } = ctx;
    reg.section(Section::Keymaps);
    // Shadow of every binding (mode -> chord -> command), for help/discoverability
    // read bridges. Written alongside the DefineKey command; lives on the engine
    // thread with the read fns.
    let bindings: Arc<Mutex<HashMap<String, BTreeMap<String, String>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    {
        let q = queue.clone();
        let shadow = bindings.clone();
        reg.register_fn(
            "define-key",
            move |mode: String, chord: String, command: Callback| {
                // The command may be a "name" string OR a 'name symbol (the
                // canonical config form). Both resolve to the same name; it's
                // looked up and run by name at keypress time.
                let Callback(command) = command;
                {
                    let mut s = lock_recover(&shadow);
                    // Last definition for a (mode, chord) wins (matches the keymap).
                    s.entry(mode.clone())
                        .or_default()
                        .insert(chord.clone(), command.clone());
                }
                q.push(EditorCommand::DefineKey(mode, chord, command));
            },
        );
    }
    {
        // `(key-binding mode chord)` → the command bound there, or "".
        let shadow = bindings.clone();
        reg.register_fn(
            "key-binding",
            move |mode: String, chord: String| -> String {
                lock_recover(&shadow)
                    .get(&mode)
                    .and_then(|m| m.get(&chord))
                    .cloned()
                    .unwrap_or_default()
            },
        );
    }
    {
        // `(keys-with-prefix mode prefix)` → "chord\tcommand" lines whose chord
        // starts with `prefix` (which-key / describe-prefix).
        let shadow = bindings.clone();
        reg.register_fn(
            "keys-with-prefix",
            move |mode: String, prefix: String| -> Vec<String> {
                let s = lock_recover(&shadow);
                let Some(map) = s.get(&mode) else {
                    return Vec::new();
                };
                map.range(prefix.clone()..)
                    .take_while(|(c, _)| c.starts_with(&prefix))
                    .map(|(c, cmd)| format!("{c}\t{cmd}"))
                    .collect()
            },
        );
    }
    {
        // `(command-list)` → all nullary command names (M-x / apropos).
        let names: Vec<String> = nullary_commands()
            .iter()
            .map(|(n, _, _)| n.to_string())
            .collect();
        reg.register_fn("command-list", move || -> Vec<String> { names.clone() });
    }
    {
        // `(register-command-impl name)` → mirror a Scheme `(register-command ...)`
        // name into shared Rust state so remote `ListCommands` (`M-x`) sees Scheme commands too.
        let cmds = registered_commands.clone();
        reg.register_fn("register-command-impl", move |name: String| {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return;
            }
            let mut list = lock_recover(&cmds);
            if !list.iter().any(|existing| existing == trimmed) {
                list.push(trimmed.to_string());
            }
        });
    }
}
