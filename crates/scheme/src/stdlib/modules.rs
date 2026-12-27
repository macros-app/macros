use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::bytecode::Compiler;
use crate::frontend::datum::{Datum, DatumKind};
use crate::frontend::parser::Parser;
use crate::frontend::{SchemeError, SchemeResult, SourceSpan};
use crate::runtime::VM;
use crate::runtime::sandbox::{FilesystemPolicy, SandboxCapabilities};
use crate::value::Value;
use crate::value::heap_objects::*;

pub fn install(vm: &mut VM) {
    vm.register_native(
        "%module-provide",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |_, _| Ok(Value::VOID),
    );

    vm.register_native(
        "%module-require",
        NativeArity::AtLeast(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            for &spec in args {
                import_module_spec(spec, vm)?;
            }
            Ok(Value::VOID)
        },
    );

    vm.register_native(
        "%register-library",
        NativeArity::Exact(3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let name_parts = vm.list_to_vec(args[0], "define-library")?;
            let lib_name = name_parts
                .iter()
                .map(|&v| vm.format_value(v, false))
                .collect::<Vec<_>>()
                .join("/");
            let export_alist = vm.call_function(args[2], &[])?;
            let exports = parse_module_exports(export_alist, &lib_name, vm)?;
            let mod_val = vm.alloc_heap_object(HeapObject::Module(Box::new(ModuleObject {
                name: lib_name.clone(),
                exports,
            })))?;
            vm.loaded_modules.insert(lib_name, mod_val);
            Ok(Value::VOID)
        },
    );
}

fn module_name_from_spec(spec: Value, vm: &VM) -> SchemeResult<String> {
    if let Some(s) = vm.heap.as_string(spec) {
        return Ok(s.to_string());
    }
    if let Some(id) = spec.as_symbol_id() {
        return Ok(vm.interner.name(id).to_string());
    }
    if spec.is_pair() {
        let parts = vm.list_to_vec(spec, "require")?;
        return Ok(parts
            .iter()
            .map(|&v| vm.format_value(v, false))
            .collect::<Vec<_>>()
            .join("/"));
    }
    Err(SchemeError::module_err(format!(
        "Invalid module specifier: {}",
        vm.format_value(spec, true)
    )))
}

fn import_module_spec(spec: Value, vm: &mut VM) -> SchemeResult<()> {
    if spec.is_pair()
        && let Some(head_id) = vm.heap.pair_car(spec).as_symbol_id()
    {
        let head_name = vm.interner.name(head_id).to_string();
        if head_name == "only-in" {
            let parts = vm.list_to_vec(spec, "require only-in")?;
            if parts.len() < 2 {
                return Err(SchemeError::module_err(
                    "only-in expects a module specifier and symbol names",
                ));
            }
            let mod_name = module_name_from_spec(parts[1], vm)?;
            let mod_val = load_module(&mod_name, vm)?;
            let exports = vm
                .heap
                .as_module(mod_val)
                .map(|m| m.exports.clone())
                .unwrap_or_default();
            for &sym_val in &parts[2..] {
                let sym_id = vm.expect_symbol_id(sym_val, "only-in")?;
                let Some(&bound) = exports.get(&sym_id) else {
                    return Err(SchemeError::module_err(format!(
                        "Module '{mod_name}' does not export '{}'",
                        vm.interner.name(sym_id)
                    )));
                };
                vm.set_global_slot(sym_id, bound);
            }
            return Ok(());
        }
        if head_name == "prefix-in" {
            let parts = vm.list_to_vec(spec, "require prefix-in")?;
            if parts.len() != 3 {
                return Err(SchemeError::module_err(
                    "prefix-in expects (prefix-in mod-spec prefix)",
                ));
            }
            let mod_name = module_name_from_spec(parts[1], vm)?;
            let prefix = vm.format_value(parts[2], false);
            let mod_val = load_module(&mod_name, vm)?;
            let exports = vm
                .heap
                .as_module(mod_val)
                .map(|m| m.exports.clone())
                .unwrap_or_default();
            for (sym_id, val) in exports {
                let orig = vm.interner.name(sym_id).to_string();
                let prefixed_id = vm.interner.intern(&format!("{prefix}{orig}"));
                vm.set_global_slot(prefixed_id, val);
            }
            return Ok(());
        }
    }

    let mod_name = module_name_from_spec(spec, vm)?;
    let mod_val = load_module(&mod_name, vm)?;
    if let Some(exports) = vm.heap.as_module(mod_val).map(|m| m.exports.clone()) {
        for (sym_id, val) in exports {
            vm.set_global_slot(sym_id, val);
        }
    }
    Ok(())
}

