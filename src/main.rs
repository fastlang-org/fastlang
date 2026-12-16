use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::rc::Rc;
use std::time::Instant;

use crate::backend::cpp::runtime::{CppRuntimeHelper, generate_runtime_header};
use crate::backend::cranelift::aot::CraneliftAotBackend;
use crate::backend::*;
use crate::frontend::parser::ast::*;
use crate::frontend::parser::ast_json::{
    JsonOptions, ast_to_json_string, ast_to_json_string_with_options,
};
use crate::middle_end::interpreter::eval::Interpreter;
use crate::middle_end::semantic::analyzer::SemanticAnalyzer;
use crate::middle_end::semantic::analyzer::decl::make_sig_key;
use crate::middle_end::semantic::environment::{Environment, FnSignature};

pub mod backend;
pub mod cli;
pub mod frontend;
pub mod loader;
pub mod middle_end;
pub mod project;

fn include_flag(path: &std::path::Path) -> Option<String> {
    (!path.as_os_str().is_empty()).then(|| format!("-I{}", path.display()))
}

fn compile_c_translation_units(
    compiler: &str,
    jobs: Vec<(std::path::PathBuf, std::path::PathBuf)>,
    flags: &[String],
) -> Result<Vec<std::path::PathBuf>, String> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    let next = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let results = std::sync::Arc::new(std::sync::Mutex::new(Vec::<
        Result<std::path::PathBuf, String>,
    >::new()));
    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(jobs.len());
    std::thread::scope(|scope| {
        let jobs_ref = &jobs;
        for _ in 0..worker_count {
            let next = std::sync::Arc::clone(&next);
            let results = std::sync::Arc::clone(&results);
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((source, object)) = jobs_ref.get(index) else {
                        break;
                    };
                    let mut bytes = match std::fs::read(source) {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            results
                                .lock()
                                .unwrap()
                                .push(Err(format!("Could not read {}: {error}", source.display())));
                            continue;
                        }
                    };
                    let source_text = String::from_utf8_lossy(&bytes).into_owned();
                    for line in source_text.lines() {
                        let Some(header) = line
                            .trim()
                            .strip_prefix("#include \"")
                            .and_then(|s| s.strip_suffix('"'))
                        else {
                            continue;
                        };
                        let mut candidates = Vec::new();
                        if let Some(parent) = source.parent() {
                            candidates.push(parent.join(header));
                        }
                        for flag in flags {
                            if let Some(dir) = flag.strip_prefix("-I") {
                                candidates.push(std::path::PathBuf::from(dir).join(header));
                            }
                        }
                        for candidate in candidates {
                            if let Ok(header_bytes) = std::fs::read(candidate) {
                                bytes.extend(header_bytes);
                                break;
                            }
                        }
                    }
                    bytes.extend_from_slice(compiler.as_bytes());
                    for flag in flags {
                        bytes.extend_from_slice(flag.as_bytes());
                        bytes.push(0);
                    }
                    let mut hash = 0xcbf29ce484222325u64;
                    for byte in bytes {
                        hash ^= u64::from(byte);
                        hash = hash.wrapping_mul(0x100000001b3);
                    }
                    let digest = format!("{hash:016x}");
                    let hash_path = object.with_extension("o.hash");
                    if object.is_file()
                        && std::fs::read_to_string(&hash_path).is_ok_and(|old| old.trim() == digest)
                    {
                        results.lock().unwrap().push(Ok(object.clone()));
                        continue;
                    }
                    let temporary_object =
                        object.with_extension(format!("o.tmp.{}.{}", std::process::id(), index));
                    let result = std::process::Command::new(compiler)
                        .arg("-c")
                        .arg(source)
                        .args(flags)
                        .arg("-o")
                        .arg(&temporary_object)
                        .status()
                        .map_err(|error| format!("Could not compile {}: {error}", source.display()))
                        .and_then(|status| {
                            if status.success() {
                                Ok(())
                            } else {
                                Err(format!("C compilation failed for {}", source.display()))
                            }
                        })
                        .and_then(|_| {
                            if object.exists() {
                                let _ = std::fs::remove_file(object);
                            }
                            std::fs::rename(&temporary_object, object).map_err(|error| {
                                format!("Could not install {}: {error}", object.display())
                            })
                        })
                        .and_then(|_| {
                            std::fs::write(&hash_path, digest).map_err(|error| {
                                format!("Could not write {}: {error}", hash_path.display())
                            })
                        })
                        .map(|_| object.clone());
                    results.lock().unwrap().push(result);
                }
            });
        }
    });
    let mut outputs = Vec::with_capacity(jobs.len());
    for result in std::mem::take(&mut *results.lock().unwrap()) {
        outputs.push(result?);
    }
    Ok(outputs)
}

struct PipelineTimings {
    enabled: bool,
    total: Instant,
    stages: std::collections::BTreeMap<&'static str, f64>,
}

impl PipelineTimings {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            total: Instant::now(),
            stages: std::collections::BTreeMap::new(),
        }
    }

    fn record(&mut self, name: &'static str, started: Instant) {
        if self.enabled {
            self.stages
                .insert(name, started.elapsed().as_secs_f64() * 1000.0);
        }
    }
}

impl Drop for PipelineTimings {
    fn drop(&mut self) {
        if !self.enabled {
            return;
        }
        let names = [
            "lex_parse_ms",
            "module_load_ms",
            "macro_attr_expand_ms",
            "comptime_fold_ms",
            "semantic_ms",
            "monomorphize_ms",
            "codegen_or_interp_ms",
        ];
        let mut fields = Vec::new();
        for name in names {
            fields.push(format!(
                "\"{}\":{:.3}",
                name,
                self.stages.get(name).copied().unwrap_or(0.0)
            ));
        }
        fields.push(format!(
            "\"total_ms\":{:.3}",
            self.total.elapsed().as_secs_f64() * 1000.0
        ));
        eprintln!("{{{}}}", fields.join(","));
    }
}

fn copy_clib_dlls_next_to_exe(dll_files: &[std::path::PathBuf], exe_path: &str) {
    let Some(exe_dir) = std::path::Path::new(exe_path).parent() else {
        return;
    };
    for dll in dll_files {
        if let Some(name) = dll.file_name() {
            let target = exe_dir.join(name);
            if dll != &target {
                let _ = fs::copy(dll, target);
            }
        }
    }
}

fn collect_dll_files(search_dirs: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    let mut dll_files = Vec::new();
    for root in search_dirs {
        let mut directories = vec![root.clone()];
        if let Ok(entries) = fs::read_dir(root) {
            directories.extend(
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir()),
            );
        }
        for directory in directories {
            if let Ok(entries) = fs::read_dir(directory) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file()
                        && path
                            .extension()
                            .is_some_and(|extension| extension.eq_ignore_ascii_case("dll"))
                    {
                        dll_files.push(path);
                    }
                }
            }
        }
    }
    dll_files.sort();
    dll_files.dedup();
    dll_files
}

fn source_needs_rebuild(source: &std::path::Path, object: &std::path::Path) -> bool {
    let Ok(source_metadata) = fs::metadata(source) else {
        return false;
    };
    let Ok(object_metadata) = fs::metadata(object) else {
        return true;
    };
    match (source_metadata.modified(), object_metadata.modified()) {
        (Ok(source_time), Ok(object_time)) => source_time > object_time,
        _ => false,
    }
}

pub fn report_visual_error(source: &str, file: &str, line: usize, column: usize, err_msg: &str) {
    let lines: Vec<&str> = source.lines().collect();

    let context_lines = 2;
    let start_line = if line > context_lines {
        line - context_lines
    } else {
        1
    };
    let end_line = std::cmp::min(line + context_lines, lines.len());
    let line_str_len = format!("{}", end_line).len().max(3);

    eprintln!("\n\x1b[31;1merror:\x1b[0m {}", err_msg);
    if file.is_empty() {
        eprintln!("  \x1b[36;1m-->\x1b[0m line {}:{}", line, column);
    } else {
        eprintln!("  \x1b[36;1m-->\x1b[0m {}:{}:{}", file, line, column);
    }
    eprintln!("{:width$} \x1b[36;1m|\x1b[0m", "", width = line_str_len);

    for i in start_line..=end_line {
        let i_minus_1 = i - 1;
        if i_minus_1 < lines.len() {
            let l_text = lines[i_minus_1];
            if i == line {
                eprintln!(
                    "{:width$} \x1b[36;1m|\x1b[0m {}",
                    i,
                    l_text,
                    width = line_str_len
                );
                let col_offset = if column > 0 { column - 1 } else { 0 };
                let padding = " ".repeat(col_offset);
                eprintln!(
                    "{:width$} \x1b[36;1m|\x1b[0m {}\x1b[31;1m^\x1b[0m",
                    "",
                    padding,
                    width = line_str_len
                );
            } else {
                eprintln!(
                    "{:width$} \x1b[36;1m|\x1b[0m {}",
                    i,
                    l_text,
                    width = line_str_len
                );
            }
        }
    }
    eprintln!("{:width$} \x1b[36;1m|\x1b[0m\n", "", width = line_str_len);
}

pub fn extract_line_col_from_msg(msg: &str) -> (Option<usize>, Option<usize>) {
    if let Some(idx) = msg.find("at line ") {
        let sub = &msg[idx + 8..];
        let mut parts = sub
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty());
        let line = parts.next().and_then(|s| s.parse::<usize>().ok());
        let col = parts.next().and_then(|s| s.parse::<usize>().ok());
        (line, col)
    } else {
        (None, None)
    }
}

pub fn locate_semantic_error_in_source(source: &str, err_msg: &str) -> (usize, usize) {
    if let (Some(l), Some(c)) = extract_line_col_from_msg(err_msg) {
        return (l, c);
    }

    let mut quoted = Vec::new();
    let mut start_quote = None;
    for (i, ch) in err_msg.char_indices() {
        if ch == '\'' || ch == '`' {
            if let Some(s) = start_quote {
                quoted.push(&err_msg[s + 1..i]);
                start_quote = None;
            } else {
                start_quote = Some(i);
            }
        }
    }

    let lines: Vec<&str> = source.lines().collect();

    if err_msg.contains("Return type mismatch") {
        for (idx, line) in lines.iter().enumerate().rev() {
            let trimmed = line.trim();
            if trimmed.starts_with("return ")
                || trimmed == "return;"
                || trimmed.starts_with("return\t")
            {
                let pos = line.find("return").unwrap_or(0);
                return (idx + 1, pos + 1);
            }
        }
    }

    if err_msg.contains("cannot assign tuple")
        && let Some(target) = quoted.last()
    {
        for (idx, line) in lines.iter().enumerate() {
            if line.contains(*target) && line.contains('=') {
                let pos = line.find(*target).unwrap_or(0);
                return (idx + 1, pos + 1);
            }
        }
    }

    if err_msg.contains("declared but never used") && !quoted.is_empty() {
        let var_name = quoted[0];
        for (idx, line) in lines.iter().enumerate() {
            if let Some(pos) = line.find(var_name) {
                let before = if pos == 0 {
                    ' '
                } else {
                    line[..pos].chars().last().unwrap_or(' ')
                };
                let after_idx = pos + var_name.len();
                let after = if after_idx >= line.len() {
                    ' '
                } else {
                    line[after_idx..].chars().next().unwrap_or(' ')
                };
                if (!before.is_alphanumeric() && before != '_')
                    && (!after.is_alphanumeric() && after != '_')
                {
                    return (idx + 1, pos + 1);
                }
            }
        }
    }

    if err_msg.contains("function") && !quoted.is_empty() {
        let fn_name = quoted[0];
        for (idx, line) in lines.iter().enumerate() {
            if let Some(pos) = line.find(&format!("fn {}", fn_name)) {
                return (idx + 1, pos + 4);
            }
            if let Some(pos) = line.find(&format!("method {}", fn_name)) {
                return (idx + 1, pos + 8);
            }
        }
    }

    if err_msg.contains("Cannot reassign") && !quoted.is_empty() {
        let var_name = quoted[0];
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if (trimmed.starts_with(var_name) || line.contains(&format!(" {}", var_name)))
                && (trimmed.contains('=') || trimmed.contains("+=") || trimmed.contains("-="))
                && !trimmed.starts_with("const ")
                && !trimmed.starts_with("int")
                && !trimmed.starts_with("str")
                && !trimmed.starts_with("bool")
                && let Some(pos) = line.find(var_name)
            {
                return (idx + 1, pos + 1);
            }
        }
    }

    if err_msg.contains("Type '") && !quoted.is_empty() {
        let type_name = quoted[0];
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("int")
                || trimmed.starts_with("uint")
                || trimmed.starts_with("str")
                || trimmed.starts_with("bool")
                || trimmed.starts_with("float")
                || trimmed.starts_with("const ")
            {
                continue;
            }
            if let Some(pos) = line.find(type_name) {
                return (idx + 1, pos + 1);
            }
        }
    }

    for sym in &quoted {
        if sym.is_empty() {
            continue;
        }
        for (idx, line) in lines.iter().enumerate() {
            let mut search_from = 0;
            while let Some(pos) = line[search_from..].find(*sym) {
                let actual_pos = search_from + pos;
                let before = if actual_pos == 0 {
                    ' '
                } else {
                    line[..actual_pos].chars().last().unwrap_or(' ')
                };
                let after_idx = actual_pos + sym.len();
                let after = if after_idx >= line.len() {
                    ' '
                } else {
                    line[after_idx..].chars().next().unwrap_or(' ')
                };
                let is_word_before = before.is_alphanumeric() || before == '_';
                let is_word_after = after.is_alphanumeric() || after == '_';
                if !is_word_before && !is_word_after {
                    return (idx + 1, actual_pos + 1);
                }
                search_from = actual_pos + sym.len();
            }
        }
    }

    (1, 1)
}

pub fn report_semantic_error(file: &str, source: Option<&str>, err_msg: &str) {
    for single_err in err_msg.lines() {
        let single_err = single_err.trim();
        if single_err.is_empty() {
            continue;
        }
        let clean_msg = if let Some(stripped) = single_err.strip_prefix("Semantic Error:") {
            stripped.trim()
        } else {
            single_err
        };

        if let Some(src) = source {
            let (line, col) = locate_semantic_error_in_source(src, single_err);
            report_visual_error(src, file, line, col, clean_msg);
        } else {
            eprintln!("\n\x1b[31;1merror:\x1b[0m {}", clean_msg);
            eprintln!("  \x1b[36;1m-->\x1b[0m {}:1:1\n", file);
        }
    }
}

fn collect_used_clib_sources(ast_sets: &[&[Stmt]]) -> (HashSet<String>, HashSet<String>) {
    let mut used_headers = HashSet::new();
    let mut used_sources = HashSet::new();

    for ast in ast_sets {
        for stmt in *ast {
            if let Stmt::Declaration(Decl::Import {
                module_path, abi, ..
            }) = stmt
            {
                let is_c_import = abi
                    .as_deref()
                    .is_some_and(|value| value.eq_ignore_ascii_case("c"));
                let header = module_path.first().map(|value| value.as_str());
                if !is_c_import && abi.is_some() {
                    continue;
                }
                if let Some(header) = header {
                    let normalized = header.replace('\\', "/");
                    let file_name = normalized.rsplit('/').next().unwrap_or(normalized.as_str());
                    if normalized.contains("clib/") && file_name.ends_with(".h") {
                        used_headers.insert(file_name.to_string());
                        let stem = file_name.trim_end_matches(".h");
                        used_sources.insert(format!("{}.c", stem));
                        used_sources.insert(format!("{}.o", stem));
                        if stem == "sql" {
                            used_sources.insert("sqlite3.c".to_string());
                            used_sources.insert("sqlite3.o".to_string());
                            used_headers.insert("sqlite3.h".to_string());
                        }
                    }
                }
            }
        }
    }

    (used_headers, used_sources)
}

fn collect_decl_fn_names(decl: &Decl, scope: &str, names: &mut HashSet<String>) {
    let add_name = |name: &str, names: &mut HashSet<String>| {
        names.insert(name.to_string());
        if !scope.is_empty() {
            names.insert(format!("{}::{}", scope, name));
        }
    };
    match decl {
        Decl::FnDecl {
            name,
            labels,
            handle_block,
            ..
        } => {
            add_name(name, names);
            for nested in labels.iter().chain(handle_block) {
                collect_decl_fn_names(nested, scope, names);
            }
        }
        Decl::ImplDecl {
            target,
            methods,
            handle_block,
            static_block,
            ..
        } => {
            let target_scope = if scope.is_empty() {
                target.clone()
            } else {
                format!("{}::{}", scope, target)
            };
            for nested in methods.iter().chain(handle_block).chain(static_block) {
                collect_decl_fn_names(nested, &target_scope, names);
            }
        }
        Decl::StructDecl {
            name,
            public_block,
            private_block,
            protected_block,
            handle_block,
            static_block,
            ..
        } => {
            let type_scope = if scope.is_empty() {
                name.clone()
            } else {
                format!("{}::{}", scope, name)
            };
            for nested in public_block
                .iter()
                .chain(private_block)
                .chain(protected_block)
                .chain(handle_block)
                .chain(static_block)
            {
                collect_decl_fn_names(nested, &type_scope, names);
            }
        }
        Decl::EnumDecl {
            name, handle_block, ..
        } => {
            let type_scope = if scope.is_empty() {
                name.clone()
            } else {
                format!("{}::{}", scope, name)
            };
            for nested in handle_block {
                collect_decl_fn_names(nested, &type_scope, names);
            }
        }
        Decl::NamespaceDecl { name, decls, .. } => {
            let nested_scope = if scope.is_empty() {
                name.clone()
            } else {
                format!("{}::{}", scope, name)
            };
            for nested in decls {
                collect_decl_fn_names(nested, &nested_scope, names);
            }
        }
        Decl::CompileDecl { decls, .. } => {
            for nested in decls {
                collect_decl_fn_names(nested, scope, names);
            }
        }
        _ => {}
    }
}

fn append_unique_fn_signatures(target: &mut Vec<FnSignature>, source: &[FnSignature]) {
    let mut seen: HashSet<String> = target
        .iter()
        .map(|signature| make_sig_key(&signature.name, &signature.params))
        .collect();
    for signature in source {
        let key = make_sig_key(&signature.name, &signature.params);
        if seen.insert(key) {
            target.push(signature.clone());
        }
    }
}

fn add_public_type_exports(ty: &BaseType, names: &mut HashSet<String>) {
    match ty {
        BaseType::Struct { name, generics, .. }
        | BaseType::Enum { name, generics, .. }
        | BaseType::Blueprint { name, generics, .. } => {
            names.insert(name.clone());
            names.insert(name.rsplit("::").next().unwrap_or(name).to_string());
            for generic in generics {
                add_public_type_exports(generic, names);
            }
        }
        BaseType::RawPointer(inner)
        | BaseType::Address(inner)
        | BaseType::Array {
            base_type: inner, ..
        }
        | BaseType::Type(inner) => add_public_type_exports(inner, names),
        BaseType::Tuple(fields) => {
            for (_, field) in fields {
                add_public_type_exports(field, names);
            }
        }
        BaseType::Fn {
            params,
            return_type,
            ..
        }
        | BaseType::Lambda {
            params,
            return_type,
            ..
        }
        | BaseType::Method {
            params,
            return_type,
            ..
        } => {
            for param in params {
                add_public_type_exports(param, names);
            }
            add_public_type_exports(return_type, names);
        }
        _ => {}
    }
}

fn add_public_decl_exports(
    decl: &Decl,
    scope: &str,
    names: &mut HashSet<String>,
    namespaces: &mut HashSet<String>,
) {
    let qualify = |name: &str| {
        if scope.is_empty() {
            name.to_string()
        } else {
            format!("{}::{}", scope, name)
        }
    };
    match decl {
        Decl::FnDecl {
            visibility,
            name,
            params,
            return_type,
            ..
        } => {
            if *visibility == Visibility::Public {
                let exported_name = qualify(name);
                names.insert(exported_name.clone());
                if let Some(unprefixed) = name.strip_prefix('$') {
                    names.insert(qualify(unprefixed));
                }
                for param in params {
                    add_public_type_exports(&param.type_node, names);
                }
                add_public_type_exports(return_type, names);
            }
        }
        Decl::FnAliasDecl {
            visibility, name, ..
        }
        | Decl::DefineDecl {
            visibility, name, ..
        }
        | Decl::ObjectDecl {
            visibility, name, ..
        }
        | Decl::BlueprintDecl {
            visibility, name, ..
        }
        | Decl::BlockDecl {
            visibility, name, ..
        } => {
            if *visibility == Visibility::Public {
                let exported_name = qualify(name);
                names.insert(exported_name.clone());
                if let Some(unprefixed) = name.strip_prefix('$') {
                    names.insert(qualify(unprefixed));
                }
            }
        }
        Decl::MacroDecl { name, .. } => {
            names.insert(qualify(name));
            if let Some(unprefixed) = name.strip_prefix('$') {
                names.insert(qualify(unprefixed));
            }
        }
        Decl::CompileDecl { name, decls } => {
            let compile_scope = qualify(name);
            for nested in decls {
                add_public_decl_exports(nested, &compile_scope, names, namespaces);
            }
        }
        Decl::StructDecl {
            visibility,
            name,
            public_block,
            handle_block,
            static_block,
            ..
        } => {
            if *visibility == Visibility::Public {
                let type_name = qualify(name);
                names.insert(type_name.clone());
                for member in public_block.iter().chain(handle_block).chain(static_block) {
                    if let Decl::FnDecl {
                        visibility: Visibility::Public,
                        name,
                        ..
                    } = member
                    {
                        names.insert(format!("{}::{}", type_name, name));
                    }
                }
            }
        }
        Decl::EnumDecl {
            visibility,
            name,
            handle_block,
            variants,
            ..
        } => {
            if *visibility == Visibility::Public {
                let type_name = qualify(name);
                names.insert(type_name.clone());
                for variant in variants {
                    names.insert(variant.name.clone());
                    names.insert(format!("{}::{}", type_name, variant.name));
                }
                for member in handle_block {
                    if let Decl::FnDecl {
                        visibility: Visibility::Public,
                        name,
                        ..
                    } = member
                    {
                        names.insert(format!("{}::{}", type_name, name));
                    }
                }
            }
        }
        Decl::ImplDecl {
            target,
            methods,
            handle_block,
            static_block,
            ..
        } => {
            let target = qualify(target.split('<').next().unwrap_or(target));
            for member in methods.iter().chain(handle_block).chain(static_block) {
                if let Decl::FnDecl {
                    visibility: Visibility::Public,
                    name,
                    ..
                } = member
                {
                    names.insert(format!("{}::{}", target, name));
                }
            }
        }
        Decl::NamespaceDecl {
            visibility,
            name,
            decls,
        } if *visibility == Visibility::Public => {
            let namespace = qualify(name);
            namespaces.insert(namespace.clone());
            for nested in decls {
                add_public_decl_exports(nested, &namespace, names, namespaces);
            }
        }
        Decl::Import {
            module_path,
            is_public: true,
            ..
        } => {
            // Preserve the namespace of a public re-export.  Without this,
            // `public import leaf_mod;` re-exported its functions as symbols
            // but dropped `leaf_mod` itself from the module export surface.
            // A downstream module could then see `leaf_value` but not the
            // valid qualified spelling `leaf_mod::leaf_value`.
            if let Some(name) = module_path.last() {
                namespaces.insert(qualify(name));
            }
        }
        _ => {}
    }
}

fn name_is_exported(name: &str, exports: &HashSet<String>) -> bool {
    exports.iter().any(|export| {
        name == export
            || name
                .strip_prefix(export)
                .is_some_and(|suffix| suffix.starts_with("::"))
    })
}

fn name_matches_import(name: &str, imports: &Option<Vec<String>>) -> bool {
    imports.as_ref().is_none_or(|selected| {
        selected.iter().any(|item| {
            item == "*"
                || name == item
                || name
                    .strip_prefix(item)
                    .is_some_and(|suffix| suffix.starts_with("::"))
        })
    })
}