fn parse_module_exports(
    export_alist: Value,
    module_name: &str,
    vm: &VM,
) -> SchemeResult<HashMap<u32, Value>> {
    let pairs = vm.list_to_vec(export_alist, &format!("module '{module_name}' exports"))?;
    let mut exports = HashMap::with_capacity(pairs.len());
    for pair_val in pairs {
        if !pair_val.is_pair() {
            return Err(SchemeError::module_err(format!(
                "Invalid export entry in module '{module_name}'"
            )));
        }
        let Some(sym_id) = vm.heap.pair_car(pair_val).as_symbol_id() else {
            return Err(SchemeError::module_err(format!(
                "Invalid export entry in module '{module_name}'"
            )));
        };
        exports.insert(sym_id, vm.heap.pair_cdr(pair_val));
    }
    Ok(exports)
}

fn load_module(name: &str, vm: &mut VM) -> SchemeResult<Value> {
    if !vm.sandbox.modules.allows_module_name(name) {
        return Err(SchemeError::capability_denied(
            format!("modules({name})"),
            format!("require '{name}'"),
        ));
    }

    if let Some(&cached) = vm.loaded_modules.get(name) {
        return Ok(cached);
    }

    let source: String;
    let mut module_key = name.to_string();
    let mut resolved_dir: Option<String> = None;

    if let Some(virtual_src) = vm.virtual_modules.get(name).cloned() {
        if !vm.sandbox.modules.allow_virtual {
            return Err(SchemeError::capability_denied(
                "modules.allowVirtual",
                format!("require '{name}'"),
            ));
        }
        source = virtual_src;
    } else {
        if !vm.sandbox.modules.allow_filesystem {
            return Err(SchemeError::capability_denied(
                "modules.allowFilesystem",
                format!("require '{name}'"),
            ));
        }
        vm.require_capability(SandboxCapabilities::FILE_READ, &format!("require '{name}'"))?;

        let mut search_bases: Vec<PathBuf> = Vec::new();
        if name.starts_with("./") || name.starts_with("../") {
            if let Some(cur_dir) = vm.module_directory_stack.last() {
                search_bases.push(PathBuf::from(cur_dir));
            }
            if let Ok(cwd) = std::env::current_dir() {
                search_bases.push(cwd);
            }
        } else {
            if let Some(cur_dir) = vm.module_directory_stack.last() {
                search_bases.push(PathBuf::from(cur_dir));
            }
            for p in &vm.module_search_paths {
                search_bases.push(PathBuf::from(p));
            }
            if let Some(policy_paths) = &vm.sandbox.modules.search_paths {
                for p in policy_paths {
                    let pb = PathBuf::from(p);
                    if !search_bases.contains(&pb) {
                        search_bases.push(pb);
                    }
                }
            }
            search_bases.push(PathBuf::new());
        }

        let candidates = [
            name.to_string(),
            format!("{name}.scm"),
            format!("{name}.sld"),
            format!("{name}.ms"),
        ];
        let mut resolved_path: Option<PathBuf> = None;
        'outer: for base in &search_bases {
            for cand in &candidates {
                let full = if base.as_os_str().is_empty() {
                    PathBuf::from(cand)
                } else {
                    base.join(cand)
                };
                if full.is_file() {
                    resolved_path =
                        Some(FilesystemPolicy::canonicalize_path(&full.to_string_lossy()));
                    break 'outer;
                }
            }
        }

        let Some(path) = resolved_path else {
            return Err(SchemeError::module_err(format!(
                "Module '{name}' not found"
            )));
        };
        let path_str = path.to_string_lossy().to_string();
        vm.require_file_read(&path_str, &format!("require '{name}'"))?;

        if let Some(&cached_by_path) = vm.loaded_modules.get(&path_str) {
            vm.loaded_modules.insert(name.to_string(), cached_by_path);
            return Ok(cached_by_path);
        }

        module_key = path_str.clone();
        resolved_dir = Path::new(&path_str)
            .parent()
            .map(|p| p.to_string_lossy().to_string());
        source = std::fs::read_to_string(&path)
            .map_err(|e| SchemeError::module_err(format!("Failed to read module '{name}': {e}")))?;
    }

    if vm.loading_modules.contains(&module_key) {
        return Err(SchemeError::module_err(format!(
            "Cyclic module dependency while loading '{name}'"
        )));
    }
    vm.loading_modules.insert(module_key.clone());
    if let Some(dir) = &resolved_dir {
        vm.module_directory_stack.push(dir.clone());
    }

    let load_res = (|| -> SchemeResult<Value> {
        vm.record_source(&source, name);
        let parsed = Parser::parse(&source, name)?;

        // If the file defines an R7RS `(define-library ...)`, execute it directly
        if parsed.len() == 1
            && let DatumKind::List(items) = &parsed[0].kind
            && items.first().and_then(Datum::symbol_name) == Some("define-library")
        {
            let expanded = vm.macro_expander.expand_all(&parsed)?;
            let proto = Compiler::compile_top_level(
                &mut vm.heap,
                &mut vm.interner,
                &mut vm.next_prototype_id,
                &expanded,
                name,
            )?;
            let cl = vm.alloc_with_gc(|h| {
                h.allocate(HeapObject::Closure(ClosureObject {
                    prototype: Arc::clone(&proto),
                    captures: None,
                }))
            })?;
            let _ = vm.call_function(cl, &[])?;
            if let Some(&lib_val) = vm.loaded_modules.get(name) {
                vm.loaded_modules.insert(module_key.clone(), lib_val);
                return Ok(lib_val);
            }
        }

        // Separate `(provide ...)` and `(require ...)` declarations from module body forms so
        // private `define`s always sit at the start of the inner lambda and become lexical
        // `letrec` bindings captured cleanly by exported closures.
        let mut provided_syms = Vec::new();
        let mut require_forms = Vec::new();
        let mut defined_syms = Vec::new();
        let mut body_forms = Vec::new();

        for form in parsed {
            if let DatumKind::List(ref items) = form.kind
                && let Some(head) = items.first().and_then(Datum::symbol_name)
            {
                if head == "provide" {
                    provided_syms.extend_from_slice(&items[1..]);
                    continue;
                }
                if head == "require" {
                    require_forms.push(form);
                    continue;
                }
                if head == "define" && items.len() >= 3 {
                    match &items[1].kind {
                        DatumKind::Symbol(_) => defined_syms.push(items[1].clone()),
                        DatumKind::List(sig) => {
                            if let Some(fn_sym) = sig.first() {
                                defined_syms.push(fn_sym.clone());
                            }
                        }
                        DatumKind::DottedList(sig, _) => {
                            if let Some(fn_sym) = sig.first() {
                                defined_syms.push(fn_sym.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
            body_forms.push(form);
        }

        let exported_syms = if provided_syms.is_empty() {
            defined_syms
        } else {
            provided_syms
        };
        let syn = SourceSpan::synthetic();
        let mut list_items = vec![Datum::symbol("list", syn.clone())];
        for sym in exported_syms {
            list_items.push(Datum::list(
                vec![
                    Datum::symbol("cons", sym.span.clone()),
                    Datum::list(
                        vec![Datum::symbol("quote", sym.span.clone()), sym.clone()],
                        sym.span.clone(),
                    ),
                    sym.clone(),
                ],
                sym.span.clone(),
            ));
        }
        let export_list_expr = Datum::list(list_items, syn.clone());

        let mut inner_items = vec![
            Datum::symbol("lambda", syn.clone()),
            Datum::list(vec![], syn.clone()),
        ];
        inner_items.extend(body_forms);
        inner_items.push(export_list_expr);
        let inner_lambda = Datum::list(inner_items, syn.clone());

        let module_thunk = if require_forms.is_empty() {
            inner_lambda
        } else {
            let mut outer_items = vec![
                Datum::symbol("lambda", syn.clone()),
                Datum::list(vec![], syn.clone()),
            ];
            outer_items.extend(require_forms);
            outer_items.push(Datum::list(vec![inner_lambda], syn.clone()));
            Datum::list(outer_items, syn)
        };

        let expanded = vm.macro_expander.expand_all(&[module_thunk])?;
        let proto = Compiler::compile_top_level(
            &mut vm.heap,
            &mut vm.interner,
            &mut vm.next_prototype_id,
            &expanded,
            name,
        )?;
        let outer_cl = vm.alloc_with_gc(|h| {
            h.allocate(HeapObject::Closure(ClosureObject {
                prototype: Arc::clone(&proto),
                captures: None,
            }))
        })?;
        let thunk_val = vm.call_function(outer_cl, &[])?;
        let export_alist = vm.call_function(thunk_val, &[])?;
        let exports = parse_module_exports(export_alist, name, vm)?;
        let mod_val = vm.alloc_heap_object(HeapObject::Module(Box::new(ModuleObject {
            name: name.to_string(),
            exports,
        })))?;
        vm.loaded_modules.insert(name.to_string(), mod_val);
        vm.loaded_modules.insert(module_key.clone(), mod_val);
        Ok(mod_val)
    })();

    vm.loading_modules.remove(&module_key);
    if resolved_dir.is_some() {
        vm.module_directory_stack.pop();
    }
    load_res
}