fn filtered_module_exports(
    ast: &[Stmt],
    source_env: &Rc<RefCell<Environment>>,
    source_fn_overloads: &HashMap<String, Vec<FnSignature>>,
    source_macro_overloads: &HashMap<String, Vec<(Vec<Param>, BaseType, Vec<Stmt>)>>,
    deps: &[crate::loader::ImportSpec],
    envs: &HashMap<String, Rc<RefCell<Environment>>>,
    all_fn_overloads: &HashMap<String, HashMap<String, Vec<FnSignature>>>,
    all_macro_overloads: &HashMap<String, HashMap<String, Vec<(Vec<Param>, BaseType, Vec<Stmt>)>>>,
) -> (
    Rc<RefCell<Environment>>,
    HashMap<String, Vec<FnSignature>>,
    HashMap<String, Vec<(Vec<Param>, BaseType, Vec<Stmt>)>>,
) {
    let mut public_names = HashSet::new();
    let mut public_namespaces = HashSet::new();
    for stmt in ast {
        if let Stmt::Declaration(decl) = stmt {
            add_public_decl_exports(decl, "", &mut public_names, &mut public_namespaces);
        }
    }

    let exports = Environment::new();
    {
        let source = source_env.borrow();
        let mut target = exports.borrow_mut();
        for (name, info) in &source.symbols {
            if info.visibility == Visibility::Public && name_is_exported(name, &public_names) {
                target.symbols.insert(name.clone(), info.clone());
            }
        }
        for (name, blueprint) in &source.blueprints {
            if name_is_exported(name, &public_names) {
                target.blueprints.insert(name.clone(), blueprint.clone());
            }
        }
        for name in &public_namespaces {
            if let Some(namespace) = source.namespaces.get(name) {
                target.namespaces.insert(name.clone(), Rc::clone(namespace));
            }
        }
    }

    let mut fn_overloads = HashMap::new();
    for (name, signatures) in source_fn_overloads {
        if name_is_exported(name, &public_names) {
            append_unique_fn_signatures(fn_overloads.entry(name.clone()).or_default(), signatures);
        }
    }
    let mut macro_overloads = HashMap::new();
    for (name, overloads) in source_macro_overloads {
        if name_is_exported(name, &public_names) {
            macro_overloads
                .entry(name.clone())
                .or_insert_with(Vec::new)
                .extend(overloads.clone());
        }
    }

    for dep in deps.iter().filter(|dep| dep.is_public) {
        if let Some(dep_env) = envs.get(&dep.module) {
            let source = dep_env.borrow();
            let mut target = exports.borrow_mut();
            for (name, info) in &source.symbols {
                if info.visibility == Visibility::Public && name_matches_import(name, &dep.imports)
                {
                    target.symbols.insert(name.clone(), info.clone());
                }
            }
            for (name, blueprint) in &source.blueprints {
                if name_matches_import(name, &dep.imports) {
                    target.blueprints.insert(name.clone(), blueprint.clone());
                }
            }
            for (name, namespace) in &source.namespaces {
                if name_matches_import(name, &dep.imports) {
                    target.namespaces.insert(name.clone(), Rc::clone(namespace));
                }
            }
        }
        if let Some(imported) = all_fn_overloads.get(&dep.module) {
            for (name, signatures) in imported {
                if name_matches_import(name, &dep.imports) {
                    append_unique_fn_signatures(
                        fn_overloads.entry(name.clone()).or_default(),
                        signatures,
                    );
                }
            }
        }
        if let Some(imported) = all_macro_overloads.get(&dep.module) {
            for (name, overloads) in imported {
                if name_matches_import(name, &dep.imports) {
                    macro_overloads
                        .entry(name.clone())
                        .or_insert_with(Vec::new)
                        .extend(overloads.clone());
                }
            }
        }
    }

    (exports, fn_overloads, macro_overloads)
}

fn define_exported_blueprint(
    analyzer: &mut SemanticAnalyzer,
    name: String,
    blueprint: crate::middle_end::semantic::environment::BlueprintData,
) {
    analyzer
        .current_env
        .borrow_mut()
        .define_blueprint(name.clone(), blueprint);
    let symbol = analyzer.make_blueprint_symbol(&name, Visibility::Public);
    analyzer
        .current_env
        .borrow_mut()
        .define_or_update(name, symbol);
}

fn inject_module_exports(
    analyzer: &mut SemanticAnalyzer,
    dep_name: &str,
    imports: &Option<Vec<String>>,
    envs: &HashMap<String, Rc<RefCell<Environment>>>,
    all_fn_overloads: &HashMap<String, HashMap<String, Vec<FnSignature>>>,
    all_macro_overloads: &HashMap<String, HashMap<String, Vec<(Vec<Param>, BaseType, Vec<Stmt>)>>>,
    debug: bool,
    flatten: bool,
    alias: Option<&str>,
) -> Result<(), String> {
    let env = envs
        .get(dep_name)
        .ok_or_else(|| format!("Error: Module {} not found.", dep_name))?;
    let full_path = dep_name.replace('/', "::");
    let base_name = dep_name.split('/').next_back().unwrap_or(dep_name);
    let mut prefixes = vec![base_name.to_string()];
    if full_path != base_name {
        prefixes.push(full_path);
    }
    if let Some(alias) = alias {
        prefixes = vec![alias.to_string()];
    }

    let symbols = env.borrow().symbols.clone();
    for (sym_name, info) in symbols {
        if info.visibility == Visibility::Public {
            let should_inject = name_matches_import(&sym_name, imports);
            if should_inject {
                if debug {
                    println!("Module {} injected symbol: {}", dep_name, sym_name);
                }
                if flatten || sym_name.contains("::") {
                    analyzer
                        .current_env
                        .borrow_mut()
                        .define(sym_name.clone(), info.clone())
                        .ok();
                }
                if !sym_name.contains("::") {
                    for prefix in &prefixes {
                        let qual = format!("{}::{}", prefix, sym_name);
                        analyzer
                            .current_env
                            .borrow_mut()
                            .define(qual, info.clone())
                            .ok();
                    }
                }
            }
        }
    }
    if let Some(mod_overloads) = all_fn_overloads.get(dep_name) {
        for (fn_name, sigs) in mod_overloads {
            let without_dollar = fn_name.trim_start_matches('$');
            let should_inject = name_matches_import(fn_name, imports)
                || name_matches_import(without_dollar, imports);
            if should_inject {
                if flatten || fn_name.contains("::") {
                    append_unique_fn_signatures(
                        analyzer.fn_overloads.entry(fn_name.clone()).or_default(),
                        sigs,
                    );
                }
                if without_dollar != fn_name {
                    append_unique_fn_signatures(
                        analyzer
                            .fn_overloads
                            .entry(without_dollar.to_string())
                            .or_default(),
                        sigs,
                    );
                }
                for prefix in &prefixes {
                    let qual = format!("{}::{}", prefix, fn_name);
                    append_unique_fn_signatures(
                        analyzer.fn_overloads.entry(qual).or_default(),
                        sigs,
                    );
                }
            }
        }
    }
    if let Some(mod_macro_overloads) = all_macro_overloads.get(dep_name) {
        for (m_name, overloads) in mod_macro_overloads {
            let without_dollar = m_name.trim_start_matches('$');
            let should_inject = name_matches_import(m_name, imports)
                || name_matches_import(without_dollar, imports);
            if should_inject {
                if flatten || m_name.contains("::") {
                    analyzer
                        .macro_overloads
                        .entry(m_name.clone())
                        .or_default()
                        .extend(overloads.clone());
                }
                if without_dollar != m_name {
                    analyzer
                        .macro_overloads
                        .entry(without_dollar.to_string())
                        .or_default()
                        .extend(overloads.clone());
                }
                for prefix in &prefixes {
                    let qual = format!("{}::{}", prefix, m_name);
                    analyzer
                        .macro_overloads
                        .entry(qual)
                        .or_default()
                        .extend(overloads.clone());
                }
            }
        }
    }
    let blueprints = env.borrow().blueprints.clone();
    for (bp_name, bp_data) in blueprints {
        let should_inject = name_matches_import(&bp_name, imports);
        if should_inject {
            if debug {
                println!("Module {} injected blueprint: {}", dep_name, bp_name);
            }
            let mut cur_opt = analyzer.current_env.borrow().lookup_blueprint(&bp_name);
            if let Some(ref mut cur_bp) = cur_opt {
                if cur_bp.fields.is_empty() && !bp_data.fields.is_empty() {
                    cur_bp.fields = bp_data.fields.clone();
                } else {
                    for (k, v) in &bp_data.fields {
                        cur_bp.fields.entry(k.clone()).or_insert(v.clone());
                    }
                }
                if cur_bp.methods.is_empty() && !bp_data.methods.is_empty() {
                    cur_bp.methods = bp_data.methods.clone();
                } else {
                    for (k, v) in &bp_data.methods {
                        cur_bp.methods.entry(k.clone()).or_insert(v.clone());
                    }
                }
                for signature in &bp_data.constructor_overloads {
                    if !cur_bp.constructor_overloads.iter().any(|existing| {
                        make_sig_key(&existing.name, &existing.params)
                            == make_sig_key(&signature.name, &signature.params)
                    }) {
                        cur_bp.constructor_overloads.push(signature.clone());
                    }
                }
                for h in &bp_data.handles {
                    cur_bp.handles.insert(*h);
                }
                for (k, v) in &bp_data.handle_signatures {
                    cur_bp
                        .handle_signatures
                        .entry(k.clone())
                        .or_insert(v.clone());
                }
                for f in &bp_data.private_fields {
                    cur_bp.private_fields.insert(f.clone());
                }
                for m in &bp_data.private_methods {
                    cur_bp.private_methods.insert(m.clone());
                }
                for f in &bp_data.protected_fields {
                    cur_bp.protected_fields.insert(f.clone());
                }
                for m in &bp_data.protected_methods {
                    cur_bp.protected_methods.insert(m.clone());
                }
                for p in &bp_data.parents {
                    if !cur_bp.parents.contains(p) {
                        cur_bp.parents.push(p.clone());
                    }
                }
                if !bp_data.generics.is_empty() {
                    cur_bp.generics = bp_data.generics.clone();
                }
                if flatten || bp_name.contains("::") {
                    define_exported_blueprint(analyzer, bp_name.clone(), cur_bp.clone());
                }
                if !bp_name.contains("::") {
                    for prefix in &prefixes {
                        let qual = format!("{}::{}", prefix, bp_name);
                        define_exported_blueprint(analyzer, qual, cur_bp.clone());
                    }
                }
            } else {
                if flatten || bp_name.contains("::") {
                    define_exported_blueprint(analyzer, bp_name.clone(), bp_data.clone());
                }
                if !bp_name.contains("::") {
                    for prefix in &prefixes {
                        let qual = format!("{}::{}", prefix, bp_name);
                        define_exported_blueprint(analyzer, qual, bp_data.clone());
                    }
                }
            }
        }
    }
    let namespaces = env.borrow().namespaces.clone();
    for (ns_name, ns_env) in namespaces {
        analyzer
            .current_env
            .borrow_mut()
            .define_namespace(ns_name.clone(), Rc::clone(&ns_env));
        if !ns_name.contains("::") {
            for prefix in &prefixes {
                if prefix != &ns_name {
                    let qual = format!("{}::{}", prefix, ns_name);
                    analyzer
                        .current_env
                        .borrow_mut()
                        .define_namespace(qual, Rc::clone(&ns_env));
                }
            }
        }
        let ns_symbols = ns_env.borrow().symbols.clone();
        for (sym_name, info) in ns_symbols {
            if info.visibility == Visibility::Public {
                let qual_sym = format!("{}::{}", ns_name, sym_name);
                analyzer
                    .current_env
                    .borrow_mut()
                    .define_or_update(qual_sym.clone(), info.clone());
                for prefix in &prefixes {
                    let full_qual = format!("{}::{}", prefix, sym_name);
                    analyzer
                        .current_env
                        .borrow_mut()
                        .define_or_update(full_qual, info.clone());
                }
            }
        }
        let ns_blueprints = ns_env.borrow().blueprints.clone();
        for (bp_name, bp_data) in ns_blueprints {
            let qual_bp = format!("{}::{}", ns_name, bp_name);
            define_exported_blueprint(analyzer, qual_bp, bp_data.clone());
            for prefix in &prefixes {
                let full_qual = format!("{}::{}", prefix, bp_name);
                define_exported_blueprint(analyzer, full_qual, bp_data.clone());
            }
        }
    }
    Ok(())
}

fn prune_ast_for_reachability(
    ast: &[Stmt],
    reachable: &HashSet<String>,
    fn_overloads: &HashMap<String, Vec<FnSignature>>,
    is_main_file: bool,
) -> Vec<Stmt> {
    let mut pruned = Vec::new();
    for stmt in ast {
        match stmt {
            Stmt::Declaration(decl) => {
                if let Some(pruned_decl) =
                    prune_decl_for_reachability(decl, reachable, fn_overloads, is_main_file)
                {
                    pruned.push(Stmt::Declaration(pruned_decl));
                }
            }
            other => {
                pruned.push(other.clone());
            }
        }
    }
    pruned
}

fn prune_decl_for_reachability(
    decl: &Decl,
    reachable: &HashSet<String>,
    fn_overloads: &HashMap<String, Vec<FnSignature>>,
    is_main_file: bool,
) -> Option<Decl> {
    match decl {
        Decl::FnDecl { name, params, .. } => {
            if !is_main_file || name == "main" || name.starts_with("__fl_fn_") {
                return Some(decl.clone());
            }
            let sig_key = make_sig_key(name, params);
            let has_multiple_overloads = fn_overloads.get(name).map_or(0, |sigs| {
                let mut distinct = HashSet::new();
                for s in sigs {
                    distinct.insert(make_sig_key(&s.name, &s.params));
                }
                distinct.len()
            }) > 1;

            let suffix = format!("::{}", name);
            let leaf_name = name.rsplit("::").next().unwrap_or(name);
            let leaf_suffix = format!("::{}", leaf_name);
            let is_module_reachable = reachable.contains(name)
                || reachable.iter().any(|symbol| {
                    let base = symbol.split('#').next().unwrap_or(symbol);
                    base == name
                        || base == leaf_name
                        || base.ends_with(&suffix)
                        || base.ends_with(&leaf_suffix)
                });
            let is_kept = if has_multiple_overloads {
                reachable.contains(&sig_key) || is_module_reachable
            } else {
                is_module_reachable
                    || (name.contains("_br") && {
                        let base = name.split("_br").next().unwrap();
                        reachable.contains(base)
                    })
            };

            if is_kept { Some(decl.clone()) } else { None }
        }

        Decl::StructDecl {
            attributes,
            visibility,
            name,
            generics,
            generic_defaults,
            handles,
            public_block,
            private_block,
            protected_block,
            layout_fields,
            handle_block,
            static_block,
            repr_c,
            is_packed,
            deprecated,
            must_use,
            parent,
        } => {
            if !is_main_file {
                return Some(decl.clone());
            }
            if !reachable.contains(name) && !name.starts_with("__fl_") {
                return None;
            }

            // For module files, keep all methods of reachable types.
            let filter_methods = |block: &[Decl]| -> Vec<Decl> {
                block
                    .iter()
                    .filter(|d| match d {
                        Decl::FnDecl { name: m_name, .. } => {
                            let full_m = format!("{}::{}", name, m_name);
                            reachable.contains(&full_m)
                        }
                        _ => true,
                    })
                    .cloned()
                    .collect()
            };

            Some(Decl::StructDecl {
                attributes: attributes.clone(),
                repr_c: *repr_c,
                is_packed: *is_packed,
                deprecated: deprecated.clone(),
                must_use: *must_use,
                parent: parent.clone(),
                visibility: visibility.clone(),
                name: name.clone(),
                generics: generics.clone(),
                generic_defaults: generic_defaults.clone(),
                handles: handles.clone(),
                public_block: filter_methods(public_block),
                private_block: filter_methods(private_block),
                protected_block: filter_methods(protected_block),
                layout_fields: layout_fields.clone(),
                handle_block: handle_block.clone(),
                static_block: filter_methods(static_block),
            })
        }

        Decl::ImplDecl {
            attributes,
            target,
            target_generics,
            is_handle_impl,
            methods,
            handle_block,
            static_block,
        } => {
            // If the target type is reachable, keep its impl methods
            if reachable.contains(target) || target.starts_with("__fl_") {
                return Some(decl.clone());
            }

            let filter_methods: Vec<Decl> = methods
                .iter()
                .filter(|d| match d {
                    Decl::FnDecl { name: m_name, .. } => {
                        let full_m = format!("{}::{}", target, m_name);
                        m_name.starts_with("fastlang_base_")
                            || reachable.contains(&full_m)
                            || reachable.contains(m_name)
                    }
                    _ => true,
                })
                .cloned()
                .collect();

            let filter_statics: Vec<Decl> = static_block
                .iter()
                .filter(|d| match d {
                    Decl::FnDecl { name: m_name, .. } => {
                        let full_m = format!("{}::{}", target, m_name);
                        reachable.contains(&full_m) || reachable.contains(m_name)
                    }
                    _ => true,
                })
                .cloned()
                .collect();

            if filter_methods.is_empty() && handle_block.is_empty() && filter_statics.is_empty() {
                None
            } else {
                Some(Decl::ImplDecl {
                    attributes: attributes.clone(),
                    target: target.clone(),
                    target_generics: target_generics.clone(),
                    is_handle_impl: *is_handle_impl,
                    methods: filter_methods,
                    handle_block: handle_block.clone(),
                    static_block: filter_statics,
                })
            }
        }

        Decl::EnumDecl {
            attributes,
            visibility,
            name,
            underlying_type,
            generics,
            generic_defaults,
            handles,
            handle_block,
            variants,
            deprecated,
        } => {
            if !is_main_file {
                return Some(decl.clone());
            }
            if !reachable.contains(name) && !name.starts_with("__fl_") {
                return None;
            }

            Some(Decl::EnumDecl {
                attributes: attributes.clone(),
                deprecated: deprecated.clone(),
                visibility: visibility.clone(),
                name: name.clone(),
                underlying_type: underlying_type.clone(),
                generics: generics.clone(),
                generic_defaults: generic_defaults.clone(),
                handles: handles.clone(),
                handle_block: handle_block.clone(),
                variants: variants.clone(),
            })
        }

        Decl::BlueprintDecl { name, .. } => {
            if !reachable.contains(name) && !name.starts_with("__fl_") {
                return None;
            }
            Some(decl.clone())
        }

        Decl::ObjectDecl { name, .. } => {
            if !reachable.contains(name) {
                return None;
            }
            Some(decl.clone())
        }

        Decl::ExternFnDecl { name, alias, .. } => {
            let is_kept =
                reachable.contains(name) || alias.as_ref().is_some_and(|a| reachable.contains(a));
            if is_kept { Some(decl.clone()) } else { None }
        }

        Decl::ExternBlockDecl { abi, header, decls } => {
            let filtered_decls: Vec<Decl> = decls
                .iter()
                .filter_map(|d| {
                    prune_decl_for_reachability(d, reachable, fn_overloads, is_main_file)
                })
                .collect();
            if filtered_decls.is_empty() {
                None
            } else {
                Some(Decl::ExternBlockDecl {
                    abi: abi.clone(),
                    header: header.clone(),
                    decls: filtered_decls,
                })
            }
        }

        Decl::VarDecl { name, .. } => {
            if is_main_file {
                Some(decl.clone())
            } else {
                if reachable.contains(name) {
                    Some(decl.clone())
                } else {
                    None
                }
            }
        }

        Decl::FnAliasDecl { name, target, .. } => {
            if is_main_file || reachable.contains(name) || reachable.contains(target) {
                Some(decl.clone())
            } else {
                None
            }
        }

        _ => Some(decl.clone()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|arg| {
        matches!(arg.as_str(), "--version" | "--v" | "-v")
    }) {
        println!("fast_lang {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if cli::handle_subcommands(&args) {
        return;
    }

    let options = match cli::parse_cli(&args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let cli::CliOptions {
        path,
        manifest_info: _,
        manifest,
        project_root,
        target,
        custom_includes,
        backend,
        emit_ir: _emit_ir,
        ir_output_file: _ir_output_file,
        emit_cpp,
        debug,
        use_aot,
        custom_output,
        ast_output_file,
        emit_ast,
        expanded_output_file,
        emit_expanded,
        clean_artifacts,
        debug_errors,
        timings: timings_enabled,
        backend_explicit: _backend_explicit,
        run_after_compile,
        run_target,
        is_build_cmd: _,
        run_args,
        is_test_file: _,
        is_module_project,
    } = options;

    let mut timings = PipelineTimings::new(timings_enabled);

    let mut loader = match (&project_root, &manifest) {
        (Some(root), Some(m)) => {
            loader::ProjectLoader::new_with_project(root.clone(), Some(m.clone()))
        }
        _ => loader::ProjectLoader::new(),
    };
    for inc in custom_includes {
        loader.include_paths.push(inc);
    }
    loader.verbose = debug;

    let load_started = Instant::now();
    let mut program = match loader.load(&path, target.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    };
    timings.record("lex_parse_ms", load_started);
    timings.record("module_load_ms", load_started);

    if debug {
        println!("AST Length: {}", program.main_ast.len());
        std::fs::write("ast_debug.txt", format!("{:#?}", program.main_ast)).unwrap();
    }

    if let Some(run_name) = run_target.as_deref() {
        let mut selected: Option<(String, BaseType)> = None;
        for statement in &program.main_ast {
            if let Stmt::Declaration(Decl::FnDecl {
                name,
                params,
                return_type,
                attributes,
                ..
            }) = statement
                && attributes.iter().any(|attribute| {
                    crate::middle_end::interpreter::attributes::AttributeRegistry::run_target(
                        attribute,
                    )
                    .is_some_and(|target| target == run_name)
                })
            {
                if !params.is_empty() {
                    eprintln!(
                        "Error: #[run({})] function '{}' must not take parameters.",
                        run_name, name
                    );
                    std::process::exit(1);
                }
                if selected.is_some() {
                    eprintln!("Error: multiple functions use #[run({})].", run_name);
                    std::process::exit(1);
                }
                selected = Some((name.clone(), return_type.clone()));
            }
        }
        for module in &program.modules {
            for statement in &module.ast {
                if let Stmt::Declaration(Decl::FnDecl {
                    name,
                    params,
                    return_type,
                    attributes,
                    ..
                }) = statement
                    && attributes.iter().any(|attribute| {
                        crate::middle_end::interpreter::attributes::AttributeRegistry::run_target(
                            attribute,
                        )
                        .is_some_and(|target| target == run_name)
                    })
                {
                    if !params.is_empty() {
                        eprintln!(
                            "Error: #[run({})] function '{}' must not take parameters.",
                            run_name, name
                        );
                        std::process::exit(1);
                    }
                    if selected.is_some() {
                        eprintln!("Error: multiple functions use #[run({})].", run_name);
                        std::process::exit(1);
                    }
                    let module_scope = module.name.replace('/', "::");
                    selected = Some((format!("{}::{}", module_scope, name), return_type.clone()));
                }
            }
        }
        let Some((function_name, return_type)) = selected else {
            eprintln!(
                "Error: no function annotated with #[run({})] was found.",
                run_name
            );
            std::process::exit(1);
        };
        // Keep a module-qualified run target structured in the AST.  Passing
        // `entrypoints::module_entrypoint` as one Identifier happens to work
        // for the interpreter, but the C99 backend emits identifiers
        // verbatim and therefore produces invalid C.  NamespaceAccess lets
        // each backend apply its own name-mangling rules.
        let callee = if let Some((namespace, name)) = function_name.rsplit_once("::") {
            Expr::NamespaceAccess {
                namespace: namespace.to_string(),
                property: Box::new(Expr::Identifier(name.to_string())),
            }
        } else {
            Expr::Identifier(function_name)
        };
        let call = Expr::Call {
            callee: Box::new(callee),
            generics: Vec::new(),
            args: Vec::new(),
        };
        let main_body = if return_type == BaseType::Void {
            vec![
                Stmt::ExpressionStmt(call),
                Stmt::ReturnStmt(Some(Expr::LiteralInt(0))),
            ]
        } else {
            vec![Stmt::ReturnStmt(Some(call))]
        };
        let mut replaced_main = false;
        for statement in &mut program.main_ast {
            if let Stmt::Declaration(Decl::FnDecl { name, body, .. }) = statement
                && name == "main"
            {
                *body = main_body.clone();
                replaced_main = true;
                break;
            }
        }
        if !replaced_main {
            program.main_ast.push(Stmt::Declaration(Decl::FnDecl {
                attributes: Vec::new(),
                is_inline: false,
                is_instance: false,
                extern_name: None,
                deprecated: None,
                must_use: false,
                visibility: crate::frontend::parser::ast::Visibility::Private,
                is_abstract: false,
                is_prototype: false,
                name: "main".to_string(),
                generics: Vec::new(),
                generic_defaults: Vec::new(),
                params: Vec::new(),
                return_type: BaseType::Int(crate::frontend::parser::ast::Size::S32),
                body: main_body,
                labels: Vec::new(),
                handle_block: Vec::new(),
            }));
        }
    }

    if emit_ast {
        let json_str = ast_to_json_string(&program.main_ast);
        if let Some(out_f) = ast_output_file {
            std::fs::write(&out_f, &json_str).expect("Failed to write AST JSON file");
            println!("AST exported successfully to {}", out_f);
        } else {
            println!("{}", json_str);
        }
        return;
    }

    let macro_attr_started = Instant::now();
    let mut user_attribute_interpreter = Interpreter::new();
    user_attribute_interpreter.load_from_program(&program.main_ast, &program.modules);
    let mut attribute_asts: Vec<&mut Vec<Stmt>> = program
        .modules
        .iter_mut()
        .map(|module| &mut module.ast)
        .collect();
    attribute_asts.push(&mut program.main_ast);
    if let Err(error) = user_attribute_interpreter.expand_user_attributes(&mut attribute_asts) {
        eprintln!("{}", error);
        std::process::exit(1);
    }
    if let Err(error) =
        crate::middle_end::interpreter::attributes::evaluate_program_attributes(&mut attribute_asts)
    {
        eprintln!("{}", error);
        std::process::exit(1);
    }
    timings.record("macro_attr_expand_ms", macro_attr_started);

    let semantic_started = Instant::now();
    let mut envs: HashMap<String, Rc<RefCell<Environment>>> = HashMap::new();
    let mut all_fn_overloads: HashMap<String, HashMap<String, Vec<FnSignature>>> = HashMap::new();
    let mut all_macro_overloads: HashMap<
        String,
        HashMap<String, Vec<(Vec<Param>, BaseType, Vec<Stmt>)>>,
    > = HashMap::new();
    let mut analyzed_modules = HashSet::new();

    let mut all_module_dep_graphs: HashMap<String, HashSet<String>> = HashMap::new();
    let mut all_module_type_hierarchies: HashMap<String, String> = HashMap::new();

    // Analyze dependency modules in dependency order (e.g. std before std/list).
    while analyzed_modules.len() < program.modules.len() {
        let mut progressed = false;
        for module in &program.modules {
            if analyzed_modules.contains(&module.name) {
                continue;
            }

            let deps = loader.collect_deps_from_ast(&module.ast);
            if !deps
                .iter()
                .all(|dep| analyzed_modules.contains(&dep.module))
            {
                continue;
            }

            if debug {
                println!("Analyzing module: {}", module.name);
            }
            let mut analyzer = SemanticAnalyzer::new(program.global_metadata.clone());
            analyzer.target_backend = backend.clone();
            analyzer.diagnostics.current_file = module.name.clone();
            if envs.contains_key("std/types") && module.name != "std/types" {
                inject_module_exports(
                    &mut analyzer,
                    "std/types",
                    &None,
                    &envs,
                    &all_fn_overloads,
                    &all_macro_overloads,
                    debug,
                    true,
                    None,
                )
                .ok();
            }
            if envs.contains_key("std") && module.name != "std" {
                inject_module_exports(
                    &mut analyzer,
                    "std",
                    &None,
                    &envs,
                    &all_fn_overloads,
                    &all_macro_overloads,
                    debug,
                    true,
                    None,
                )
                .ok();
            }
            for spec in &deps {
                let flatten = spec.glob;
                if let Err(e) = inject_module_exports(
                    &mut analyzer,
                    &spec.module,
                    &spec.imports,
                    &envs,
                    &all_fn_overloads,
                    &all_macro_overloads,
                    debug,
                    flatten,
                    spec.alias.as_deref(),
                ) {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            }

            if let Err(e) = analyzer.analyze(&module.ast) {
                let mod_file = loader
                    .resolve_path(&module.name)
                    .unwrap_or_else(|| format!("{}.fast", module.name));
                let mod_source = std::fs::read_to_string(&mod_file).ok();
                report_semantic_error(&mod_file, mod_source.as_deref(), &e);
                std::process::exit(1);
            }
            for (k, v) in analyzer.dependency_graph {
                all_module_dep_graphs.entry(k).or_default().extend(v);
            }
            for (k, v) in analyzer.type_hierarchy {
                all_module_type_hierarchies.insert(k, v);
            }
            let (export_env, export_fn_overloads, export_macro_overloads) = filtered_module_exports(
                &module.ast,
                &analyzer.current_env,
                &analyzer.fn_overloads,
                &analyzer.macro_overloads,
                &deps,
                &envs,
                &all_fn_overloads,
                &all_macro_overloads,
            );
            envs.insert(module.name.clone(), export_env);
            all_fn_overloads.insert(module.name.clone(), export_fn_overloads);
            all_macro_overloads.insert(module.name.clone(), export_macro_overloads);
            analyzed_modules.insert(module.name.clone());
            progressed = true;
        }

        if !progressed {
            eprintln!("Error: cyclic or missing module dependencies detected.");
            std::process::exit(1);
        }
    }

    // Analyze main file
    if debug {
        println!("\n=== Semantic Analysis ===");
    }
    let mut main_analyzer = SemanticAnalyzer::new(program.global_metadata.clone());
    main_analyzer.target_backend = backend.clone();
    main_analyzer.diagnostics.current_file = path.clone();
    main_analyzer.diagnostics.source_code = std::fs::read_to_string(&path).ok();
    main_analyzer.scope.current_context = Some("main".to_string());
    main_analyzer.diagnostics.debug_errors = debug_errors;
    for (k, v) in all_module_dep_graphs {
        main_analyzer
            .dependency_graph
            .entry(k)
            .or_default()
            .extend(v);
    }
    for (k, v) in all_module_type_hierarchies {
        main_analyzer.type_hierarchy.insert(k, v);
    }

    if envs.contains_key("std/types") {
        inject_module_exports(
            &mut main_analyzer,
            "std/types",
            &None,
            &envs,
            &all_fn_overloads,
            &all_macro_overloads,
            debug,
            true,
            None,
        )
        .ok();
    }
    if envs.contains_key("std") {
        inject_module_exports(
            &mut main_analyzer,
            "std",
            &None,
            &envs,
            &all_fn_overloads,
            &all_macro_overloads,
            debug,
            true,
            None,
        )
        .ok();
    }

    // Inject exported symbols from main's imports
    for spec in &program.main_deps {
        let flatten = spec.glob;
        if let Err(e) = inject_module_exports(
            &mut main_analyzer,
            &spec.module,
            &spec.imports,
            &envs,
            &all_fn_overloads,
            &all_macro_overloads,
            debug,
            flatten,
            spec.alias.as_deref(),
        ) {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    }

    for stmt in &program.main_ast {
        if let Stmt::Declaration(Decl::Import {
            module_path,
            abi: Some(abi),
            ..
        }) = stmt
        {
            let mod_str = module_path.join("/");
            println!(
                "Including external library <{}> (ABI: @{})...",
                mod_str, abi
            );
        }
    }

    match main_analyzer.analyze(&program.main_ast) {
        Ok(_) => {
            if debug {
                println!("Semantic Analysis Passed successfully!");
            }
        }
        Err(e) => {
            report_semantic_error(&path, main_analyzer.diagnostics.source_code.as_deref(), &e);
            std::process::exit(1);
        }
    }
    timings.record("semantic_ms", semantic_started);

    if debug_errors {
        println!("Debug Errors check finished. No critical errors found.");
        return;
    }

    let mut declared_fn_names = HashSet::new();
    for module in &program.modules {
        for stmt in &module.ast {
            if let Stmt::Declaration(decl) = stmt {
                collect_decl_fn_names(decl, "", &mut declared_fn_names);
            }
        }
    }
    for stmt in &program.main_ast {
        if let Stmt::Declaration(decl) = stmt {
            collect_decl_fn_names(decl, "", &mut declared_fn_names);
        }
    }

    let mut combined_fn_overloads: HashMap<String, Vec<FnSignature>> = HashMap::new();
    for mod_overloads in all_fn_overloads.values() {
        for (fn_name, sigs) in mod_overloads {
            if declared_fn_names.contains(fn_name) {
                append_unique_fn_signatures(
                    combined_fn_overloads.entry(fn_name.clone()).or_default(),
                    sigs,
                );
            }
        }
    }

    for (fn_name, sigs) in &main_analyzer.fn_overloads {
        if declared_fn_names.contains(fn_name) {
            append_unique_fn_signatures(
                combined_fn_overloads.entry(fn_name.clone()).or_default(),
                sigs,
            );
        }
    }

    let mut reachable_symbols = main_analyzer.get_reachable_symbols();

    // Compile-Time AST Evaluation & Constant Folding Pass via Interpreter
    let comptime_started = Instant::now();
    let mut interp = Interpreter::new();
    interp.target_backend = backend.clone();
    interp.current_env = Some(main_analyzer.current_env.clone());

    interp.fn_overloads = combined_fn_overloads.clone();
    interp.load_from_program(&program.main_ast, &program.modules);
    interp.load_functions_from_env(&main_analyzer.current_env.borrow());
    interp.snapshot_compile_functions();
    for module in &mut program.modules {
        if let Err(e) = interp.evaluate_ast(&mut module.ast) {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    }
    if let Err(e) = interp.evaluate_ast(&mut program.main_ast) {
        eprintln!("{}", e);
        std::process::exit(1);
    }

    // Post-expansion sweep: drop compile-time-only declarations and clear raw
    // attributes (already lowered into AST flags) before any backend runs.
    for module in &mut program.modules {
        crate::middle_end::interpreter::backend_ready::sweep_compile_time_nodes(&mut module.ast);
    }
    crate::middle_end::interpreter::backend_ready::sweep_compile_time_nodes(&mut program.main_ast);

    if debug {
        println!("\n=== Reachable Symbols (Tree-Shaking) ===");
        let mut sorted_reachable: Vec<_> = reachable_symbols.iter().collect();
        sorted_reachable.sort();
        for sym in sorted_reachable {
            println!("  reachable: {}", sym);
        }
    }
    timings.record("comptime_fold_ms", comptime_started);

    if emit_expanded {
        let json_str = ast_to_json_string_with_options(
            &program.main_ast,
            &JsonOptions {
                strip_spans_ctxt: true,
            },
        );
        if let Some(out_f) = expanded_output_file {
            std::fs::write(&out_f, &json_str).expect("Failed to write expanded AST JSON file");
            println!("Expanded AST exported successfully to {}", out_f);
        } else {
            println!("{}", json_str);
        }
        return;
    }

    // The interpreter backend is deliberately executed after parsing,
    // semantic analysis, macro expansion, and compile-time evaluation.  This
    // keeps the runtime VM independent from parser/semantic shortcuts while
    // still giving it the same validated program that native backends see.
    if backend == "interpreter" {
        let interpreter_started = Instant::now();
        if debug {
            println!("\n=== Execution (Value interpreter) ===");
        }
        let module_asts: Vec<Vec<Stmt>> = program
            .modules
            .iter()
            .map(|module| module.ast.clone())
            .collect();
        let mut value_interpreter =
            crate::middle_end::interpreter::ValueInterpreter::new(&program.main_ast, &module_asts);
        match value_interpreter.run() {
            Ok(value) => {
                // Match native backend process semantics: the value returned
                // by `main` is the process exit status.  Validation-only
                // interpreter invocations must remain side-effect free.
                if run_after_compile {
                    let exit_code = match value {
                        crate::middle_end::interpreter::Value::Int(value) => {
                            Some(value.clamp(0, 255) as i32)
                        }
                        crate::middle_end::interpreter::Value::UInt(value) => {
                            Some(value.min(255) as i32)
                        }
                        _ => None,
                    };
                    if let Some(exit_code) = exit_code {
                        std::process::exit(exit_code);
                    }
                }
                if !run_after_compile {
                    println!("Interpreter validation successful.");
                }
            }
            Err(error) => {
                if !_backend_explicit && error.is_unsupported() {
                    let mut fallback = args.clone();
                    fallback.retain(|argument| argument != "--backend" && argument != "-b");
                    fallback.push("--backend".to_string());
                    fallback.push("c99".to_string());
                    let status = std::process::Command::new(&fallback[0])
                        .args(&fallback[1..])
                        .status();
                    match status {
                        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
                        Err(spawn_error) => {
                            eprintln!("Interpreter fallback to C99 failed: {}", spawn_error);
                            std::process::exit(1);
                        }
                    }
                }
                eprintln!("Interpreter execution failed: {}", error.with_expansion());
                std::process::exit(1);
            }
        }
        timings.record("codegen_or_interp_ms", interpreter_started);
        return;
    }

    if let Err(e) = crate::middle_end::interpreter::backend_ready::assert_backend_ready(&program) {
        eprintln!("{}", e);
        std::process::exit(1);
    }

    // Code Generation
    let (out_path, exe_path, build_dir, out_path_base) = if let Some(ref out) = custom_output {
        if out.ends_with(".cpp") {
            let exe =
                out.trim_end_matches(".cpp").to_string() + if cfg!(windows) { ".exe" } else { "" };
            let p = std::path::Path::new(out);
            let b_dir = p.parent().unwrap_or(std::path::Path::new("")).to_path_buf();
            let stem = p
                .file_stem()
                .unwrap_or(std::ffi::OsStr::new("output"))
                .to_string_lossy();
            let base = b_dir
                .join(format!("{}", stem))
                .to_string_lossy()
                .into_owned();
            (out.clone(), exe, b_dir, base)
        } else if out.ends_with(".exe") || out.ends_with(".out") {
            let p = std::path::Path::new(out);
            let b_dir = p.parent().unwrap_or(std::path::Path::new("")).to_path_buf();
            let stem = p
                .file_stem()
                .unwrap_or(std::ffi::OsStr::new("output"))
                .to_string_lossy();
            let cpp = b_dir
                .join(format!("{}.cpp", stem))
                .to_string_lossy()
                .into_owned();
            let base = b_dir
                .join(format!("{}", stem))
                .to_string_lossy()
                .into_owned();
            (cpp, out.clone(), b_dir, base)
        } else {
            let out_p = std::path::Path::new(out);
            if out_p.is_dir() || !out.contains('.') {
                let _ = std::fs::create_dir_all(out_p);
                let stem = std::path::Path::new(&path)
                    .file_stem()
                    .unwrap_or(std::ffi::OsStr::new("output"))
                    .to_string_lossy();
                let cpp = out_p
                    .join(format!("{}.cpp", stem))
                    .to_string_lossy()
                    .into_owned();
                let exe = out_p
                    .join(if cfg!(windows) {
                        format!("{}.exe", stem)
                    } else {
                        format!("{}", stem)
                    })
                    .to_string_lossy()
                    .into_owned();
                let base = out_p
                    .join(format!("{}", stem))
                    .to_string_lossy()
                    .into_owned();
                (cpp, exe, out_p.to_path_buf(), base)
            } else {
                let b_dir = out_p
                    .parent()
                    .unwrap_or(std::path::Path::new(""))
                    .to_path_buf();
                let base = out.clone();
                (out.clone() + ".cpp", out.clone(), b_dir, base)
            }
        }
    } else {
        let source_path = std::path::Path::new(&path);
        let b_dir = if let Some(ref root) = project_root {
            root.join("build")
        } else {
            let parent_dir = source_path.parent().unwrap_or(std::path::Path::new(""));
            parent_dir.join("build")
        };
        let stem = if let Some(ref m) = manifest {
            std::borrow::Cow::Borrowed(m.package.name.as_str())
        } else {
            source_path
                .file_stem()
                .unwrap_or(std::ffi::OsStr::new("output"))
                .to_string_lossy()
        };
        if !b_dir.exists() {
            std::fs::create_dir_all(&b_dir).unwrap();
        }
        let cpp = b_dir
            .join(format!("{}.cpp", stem))
            .to_string_lossy()
            .into_owned();
        let exe = b_dir
            .join(if cfg!(windows) {
                format!("{}.exe", stem)
            } else {
                format!("{}", stem)
            })
            .to_string_lossy()
            .into_owned();
        let base = b_dir
            .join(format!("{}", stem))
            .to_string_lossy()
            .into_owned();
        (cpp, exe, b_dir, base)
    };

    let lib_dir = build_dir.join("lib");
    let clib_dir = build_dir.join("clib");
    let _ = std::fs::create_dir_all(&lib_dir);
    let _ = std::fs::create_dir_all(&clib_dir);

    let mut used_ast_sets = Vec::with_capacity(program.modules.len() + 1);
    used_ast_sets.push(program.main_ast.as_slice());
    for module in &program.modules {
        used_ast_sets.push(module.ast.as_slice());
    }
    let (used_headers, used_clib_sources) = collect_used_clib_sources(&used_ast_sets);

    // Copy C library headers/sources to build/clib
    let std_dirs = loader::get_std_dirs();
    let std_clib = std_dirs.iter().map(|d| d.join("clib")).find(|p| p.exists());
    if let Some(ref clib_src) = std_clib {
        for entry in std::fs::read_dir(clib_src).into_iter().flatten().flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let is_dll = entry
                .path()
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("dll"));
            if !used_headers.contains(&file_name)
                && !used_clib_sources.contains(&file_name)
                && !is_dll
            {
                continue;
            }
            let target2 = clib_dir.join(entry.file_name());
            let should_copy = if target2.exists() {
                std::fs::read(entry.path()).ok() != std::fs::read(&target2).ok()
            } else {
                true
            };
            if should_copy {
                let _ = std::fs::copy(entry.path(), target2);
            }
        }
    }

    // Runtime headers are emitted after code generation discovers actual helper use.
    let _ = std::fs::remove_file(clib_dir.join("fast_runtime.h"));

    // Collect only C sources/objects required by C imports in the loaded program.
    let mut clib_c_files = Vec::new();
    let mut clib_o_files = Vec::new();
    let mut clib_link_sources = Vec::new();
    if clib_dir.exists() {
        for entry in std::fs::read_dir(&clib_dir).into_iter().flatten().flatten() {
            let p = entry.path();
            let file_name = p.file_name().and_then(|name| name.to_str()).unwrap_or("");
            if p.extension().and_then(|e| e.to_str()) == Some("o")
                && used_clib_sources.contains(file_name)
            {
                clib_o_files.push(p);
            }
        }
        for entry in std::fs::read_dir(&clib_dir).into_iter().flatten().flatten() {
            let p = entry.path();
            let file_name = p.file_name().and_then(|name| name.to_str()).unwrap_or("");
            if p.extension().and_then(|e| e.to_str()) == Some("c")
                && used_clib_sources.contains(file_name)
            {
                clib_link_sources.push(p.clone());
                let o_path = p.with_extension("o");
                if source_needs_rebuild(&p, &o_path) {
                    clib_c_files.push(p);
                }
            }
        }
    }

    let check_pkg_dirs = [
        manifest
            .as_ref()
            .and_then(|m| project_root.as_ref().map(|r| m.get_packages_dir(r))),
        Some(std::path::PathBuf::from("packages")),
    ];
    for p_dir in check_pkg_dirs.iter().flatten() {
        if p_dir.exists()
            && used_clib_sources
                .iter()
                .any(|name| name.starts_with("sqlite3"))
        {
            let sqlite_dir = p_dir.join("sqlite3");
            if sqlite_dir.exists() {
                for f in std::fs::read_dir(&sqlite_dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    let p = f.path();
                    let file_name = p.file_name().and_then(|name| name.to_str()).unwrap_or("");
                    if used_clib_sources.contains(file_name) {
                        if p.extension().and_then(|e| e.to_str()) == Some("o") {
                            clib_o_files.push(p);
                        } else if p.extension().and_then(|e| e.to_str()) == Some("c") {
                            clib_link_sources.push(p.clone());
                            let o_path = p.with_extension("o");
                            if source_needs_rebuild(&p, &o_path) {
                                clib_c_files.push(p);
                            }
                        }
                    }
                }
            }
        }
    }
    if clib_dir.exists() {
        for entry in std::fs::read_dir(&clib_dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("c")
                && !clib_link_sources.contains(&path)
            {
                clib_link_sources.push(path);
            }
        }
    }

    let clib_dll_files = if cfg!(windows) {
        let mut dll_search_dirs = vec![clib_dir.clone()];
        dll_search_dirs.extend(check_pkg_dirs.iter().flatten().cloned());
        collect_dll_files(&dll_search_dirs)
    } else {
        Vec::new()
    };

    let compiled_clib_c_files = clib_c_files.clone();
    let compiler_flags = vec![
        "-c".to_string(),
        "-std=c99".to_string(),
        "-I.".to_string(),
        include_flag(&build_dir).unwrap_or_default(),
        include_flag(&lib_dir).unwrap_or_default(),
        "-Isrc/std".to_string(),
        "-Isrc".to_string(),
    ];
    let compile_jobs: Vec<_> = compiled_clib_c_files
        .iter()
        .map(|source| (source.clone(), source.with_extension("o")))
        .collect();
    let next = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let results = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    std::thread::scope(|scope| {
        let build_dir_ref = &build_dir;
        let lib_dir_ref = &lib_dir;
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(compile_jobs.len().max(1));
        for _ in 0..workers {
            let next = std::sync::Arc::clone(&next);
            let results = std::sync::Arc::clone(&results);
            let jobs = &compile_jobs;
            let flags = &compiler_flags;
            let build_dir = build_dir_ref;
            let lib_dir = lib_dir_ref;
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((source, object)) = jobs.get(index) else {
                        break;
                    };
                    let hash_path = object.with_extension("o.hash");
                    let mut hash = 0xcbf29ce484222325u64;
                    let mut bytes = std::fs::read(source).unwrap_or_default();
                    // Local include bytes participate so header edits invalidate their dependents.
                    let source_text = String::from_utf8_lossy(&bytes).into_owned();
                    for line in source_text.lines() {
                        let Some(include) = line
                            .trim()
                            .strip_prefix("#include \"")
                            .and_then(|s| s.strip_suffix('\"'))
                        else {
                            continue;
                        };
                        for directory in [
                            source.parent().unwrap_or(std::path::Path::new(".")),
                            build_dir.as_path(),
                            lib_dir.as_path(),
                        ] {
                            let header = directory.join(include);
                            if let Ok(header_bytes) = std::fs::read(header) {
                                bytes.extend(header_bytes);
                                break;
                            }
                        }
                    }
                    bytes.extend_from_slice(b"gcc");
                    for flag in flags {
                        bytes.extend_from_slice(flag.as_bytes());
                        bytes.push(0);
                    }
                    for byte in bytes {
                        hash ^= u64::from(byte);
                        hash = hash.wrapping_mul(0x100000001b3);
                    }
                    let digest = format!("{hash:016x}");
                    if object.is_file()
                        && std::fs::read_to_string(&hash_path).is_ok_and(|old| old.trim() == digest)
                    {
                        results.lock().unwrap().push(Ok(object.clone()));
                        continue;
                    }
                    let outcome = std::process::Command::new("gcc")
                        .arg("-c")
                        .arg(source)
                        .arg("-o")
                        .arg(object)
                        .args(flags.iter().skip(1))
                        .status()
                        .map_err(|e| {
                            format!("Could not compile C dependency {}: {e}", source.display())
                        })
                        .and_then(|status| {
                            if status.success() {
                                std::fs::write(&hash_path, digest).map_err(|e| e.to_string())
                            } else {
                                Err(format!(
                                    "C dependency compilation failed for {}",
                                    source.display()
                                ))
                            }
                        })
                        .map(|_| object.clone());
                    results.lock().unwrap().push(outcome);
                }
            });
        }
    });
    let compile_results = std::mem::take(&mut *results.lock().unwrap());
    for result in compile_results {
        match result {
            Ok(object) if !clib_o_files.contains(&object) => clib_o_files.push(object),
            Ok(_) => {}
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
    }
    if backend == "cranelift" {
        if debug {
            println!("\n=== Code Generation (Cranelift IR) ===");
        }

        // Modular Compilation:
        // Compile each loaded module into its own .o object file in lib_dir
        let mut module_obj_files = Vec::new();

        for m in &program.modules {
            let mod_safe_name = m.name.replace(['/', '\\', '-'], "_");
            let mod_out_o = lib_dir
                .join(format!("{}.o", mod_safe_name))
                .to_string_lossy()
                .into_owned();

            if use_aot {
                let mut mod_backend = CraneliftAotBackend::new();
                mod_backend.compile_ast(&m.ast);
                mod_backend.finalize(&mod_out_o);
                module_obj_files.push(mod_out_o);
            }
        }

        if use_aot {
            let out_o = format!("{}.o", out_path_base);

            let mut aot_backend = CraneliftAotBackend::new();
            aot_backend.compile_ast(&program.main_ast);
            aot_backend.finalize(&out_o);

            println!("Linking {} into {}...", out_o, exe_path);
            let mut gcc_cmd = std::process::Command::new("gcc");
            gcc_cmd.arg(&out_o);
            for mod_o in &module_obj_files {
                gcc_cmd.arg(mod_o);
            }
            for c_file in &clib_c_files {
                gcc_cmd.arg(c_file);
            }
            for o_file in &clib_o_files {
                gcc_cmd.arg(o_file);
            }
            for dll in &clib_dll_files {
                gcc_cmd.arg(dll);
            }
            gcc_cmd.arg("-Wl,--gc-sections").arg("-o").arg(&exe_path);
            let linker_status = gcc_cmd.status();

            match linker_status {
                Ok(s) if s.success() => {
                    println!("Native compilation successful! Executable is {}", exe_path);
                    copy_clib_dlls_next_to_exe(&clib_dll_files, &exe_path);
                    if run_after_compile {
                        let mut run_cmd = std::process::Command::new(&exe_path);
                        run_cmd.args(&run_args);
                        match run_cmd.status() {
                            Ok(r_status) => {
                                if let Some(code) = r_status.code()
                                    && code != 0
                                {
                                    std::process::exit(code);
                                }
                            }
                            Err(e) => {
                                eprintln!("Failed to execute '{}': {}", exe_path, e);
                                std::process::exit(1);
                            }
                        }
                    }
                }
                _ => {
                    eprintln!("Linker failed to produce executable from {}", out_o);
                }
            }
        } else {
            let mut cl_backend = cranelift::CraneliftBackend::new();
            cl_backend.compile_ast(&program.main_ast);
            cl_backend.finalize();
            println!("Cranelift JIT execution completed!");
        }
        return;
    }

    let codegen_started = Instant::now();
    if backend == "c99" {
        if debug {
            println!("\n=== Code Generation (C99) ===");
        }
        let semantic_reachable_symbols = reachable_symbols.clone();
        let mut c99_main_ast = program.main_ast.clone();
        let mut c99_modules = program.modules.clone();
        if let Err(error) = crate::middle_end::monomorphize::monomorphize_program(
            &mut c99_main_ast,
            &mut c99_modules,
        ) {
            eprintln!("C99 monomorphization failed: {}", error);
            std::process::exit(1);
        }
        crate::middle_end::monomorphize::resolve_program_defaults_c99(
            &mut c99_main_ast,
            &mut c99_modules,
        );
        timings.record("monomorphize_ms", codegen_started);
        let expanded_modules: Vec<&crate::loader::LoadedModule> = c99_modules.iter().collect();
        match crate::backend::c::generator::C99Generator::collect_post_expansion_reachable_names(
            &expanded_modules,
            &c99_main_ast,
        ) {
            Ok(names) => reachable_symbols.extend(names),
            Err(error) => {
                eprintln!("C99 reachability scan failed: {}", error);
                std::process::exit(1);
            }
        }
        let called_bases: HashSet<String> = reachable_symbols
            .iter()
            .map(|symbol| symbol.split('#').next().unwrap_or(symbol))
            .map(|symbol| symbol.rsplit("::").next().unwrap_or(symbol).to_string())
            .collect();
        let mut module_fn_names = HashSet::new();
        for module in &c99_modules {
            for stmt in &module.ast {
                if let Stmt::Declaration(decl) = stmt {
                    collect_decl_fn_names(decl, "", &mut module_fn_names);
                }
            }
        }
        reachable_symbols.extend(
            module_fn_names
                .into_iter()
                .filter(|name| called_bases.contains(name.rsplit("::").next().unwrap_or(name))),
        );
        // Use the same reachability-pruned program as the C++ backend.
        // Main AST is pruned for non-module projects; module ASTs are pruned
        // with is_main_file=false (keeps all methods of reachable types).
        let pruned_main_ast = if is_module_project {
            program.main_ast.clone()
        } else {
            prune_ast_for_reachability(
                &c99_main_ast,
                &reachable_symbols,
                &combined_fn_overloads,
                true,
            )
        };
        let pruned_modules: Vec<crate::loader::LoadedModule> = c99_modules
            .iter()
            .map(|m| {
                // Filter @compile:: functions (same as C++ backend).
                let filtered_ast: Vec<Stmt> = m
                    .ast
                    .iter()
                    .filter_map(|stmt| match stmt {
                        Stmt::Declaration(Decl::FnDecl { name, .. })
                            if name.starts_with("@compile::") =>
                        {
                            None
                        }
                        _ => Some(stmt.clone()),
                    })
                    .collect();
                // Prune module AST with is_main_file=false.
                let pruned_ast = prune_ast_for_reachability(
                    &filtered_ast,
                    &reachable_symbols,
                    &combined_fn_overloads,
                    false,
                );
                crate::loader::LoadedModule {
                    name: m.name.clone(),
                    path: m.path.clone(),
                    ast: pruned_ast,
                }
            })
            .collect();
        let c99_modules: Vec<&crate::loader::LoadedModule> = pruned_modules.iter().collect();
        let mut cgen = crate::backend::c::generator::C99Generator::new();
        let mut c99_output = match cgen.generate_modules(
            &c99_modules,
            &pruned_main_ast,
            &semantic_reachable_symbols,
        ) {
            Ok(out) => out,
            Err(e) => {
                eprintln!("error: {}", e);
                std::process::exit(1);
            }
        };
        let lib_dir = build_dir.join("lib");
        if let Err(e) = fs::create_dir_all(&lib_dir) {
            eprintln!("Failed to create {}: {}", lib_dir.display(), e);
            std::process::exit(1);
        }
        let has_module_files = c99_output
            .lib_files
            .iter()
            .any(|(name, _)| name != "runtime.h");
        let runtime_header_name = if has_module_files {
            "runtime.h".to_string()
        } else {
            let stem = std::path::Path::new(&out_path_base)
                .file_name()
                .unwrap_or(std::ffi::OsStr::new("output"))
                .to_string_lossy();
            format!("runtime_{}.h", stem)
        };
        if !has_module_files && runtime_header_name != "runtime.h" {
            for (name, _) in &mut c99_output.lib_files {
                if name == "runtime.h" {
                    *name = runtime_header_name.clone();
                }
            }
            c99_output.main_c = c99_output.main_c.replace(
                "\"lib/runtime.h\"",
                &format!("\"lib/{}\"", runtime_header_name),
            );
        }
        for (lib_name, lib_content) in &c99_output.lib_files {
            let lib_path = lib_dir.join(lib_name);
            if let Err(e) = fs::write(&lib_path, lib_content) {
                eprintln!("Failed to write {}: {}", lib_path.display(), e);
                std::process::exit(1);
            }
        }
        let c_path = format!("{}.c", out_path_base);
        if let Err(e) = fs::write(&c_path, &c99_output.main_c) {
            eprintln!("Failed to write {}: {}", c_path, e);
            std::process::exit(1);
        }
        if debug {
            println!("Successfully generated C99 code to {}", c_path);
        }
        if emit_cpp {
            println!("C99 emission complete (--emit-cpp specified, skipped compilation).");
            return;
        }
        let compiler = {
            let gcc_ok = std::process::Command::new("gcc")
                .arg("--version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if gcc_ok { "gcc" } else { "clang" }
        };
        let mut c_flags = vec![
            "-std=c99".to_string(),
            "-Wall".to_string(),
            "-Wextra".to_string(),
            "-Werror".to_string(),
            "-I.".to_string(),
        ];
        if let Some(flag) = include_flag(&build_dir) {
            c_flags.push(flag);
        }
        if let Some(flag) = include_flag(&lib_dir) {
            c_flags.push(flag);
        }
        let main_c_path = std::path::PathBuf::from(&c_path);
        let mut c_jobs = vec![(main_c_path.clone(), main_c_path.with_extension("o"))];
        for (lib_name, _) in &c99_output.lib_files {
            if lib_name.ends_with(".c") {
                let source = lib_dir.join(lib_name);
                c_jobs.push((source.clone(), source.with_extension("o")));
            }
        }
        let generated_objects = match compile_c_translation_units(compiler, c_jobs, &c_flags) {
            Ok(objects) => objects,
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        };
        let mut cc = std::process::Command::new(compiler);
        for object in generated_objects.iter().chain(clib_o_files.iter()) {
            cc.arg(object);
        }
        for source in &clib_link_sources {
            if !clib_o_files.contains(&source.with_extension("o")) {
                cc.arg(source);
            }
        }
        for dll in &clib_dll_files {
            cc.arg(dll);
        }
        if cfg!(windows) {
            cc.arg("-lws2_32");
        }
        cc.args(include_flag(&build_dir))
            .args(include_flag(&lib_dir));
        cc.arg("-o").arg(&exe_path);
        let status = cc.status();
        match status {
            Ok(s) if s.success() => {
                println!("Compilation successful! Executable is {}", exe_path);
                copy_clib_dlls_next_to_exe(&clib_dll_files, &exe_path);
                if run_after_compile {
                    let mut run_cmd = std::process::Command::new(&exe_path);
                    run_cmd.args(&run_args);
                    match run_cmd.status() {
                        Ok(r_status) => {
                            if let Some(code) = r_status.code()
                                && code != 0
                            {
                                std::process::exit(code);
                            }
                        }
                        Err(e) => {
                            eprintln!("Failed to execute '{}': {}", exe_path, e);
                            std::process::exit(1);
                        }
                    }
                }
            }
            _ => {
                eprintln!("C99 compilation failed! Check {} for errors.", c_path);
                std::process::exit(1);
            }
        }
        timings.record("codegen_or_interp_ms", codegen_started);
        return;
    }

    if debug {
        println!("\n=== Code Generation (C++) ===");
    }

    let mut initial_codegen = cpp::generator::CodeGenerator::new();
    for module in &program.modules {
        initial_codegen.scan_declarations(&module.ast);
    }
    initial_codegen.scan_declarations(&program.main_ast);

    let mut accumulated_primitive_impl_methods = initial_codegen.primitive_impl_methods;
    let mut accumulated_property_access_types = initial_codegen.property_access_types;
    let mut accumulated_type_own_members = initial_codegen.type_own_members;
    let mut accumulated_struct_field_types = initial_codegen.struct_field_types;
    let mut accumulated_namespaces = initial_codegen.namespaces;
    let mut accumulated_type_aliases = initial_codegen.type_aliases;
    let mut accumulated_method_return_types = initial_codegen.method_return_types;
    let mut accumulated_tuple_fields = initial_codegen.tuple_fields;
    let mut accumulated_type_generic_params = initial_codegen.type_generic_params;
    let mut accumulated_enum_types = initial_codegen.enum_types;
    let mut accumulated_payload_enum_types = initial_codegen.payload_enum_types;
    let mut accumulated_simple_enum_types = initial_codegen.simple_enum_types;
    let mut accumulated_enum_variant_defs = initial_codegen.enum_variant_defs;
    // Cross-module call/type resolution tables: `generate` re-scans only
    // the module's own AST, so without seeding these every module codegen
    // would see an empty view of functions declared elsewhere (e.g.
    // `html()`'s return type inside `std::html::htmx`).
    let mut accumulated_fn_return_types = initial_codegen.fn_return_types.clone();
    let mut accumulated_fn_param_types = initial_codegen.fn_param_types.clone();
    let mut accumulated_forward_declared_fns = initial_codegen.forward_declared_fns.clone();

    let base_std_names = [
        "std/types",
        "std/error",
        "std/mem",
        "std/fmt",
        "std/io",
        "std/string",
        "std/range",
        "std",
    ];
    let mut base_std_headers = Vec::new();
    let mut other_module_headers = Vec::new();
    let mut runtime_helpers = std::collections::BTreeSet::<CppRuntimeHelper>::new();
    let mut module_runtime_helpers =
        HashMap::<String, std::collections::BTreeSet<CppRuntimeHelper>>::new();

    for module in &program.modules {
        let raw_ns = module
            .name
            .split('/')
            .next()
            .unwrap_or(&module.name)
            .replace("-", "_");
        let cpp_namespace = if raw_ns == "std" {
            "fast_std".to_string()
        } else {
            raw_ns
        };

        // For module files, we do NOT prune at the AST level.
        // The C++ linker's --gc-sections handles dead code elimination for library code.
        // AST-level pruning of modules would corrupt shared .hpp files in concurrent
        // test scenarios where different tests need different symbol subsets.
        let filtered_ast: Vec<Stmt> = module
            .ast
            .iter()
            .filter_map(|stmt| match stmt {
                Stmt::Declaration(Decl::FnDecl { name, .. }) if name.starts_with("@compile::") => {
                    None
                }
                _ => Some(stmt.clone()),
            })
            .collect();

        let mut codegen = cpp::generator::CodeGenerator::new();

        codegen.primitive_impl_methods = accumulated_primitive_impl_methods.clone();
        codegen.property_access_types = accumulated_property_access_types.clone();
        codegen.type_own_members = accumulated_type_own_members.clone();
        codegen.struct_field_types = accumulated_struct_field_types.clone();
        codegen.namespaces = accumulated_namespaces.clone();
        codegen.type_aliases = accumulated_type_aliases.clone();
        codegen.method_return_types = accumulated_method_return_types.clone();
        codegen.tuple_fields = accumulated_tuple_fields.clone();
        codegen.type_generic_params = accumulated_type_generic_params.clone();
        codegen.enum_types = accumulated_enum_types.clone();
        codegen.payload_enum_types = accumulated_payload_enum_types.clone();
        codegen.simple_enum_types = accumulated_simple_enum_types.clone();
        codegen.enum_variant_defs = accumulated_enum_variant_defs.clone();
        codegen.fn_return_types = accumulated_fn_return_types.clone();
        codegen.fn_param_types = accumulated_fn_param_types.clone();
        codegen.forward_declared_fns = accumulated_forward_declared_fns.clone();
        let module_cpp = codegen.generate(&filtered_ast, false, false);
        if codegen
            .c_includes
            .iter()
            .any(|include| include.contains("clib/fmt.h"))
        {
            codegen
                .runtime_helpers
                .insert(CppRuntimeHelper::ArrayString);
        }
        module_runtime_helpers.insert(module.name.clone(), codegen.runtime_helpers.clone());

        accumulated_struct_field_types.extend(codegen.struct_field_types.clone());
        accumulated_namespaces.extend(codegen.namespaces.clone());
        accumulated_type_aliases.extend(codegen.type_aliases.clone());
        accumulated_method_return_types.extend(codegen.method_return_types.clone());
        accumulated_tuple_fields.extend(codegen.tuple_fields.clone());
        accumulated_type_generic_params.extend(codegen.type_generic_params.clone());
        accumulated_enum_types.extend(codegen.enum_types.clone());
        accumulated_payload_enum_types.extend(codegen.payload_enum_types.clone());
        accumulated_simple_enum_types.extend(codegen.simple_enum_types.clone());
        accumulated_enum_variant_defs.extend(codegen.enum_variant_defs.clone());
        // Each codegen was seeded with the accumulated tables and only
        // inserts entries, so its maps are already supersets.
        accumulated_fn_return_types = codegen.fn_return_types.clone();
        accumulated_fn_param_types = codegen.fn_param_types.clone();
        accumulated_forward_declared_fns = codegen.forward_declared_fns.clone();
        for (k, v) in codegen.primitive_impl_methods {
            let list = accumulated_primitive_impl_methods.entry(k).or_default();
            for t in v {
                if !list.contains(&t) {
                    list.push(t);
                }
            }
        }
        accumulated_property_access_types.extend(codegen.property_access_types.clone());
        for (k, v) in codegen.type_own_members {
            accumulated_type_own_members.entry(k).or_default().extend(v);
        }

        let safe_name = module.name.replace('/', "_") + ".hpp";
        let mut header_content = String::new();
        header_content.push_str("#pragma once\n#include <cstddef>\n#include <cstdint>\n#include <cstdio>\n#include <cstdlib>\n#include <cstring>\n#include <new>\n#include <utility>\n#include <initializer_list>\n#include <type_traits>\n");
        if !codegen.runtime_helpers.is_empty() {
            header_content.push_str("#include <lib/runtime.hpp>\n");
        }
        for inc in &codegen.c_includes {
            header_content.push_str(&format!("{}\n", inc));
        }
        if !base_std_names.contains(&module.name.as_str()) {
            header_content.push_str("#include <lib/fast_std.hpp>\n");
        }
        for spec in loader.collect_deps_from_ast(&module.ast) {
            let dep_safe = spec.module.replace('/', "_") + ".hpp";
            header_content.push_str(&format!("#include <lib/{}>\n", dep_safe));
        }
        header_content.push_str(&format!("namespace {} {{\n", cpp_namespace));
        if codegen
            .runtime_helpers
            .contains(&CppRuntimeHelper::ArrayString)
        {
            header_content.push_str("using ::fastlang_as_str;\n");
        }
        if !base_std_names.contains(&module.name.as_str()) {
            header_content.push_str("using namespace fast_std;\n");
        }
        header_content.push_str(&module_cpp);
        header_content.push_str(&format!("\n}} // namespace {}\n", cpp_namespace));

        let header_path = lib_dir.join(&safe_name);
        let should_write = match std::fs::read_to_string(&header_path) {
            Ok(content) => content != header_content,
            Err(_) => true,
        };
        if should_write {
            let _ = std::fs::write(&header_path, &header_content);
        }

        if base_std_names.contains(&module.name.as_str()) {
            base_std_headers.push(safe_name);
        } else {
            other_module_headers.push(safe_name);
        }
    }

    base_std_headers.sort_by_key(|h| {
        base_std_names
            .iter()
            .position(|name| {
                let safe = name.replace('/', "_") + ".hpp";
                &safe == h
            })
            .unwrap_or(usize::MAX)
    });

    // Generate build/lib/fast_std.hpp (core prelude: std/types, std/error, std)
    let mut fast_std_content = String::new();
    fast_std_content.push_str("#pragma once\n");
    let core_prelude = ["std_types.hpp", "std_error.hpp", "std.hpp"];
    for h in &core_prelude {
        if lib_dir.join(h).exists() || base_std_headers.contains(&h.to_string()) {
            fast_std_content.push_str(&format!("#include <lib/{}>\n", h));
        }
    }
    let fast_std_path = lib_dir.join("fast_std.hpp");
    let should_write_std = match std::fs::read_to_string(&fast_std_path) {
        Ok(content) => content != fast_std_content,
        Err(_) => true,
    };
    if should_write_std {
        let _ = std::fs::write(&fast_std_path, &fast_std_content);
    }

    let mut main_codegen = cpp::generator::CodeGenerator::new();

    main_codegen.primitive_impl_methods = accumulated_primitive_impl_methods;
    main_codegen.property_access_types = accumulated_property_access_types;
    main_codegen.type_own_members = accumulated_type_own_members;
    main_codegen.struct_field_types = accumulated_struct_field_types;
    main_codegen.namespaces = accumulated_namespaces;
    main_codegen.type_aliases = accumulated_type_aliases;
    main_codegen.method_return_types = accumulated_method_return_types;
    main_codegen.tuple_fields = accumulated_tuple_fields;
    main_codegen.type_generic_params = accumulated_type_generic_params;
    main_codegen.enum_types = accumulated_enum_types;
    main_codegen.payload_enum_types = accumulated_payload_enum_types;
    main_codegen.simple_enum_types = accumulated_simple_enum_types;
    main_codegen.enum_variant_defs = accumulated_enum_variant_defs;
    main_codegen.fn_return_types = accumulated_fn_return_types;
    main_codegen.fn_param_types = accumulated_fn_param_types;
    main_codegen.forward_declared_fns = accumulated_forward_declared_fns;
    let pruned_main_ast = if is_module_project {
        program.main_ast.clone()
    } else {
        prune_ast_for_reachability(
            &program.main_ast,
            &reachable_symbols,
            &combined_fn_overloads,
            true,
        )
    };
    let main_cpp = main_codegen.generate(&pruned_main_ast, false, !is_module_project);
    if main_codegen
        .c_includes
        .iter()
        .any(|include| include.contains("clib/fmt.h"))
    {
        main_codegen
            .runtime_helpers
            .insert(CppRuntimeHelper::ArrayString);
    }
    runtime_helpers.extend(main_codegen.runtime_helpers.iter().copied());
    let needs_loaded_modules = !program.main_deps.is_empty()
        || main_cpp.contains("std_fmt")
        || main_cpp.contains("fast_print");
    if needs_loaded_modules {
        for helpers in module_runtime_helpers.values() {
            runtime_helpers.extend(helpers.iter().copied());
        }
    }
    let needs_std_modules = program
        .main_deps
        .iter()
        .any(|dep| dep.module == "std" || dep.module.starts_with("std/"))
        || main_cpp.contains("std_fmt")
        || main_cpp.contains("fast_print");
    let runtime_header_name = if needs_loaded_modules {
        "runtime.hpp".to_string()
    } else {
        let stem = std::path::Path::new(&out_path_base)
            .file_name()
            .unwrap_or(std::ffi::OsStr::new("output"))
            .to_string_lossy();
        format!("runtime_{}.hpp", stem)
    };
    let runtime_path = lib_dir.join(&runtime_header_name);
    let runtime_header = generate_runtime_header(&runtime_helpers);
    if !runtime_header.is_empty()
        && fs::read_to_string(&runtime_path).ok().as_deref() != Some(&runtime_header)
    {
        let _ = fs::write(&runtime_path, &runtime_header);
    }

    let mut final_cpp = String::new();
    final_cpp.push_str("#include <cstddef>\n#include <cstdint>\n#include <cstdio>\n#include <cstdlib>\n#include <cstring>\n#include <exception>\n#include <new>\n#include <utility>\n#include <initializer_list>\n#include <type_traits>\n");
    if !runtime_helpers.is_empty() {
        final_cpp.push_str(&format!("#include <lib/{}>\n", runtime_header_name));
    }

    if needs_std_modules {
        final_cpp.push_str("#include <lib/fast_std.hpp>\n");
    }

    // Include loaded modules only when the entry point depends on imported symbols.
    if needs_loaded_modules {
        for module in &program.modules {
            let safe_name = module.name.replace('/', "_") + ".hpp";
            if module.name != "std" && module.name != "std/types" && module.name != "std/error" {
                let inc_line = format!("#include <lib/{}>\n", safe_name);
                if !final_cpp.contains(&inc_line) {
                    final_cpp.push_str(&inc_line);
                }
            }
        }
    }

    for spec in &program.main_deps {
        let safe_name = spec.module.replace('/', "_") + ".hpp";
        let inc_line = format!("#include <lib/{}>\n", safe_name);
        if !final_cpp.contains(&inc_line) {
            final_cpp.push_str(&inc_line);
        }
    }

    for inc in &main_codegen.c_includes {
        final_cpp.push_str(&format!("{}\n", inc));
    }

    if needs_std_modules {
        final_cpp.push_str("\nusing namespace fast_std;\n");
        if runtime_helpers.contains(&CppRuntimeHelper::ArrayString) {
            final_cpp.push_str("using ::fastlang_as_str;\n");
        }
        final_cpp.push('\n');
    }

    final_cpp.push_str(&main_cpp);

    let mut write_success = false;
    for _ in 0..10 {
        if fs::write(&out_path, &final_cpp).is_ok() {
            write_success = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if !write_success {
        fs::write(&out_path, &final_cpp).expect("Failed to write output.cpp");
    }
    if debug {
        println!("Successfully generated C++ code to {}", out_path);
    }

    if emit_cpp {
        println!("C++ emission complete (--emit-cpp specified, skipped g++ compilation).");
        return;
    }

    if is_module_project {
        let mod_stem = manifest
            .as_ref()
            .map(|m| m.package.name.as_str())
            .unwrap_or("lib");
        let obj_path = build_dir.join(format!("{}.o", mod_stem));
        let hpp_path = build_dir.join(format!("{}.hpp", mod_stem));
        let mut header_content = String::new();
        header_content.push_str("#pragma once\n");
        header_content.push_str(&final_cpp);
        let _ = fs::write(&hpp_path, &header_content);

        if debug {
            println!("Compiling library object to {}...", obj_path.display());
        }

        let mut gpp_cmd = std::process::Command::new("g++");
        gpp_cmd.arg("-c");
        gpp_cmd.arg(&out_path);
        gpp_cmd
            .arg("-o")
            .arg(&obj_path)
            .arg("-std=c++20")
            .arg("-ffunction-sections")
            .arg("-fdata-sections")
            .arg("-I.")
            .args(include_flag(&build_dir))
            .args(include_flag(&lib_dir))
            .arg("-Isrc/std")
            .arg("-Isrc");
        let check_pkg_includes = vec![
            manifest
                .as_ref()
                .and_then(|m| project_root.as_ref().map(|r| m.get_packages_dir(r))),
            Some(std::path::PathBuf::from("packages")),
        ];
        for pkg_dir in check_pkg_includes.into_iter().flatten() {
            if pkg_dir.exists() {
                gpp_cmd.arg(format!("-I{}", pkg_dir.display()));
                if let Ok(entries) = std::fs::read_dir(&pkg_dir) {
                    for entry in entries.flatten() {
                        if entry.path().is_dir() {
                            gpp_cmd.arg(format!("-I{}", entry.path().display()));
                        }
                    }
                }
            }
        }
        if let Some(ref root) = project_root {
            gpp_cmd.arg(format!("-I{}", root.display()));
        }
        for s_dir in &std_dirs {
            gpp_cmd.arg(format!("-I{}", s_dir.display()));
            if let Some(parent) = s_dir.parent() {
                gpp_cmd.arg(format!("-I{}", parent.display()));
            }
        }

        let status = gpp_cmd.status();
        match status {
            Ok(s) if s.success() => {
                println!("Module library compiled successfully!");
                println!("  C++ Header: {}", hpp_path.display());
                println!("  Object:     {}", obj_path.display());
                if clean_artifacts {
                    let _ = fs::remove_file(&out_path);
                    let _ = fs::remove_dir_all(&lib_dir);
                    let _ = fs::remove_dir_all(&clib_dir);
                }
                return;
            }
            _ => {
                eprintln!(
                    "C++ module compilation failed! Check {} for errors.",
                    out_path
                );
                std::process::exit(1);
            }
        }
    }

    if debug {
        println!("Compiling to {}...", exe_path);
    }

    let mut gpp_cmd = std::process::Command::new("g++");
    gpp_cmd.arg(&out_path);
    for o_file in &clib_o_files {
        gpp_cmd.arg(o_file);
    }
    for c_file in &clib_link_sources {
        if !clib_o_files.contains(&c_file.with_extension("o")) {
            gpp_cmd.arg(c_file);
        }
    }
    for dll in &clib_dll_files {
        gpp_cmd.arg(dll);
    }
    gpp_cmd
        .arg("-o")
        .arg(&exe_path)
        .arg("-std=c++20")
        .arg("-ffunction-sections")
        .arg("-fdata-sections")
        .arg("-Wl,--gc-sections")
        .arg("-I.")
        .args(include_flag(&build_dir))
        .args(include_flag(&lib_dir))
        .arg("-Isrc/std")
        .arg("-Isrc");
    if cfg!(windows) {
        gpp_cmd.arg("-lws2_32");
    }
    if let Some(ref m) = manifest {
        if let Some(ref flags) = m.package.link_flags {
            for flag in flags {
                gpp_cmd.arg(flag);
            }
        }
    }
    let check_pkg_includes = vec![
        manifest
            .as_ref()
            .and_then(|m| project_root.as_ref().map(|r| m.get_packages_dir(r))),
        Some(std::path::PathBuf::from("packages")),
    ];
    for pkg_dir in check_pkg_includes.into_iter().flatten() {
        if pkg_dir.exists() {
            gpp_cmd.arg(format!("-I{}", pkg_dir.display()));
            if let Ok(entries) = std::fs::read_dir(&pkg_dir) {
                for entry in entries.flatten() {
                    if entry.path().is_dir() {
                        gpp_cmd.arg(format!("-I{}", entry.path().display()));
                    }
                }
            }
        }
    }
    if let Some(ref root) = project_root {
        gpp_cmd.arg(format!("-I{}", root.display()));
    }
    for s_dir in &std_dirs {
        gpp_cmd.arg(format!("-I{}", s_dir.display()));
        if let Some(parent) = s_dir.parent() {
            gpp_cmd.arg(format!("-I{}", parent.display()));
        }
    }

    let status = gpp_cmd.status();
    timings.record("codegen_or_interp_ms", codegen_started);

    match status {
        Ok(s) if s.success() => {
            println!("Compilation successful! Executable is {}", exe_path);
            copy_clib_dlls_next_to_exe(&clib_dll_files, &exe_path);
            if clean_artifacts {
                let _ = fs::remove_file(&out_path);
                let _ = fs::remove_dir_all(&lib_dir);
                let _ = fs::remove_dir_all(&clib_dir);
            }
            if run_after_compile {
                println!("\x1b[36;1m--- [Running {}] ---\x1b[0m\n", exe_path);
                let mut run_cmd = std::process::Command::new(&exe_path);
                run_cmd.args(&run_args);
                match run_cmd.status() {
                    Ok(r_status) => {
                        println!();
                        if let Some(code) = r_status.code()
                            && code != 0
                        {
                            std::process::exit(code);
                        }
                    }
                    Err(e) => {
                        eprintln!("Failed to execute '{}': {}", exe_path, e);
                        std::process::exit(1);
                    }
                }
            }
        }
        _ => {
            eprintln!("C++ compilation failed! Check {} for errors.", out_path);
            std::process::exit(1);
        }
    }
}
