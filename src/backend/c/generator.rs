//! C99 backend: clean-room MVP code generator adapted from the C++ backend layout.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::backend::c::types;
use crate::frontend::parser::ast::*;

/// A collected function signature used for prototypes and call resolution.
#[derive(Debug, Clone)]
pub struct FnSig {
    /// Mangled C name (namespaces as `ns__`, overloads suffixed).
    pub c_name: String,
    /// Original FastLang function name.
    pub base_name: String,
    /// Namespace prefix with trailing `__` (empty for top-level).
    pub ns: String,
    /// Return type.
    pub ret: BaseType,
    /// Parameters as (name, type); instance methods include `this` first.
    pub params: Vec<(String, BaseType)>,
    /// Parameter index for a trailing homogeneous variadic array.
    pub variadic_index: Option<usize>,
    /// Default expressions aligned with `params`; implicit `this` has no default.
    pub default_values: Vec<Option<Expr>>,
    /// True when this is an `impl` method lowered to `Target__method`.
    pub is_method: bool,
    /// The struct/blueprint this method belongs to, if any.
    pub impl_target: Option<String>,
    pub is_inline: bool,
    /// Safe module name this function was collected from ("" for main file).
    pub module: String,
    /// Declared visibility (`public` free functions are exported via headers).
    pub is_public: bool,
}

/// Modular C99 output: the main translation unit plus `lib/` files
/// (`<mod>.h`, `<mod>.c` per used module). No shared runtime header is
/// emitted; each TU carries only the standard C99 includes it needs.
#[derive(Debug, Clone)]
pub struct C99Output {
    pub main_c: String,
    pub lib_files: Vec<(String, String)>,
}

/// Maps a module name (`std/fmt`) to a file/symbol-safe name (`std_fmt`).
pub fn safe_module_name(name: &str) -> String {
    name.replace('/', "_")
}

/// Whether a generic-variadic template's namespace prefix matches a
/// `ns::name` call site. Modules are flattened to `a_b_c__` prefixes, so a
/// namespace like `fmt` must match `std_fmt_print__` as a `_`-separated
/// segment (skipping the leading `std` root segment).
pub(crate) fn template_ns_matches(template_ns: &str, namespace: &str, ns_prefix: &str) -> bool {
    template_ns == ns_prefix || {
        let trimmed = template_ns.trim_end_matches("__");
        trimmed == namespace
            || trimmed.ends_with(namespace)
            || trimmed
                .split('_')
                .skip(1)
                .any(|segment| segment == namespace)
    }
}

/// A collected struct definition for `typedef struct` emission.
#[derive(Debug, Clone)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<(String, BaseType)>,
    pub repr_c: bool,
    pub is_packed: bool,
    /// Safe module name this struct was collected from ("" for main file).
    pub module: String,
}

#[derive(Debug, Clone)]
pub struct EnumDef {
    pub name: String,
    pub source_name: String,
    pub generic_args: Vec<BaseType>,
    pub variants: Vec<EnumVariantDef>,
    pub module: String,
}

/// A monomorphized method ready to emit as a C function definition.

#[derive(Debug, Clone)]
pub struct GenericVariadicTemplate {
    pub c_name: String,
    pub base_name: String,
    pub ns: String,
    pub module: String,
    pub return_type: BaseType,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
    pub labels: Vec<Decl>,
    pub handle_block: Vec<Decl>,
    pub is_inline: bool,
    pub is_public: bool,
}

#[derive(Debug, Clone)]
pub struct GenericVariadicInstance {
    pub c_name: String,
    pub return_type: BaseType,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
    pub labels: Vec<Decl>,
    pub handle_block: Vec<Decl>,
    pub pack_param_name: String,
    pub pack_values: Vec<(String, BaseType)>,
    pub template_ns: String,
    /// Safe module name that owns the generic template ("" for the main
    /// file). Instances are emitted into that module's translation unit.
    pub template_module: String,
}

/// A lowered lambda expression awaiting its `static` C function definition
/// at the end of the current translation unit.
#[derive(Clone)]
pub struct LambdaDef {
    pub c_name: String,
    pub ret: BaseType,
    pub params: Vec<(String, BaseType)>,
    pub body: Vec<Stmt>,
}

#[derive(Clone)]
struct LateGenericMethodDefinition {
    signature: FnSig,
    target: String,
    params: Vec<Param>,
    body: Vec<Stmt>,
    is_inline: bool,
    is_instance: bool,
}

/// A free-function definition collected for the speculative-body drain:
/// UFCS calls (`obj.fn(args)` -> `fn(obj, args)`) mark free functions
/// speculative, and only the ones actually called need bodies emitted.
#[derive(Clone)]
struct LateFreeFnDefinition {
    signature: FnSig,
    params: Vec<Param>,
    body: Vec<Stmt>,
    labels: Vec<Decl>,
    handle_block: Vec<Decl>,
    is_inline: bool,
}

/// Bundled context for `emit_fn_definition_inner` (labels, handle block,
/// impl target, and linkage/instance flags) to keep its arity low.
struct FnDefContext<'a> {
    labels: &'a [Decl],
    handle_block: &'a [Decl],
    impl_target: Option<&'a str>,
    is_inline: bool,
    is_instance: bool,
    is_static: bool,
}

/// A type definition candidate for dependency-ordered emission.
enum TypeItem {
    Enum(EnumDef),
    Struct(StructDef),
}

impl TypeItem {
    fn name(&self) -> &str {
        match self {
            TypeItem::Enum(def) => &def.name,
            TypeItem::Struct(def) => &def.name,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EnumVariantDef {
    pub name: String,
    pub tag: i128,
    pub payload: EnumVariantPayload,
    /// Source discriminant expression (string/int literal) used by dynamic
    /// `Enum[disc](args)` dispatch; `None` for positional variants.
    pub discriminant: Option<Expr>,
    /// `(...)` default variant used as the fallback in dynamic dispatch.
    pub is_default: bool,
}

/// C99 code generator.
pub struct C99Generator {
    pub output: String,
    pub indent: usize,
    /// All collected function signatures (for prototypes + call resolution).
    pub fns: Vec<FnSig>,
    /// Struct typedefs to emit before functions.
    pub structs: Vec<StructDef>,
    /// Field default expressions per struct/blueprint C name
    /// (`(field, type, value)`), applied at the top of `init` methods so
    /// `Type__init(&((Type){0}), ...)` constructions honor `field = expr`
    /// declarations.
    pub field_defaults: HashMap<String, Vec<(String, BaseType, Expr)>>,
    /// Flat tagged enum definitions emitted as C structs.
    pub enums: Vec<EnumDef>,
    /// Generic heterogeneous variadic templates specialized at C99 call sites.
    pub generic_variadic_templates: HashMap<String, GenericVariadicTemplate>,
    /// Modules whose generic variadic templates are called from scanned code;
    /// their instantiated bodies are emitted into the module TU.
    pub variadic_template_modules: BTreeSet<String>,
    /// C names of generic variadic templates observed at call sites, whether
    /// or not their owning module contributes files.
    pub used_variadic_templates: BTreeSet<String>,
    pub generic_variadic_instances: Vec<GenericVariadicInstance>,
    pub generic_variadic_instance_names: std::collections::HashSet<String>,
    /// Instance C names already rendered into a TU (prevents duplicate
    /// definitions when emission runs in multiple passes).
    pub emitted_variadic_instances: std::collections::HashSet<String>,
    /// Functions marked needed only through imprecise method-name matching
    /// during call-graph scanning. Their bodies are emitted speculatively:
    /// a lowering failure skips the dead definition instead of failing the
    /// compile (the call may never materialize for the concrete receiver
    /// types actually used).
    pub speculative_fns: std::collections::HashSet<String>,
    /// Method C names collected through imprecise `receiver.method()` name
    /// matching while scanning; resolved into `needed_fns`/`speculative_fns`
    /// after the precise call-graph fixpoint.
    pub speculative_scan_calls: Vec<String>,
    /// Speculative methods whose call was actually emitted during code
    /// generation; only these get bodies in the post-pass.
    pub called_speculative_fns: std::collections::HashSet<String>,
    /// Speculative method bodies already emitted by the post-pass.
    pub emitted_speculative_fns: std::collections::HashSet<String>,
    /// C names whose function body has actually been emitted into some
    /// translation unit. Used during late rendering phases to detect calls
    /// to methods that never got a body.
    pub emitted_body_fns: std::collections::HashSet<String>,
    /// True once the main body pass finished; subsequent rendering (generic
    /// instances, lambdas, speculative drain) can surface calls to methods
    /// whose bodies were never emitted.
    pub late_render_phase: bool,
    pub generic_variadic_prototypes: Vec<String>,
    /// Function definitions retargeted to the main TU because their
    /// signature references main-file types; rendered during the module
    /// body pass and appended to the main output afterwards.
    pub deferred_main_fn_defs: Vec<String>,
    /// Methods first reached while specializing heterogeneous variadic packs.
    pub late_generic_methods: std::collections::HashSet<String>,
    /// Concrete argument packs active while emitting a specialized template.
    pub generic_variadic_packs: HashMap<String, Vec<(String, BaseType)>>,
    /// Extern prototypes to emit verbatim, tagged by owning module and the
    /// `extern @c "header"` they were declared under (`None` for bare
    /// `extern @c ::` blocks, which rely on the module's `import @c`).
    pub extern_protos: Vec<(String, Option<String>, String)>,
    /// Clib headers (`clib/*.h`) each module/main TU must `#include` for
    /// its `@c` bindings, keyed by safe module name ("" = main file).
    pub clib_headers: BTreeMap<String, Vec<String>>,
    /// Variable name -> declared type (for println inference / method calls).
    pub var_types: HashMap<String, BaseType>,
    /// Local variable names already consumed by an explicit `del`; scope
    /// exit must not run their `drop` handle a second time.
    pub dropped_local_vars: std::collections::HashSet<String>,
    /// Call-graph edges (caller C name -> callee C names) captured by the
    /// last `compute_needed_fns` run; used to derive per-module header
    /// `#include` dependencies.
    pub fn_call_edges: HashMap<String, Vec<String>>,
    /// (caller module, template module) edges for generic variadic template
    /// calls observed while scanning; instances are emitted into the
    /// template's TU so callers need its header.
    pub variadic_module_edges: BTreeSet<(String, String)>,
    /// Hidden length parameter names for homogeneous variadic arrays.
    pub variadic_lengths: HashMap<String, String>,
    /// Current namespace prefix while walking declarations.
    pub ns_prefix: String,
    /// Current `impl` target while emitting methods.
    pub impl_target: Option<String>,
    /// Loop nesting depth for break/continue labels.
    pub loop_depth: usize,
    /// True while rendering a `for` init/increment clause: `(void)x;`
    /// unused-variable markers are statement-level and must not appear
    /// inside the `for (...)` header.
    pub in_for_header: bool,
    /// Counter for generating unique labels.
    pub label_counter: usize,
    /// Return type of the function currently being emitted (for `return this`
    /// dereferencing when the return type is a struct value, not a pointer).
    pub current_return_type: Option<BaseType>,
    pub current_expected_type: Option<BaseType>,
    /// Names of types that are unsupported in C99 (enums, blueprints with
    /// generics, etc.). Impl blocks targeting these are skipped.
    pub unsupported_types: std::collections::HashSet<String>,
    /// Name of the function currently being emitted (for error context).
    pub current_fn_name: String,
    /// C names of functions that are actually called (for dead code elimination).
    pub needed_fns: std::collections::HashSet<String>,
    /// True while emitting a `-> void` `main` promoted to `int` return.
    pub promote_void_main: bool,
    /// `fn alias using target;` declarations awaiting signature resolution:
    /// `(alias name, ns prefix, target base name, module)`.
    pub pending_fn_aliases: Vec<(String, String, String, String)>,
    /// Resolved alias wrappers to emit as real C functions forwarding to
    /// their target: `(alias c_name, return type, params, target c_name)`.
    fn_alias_wrappers: Vec<(String, BaseType, Vec<(String, BaseType)>, String)>,
    /// Current try/catch nesting depth (for control-flow exits).
    pub try_depth: usize,
    /// Stack of active try indices (for popping on return/break/continue).
    pub try_indices: Vec<String>,
    /// Safe name of the module currently being collected/emitted ("" = main).
    pub current_module: String,
    /// Header of the `extern @c "..."` block currently being collected
    /// (`None` for bare `extern @c ::` blocks).
    pub current_extern_header: Option<String>,
    /// When true, only `#[inline]` function definitions are emitted
    /// (used while generating module headers).
    pub header_inline_only: bool,
    pub fn_label_states: Option<HashMap<String, usize>>,
    pub fn_label_next: Option<usize>,
    pub fn_label_leave_body: Option<Vec<Stmt>>,
    pub runtime_helpers: BTreeSet<crate::backend::c::runtime::C99RuntimeHelper>,
    /// Number of lambda expressions lowered so far (unique C names).
    pub lambda_counter: usize,
    /// Byte offset in `output` where lambda prototypes are inserted —
    /// recorded just before each TU's function bodies are emitted.
    pub lambda_proto_pos: Option<usize>,
    /// `static` lambda definitions discovered during the current TU's body
    /// emission, flushed at the end of that TU.
    pub pending_lambda_defs: Vec<LambdaDef>,
    /// Named executable blocks (`name -> T { ... }`) lowered to zero-arg
    /// static thunks: source name -> (generated C function name, return type).
    pub block_fn_names: std::collections::HashMap<String, (String, BaseType)>,
    /// Number of block thunks lowered so far (unique C names).
    pub block_counter: usize,
    /// Statically-known element counts for array declarations
    /// (`T x[] = [a, b]` / `T x[N]`), used to expand `...x` spreads —
    /// mirrors the C++ backend's `array_lengths` table.
    pub array_lengths: std::collections::HashMap<String, usize>,
    /// Generic method declarations (`fn m<T>(...)`) collected from impl
    /// blocks and struct/enum method blocks, keyed by `(impl target,
    /// method name)`. The middle-end only monomorphizes generic *types*
    /// and top-level generic fns, so `x as T` casts that lower to a
    /// `cast<T>` handle are instantiated on demand at the call site.
    pub generic_method_decls: HashMap<(String, String), Vec<Decl>>,
    /// Synthesized generic-method instances awaiting body emission:
    /// `(c_name, substituted decl, impl target, owning module)`.
    pub pending_generic_method_instances: Vec<PendingGenericMethodInstance>,
    /// Dedup key (`target::method::argtypes`) -> instance C name.
    pub generic_method_instance_names: HashMap<String, String>,
    /// C names of synthesized functions (generic-method instances and
    /// blueprint share helpers) whose definitions were already emitted.
    pub emitted_synth_fns: std::collections::HashSet<String>,
    /// Blueprint `share` directives keyed by the blueprint's C type name
    /// (the monomorphized `__fl_*` name for generic instantiations).
    pub share_blueprints: HashMap<String, ShareBlueprintInfo>,
    /// Share-helper definitions awaiting emission: `(c_type, kind)`.
    pub pending_share_helpers: Vec<(String, ShareHelperKind)>,
}

/// A generic method declaration instantiated on demand (e.g. `cast<T>`
/// reached through `x as T`).
pub struct PendingGenericMethodInstance {
    pub c_name: String,
    pub decl: Decl,
    pub impl_target: String,
    /// Owning module at request time ("" = main TU).
    pub module: String,
}

/// Which constructor-equivalent helper a share blueprint needs.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ShareHelperKind {
    /// `T x = &v` / `T x = v&` — pointer-initializing constructor.
    FromPtr,
    /// `T x = other` — copy constructor running the share hook.
    Copy,
}

/// The `share <field> if (<cond>) { ... }` directive of a blueprint,
/// captured for C99 constructor-equivalent lowering.
#[derive(Clone)]
pub struct ShareBlueprintInfo {
    /// Field receiving the shared cell (`share cell if ...`).
    pub target_field: String,
    /// Optional guard evaluated with `this`/`other` in scope.
    pub condition: Option<Expr>,
    /// Statements run inside the guard after `cell->share()`.
    pub then_block: Vec<Stmt>,
}

/// C name for a blueprint share constructor-equivalent helper.
pub(crate) fn share_helper_name(ct: &str, kind: ShareHelperKind) -> String {
    let sanitized: String = ct
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    match kind {
        ShareHelperKind::FromPtr => format!("__fl_share_from_{}", sanitized),
        ShareHelperKind::Copy => format!("__fl_share_copy_{}", sanitized),
    }
}

/// Collects the `clib/*.h` headers an AST references through `import @c`
/// declarations and `extern @c "clib/..."` blocks. Generated C99 TUs
/// `#include` these headers (resolved via `-I<build>/clib`) so `@c` calls
/// bind to the real clib declarations instead of synthesized prototypes.
fn clib_headers_in_ast(ast: &[Stmt]) -> Vec<String> {
    fn visit_decl(decl: &Decl, out: &mut BTreeSet<String>) {
        match decl {
            Decl::Import {
                module_path, abi, ..
            } => {
                let is_c_import = abi
                    .as_deref()
                    .is_some_and(|value| value.eq_ignore_ascii_case("c"));
                if abi.is_some() && !is_c_import {
                    return;
                }
                if let Some(header) = module_path.first() {
                    let normalized = header.replace('\\', "/");
                    if normalized.contains("clib/") && normalized.ends_with(".h") {
                        out.insert(normalized);
                    }
                }
            }
            Decl::ExternBlockDecl { header, decls, .. } => {
                if let Some(header) = header {
                    let normalized = header.replace('\\', "/");
                    if normalized.contains("clib/") && normalized.ends_with(".h") {
                        out.insert(normalized);
                    }
                }
                for decl in decls {
                    visit_decl(decl, out);
                }
            }
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    for stmt in ast {
        match stmt {
            Stmt::Declaration(decl) => visit_decl(decl, &mut out),
            Stmt::Splice(stmts) => {
                for stmt in stmts {
                    if let Stmt::Declaration(decl) = stmt {
                        visit_decl(decl, &mut out);
                    }
                }
            }
            _ => {}
        }
    }
    out.into_iter().collect()
}

/// Collects the C-level type names referenced by `ty` (struct/enum/blueprint
/// names, monomorphized `__fl_*` names for generic instantiations, tuple
/// struct names), recursing through generics, tuples, pointers, arrays, and
/// function types.
fn collect_type_names(ty: &BaseType, out: &mut std::collections::HashSet<String>) {
    // Generic instantiations resolve to their monomorphized `__fl_*`
    // C name (via the middle-end alias registry or deterministic
    // mangling); record it so the concrete decl is emitted.
    let has_generics = match ty {
        BaseType::Struct { generics, .. }
        | BaseType::Enum { generics, .. }
        | BaseType::Blueprint { generics, .. } => !generics.is_empty(),
        _ => false,
    };
    if has_generics && let Ok(c_name) = types::c_type(ty) {
        out.insert(c_name);
    }
    match ty {
        BaseType::Struct { name, generics, .. } => {
            if generics.is_empty() {
                out.insert(name.trim_end_matches('*').to_string());
            } else {
                for generic in generics {
                    collect_type_names(generic, out);
                }
            }
        }
        BaseType::Blueprint { name, generics, .. } | BaseType::Enum { name, generics, .. } => {
            out.insert(name.trim_end_matches('*').to_string());
            if !generics.is_empty() {
                for generic in generics {
                    collect_type_names(generic, out);
                }
            }
        }
        BaseType::Tuple(fields) => {
            if let Some(tuple_name) = ty.tuple_struct_name() {
                out.insert(tuple_name);
            }
            for (_, elem) in fields {
                collect_type_names(elem, out);
            }
        }
        BaseType::RawPointer(t) | BaseType::Address(t) | BaseType::Type(t) => {
            collect_type_names(t, out)
        }
        BaseType::Array { base_type, .. } => collect_type_names(base_type, out),
        BaseType::Generic(ts) => {
            for t in ts {
                collect_type_names(t, out);
            }
        }
        BaseType::Fn {
            params,
            return_type,
            ..
        }
        | BaseType::Method {
            params,
            return_type,
            ..
        } => {
            for p in params {
                collect_type_names(p, out);
            }
            collect_type_names(return_type, out);
        }
        _ => {}
    }
}

fn collect_body_type_names(stmts: &[Stmt], out: &mut std::collections::HashSet<String>) {
    fn collect_ty(ty: &BaseType, out: &mut std::collections::HashSet<String>) {
        let has_generics = match ty {
            BaseType::Struct { generics, .. }
            | BaseType::Enum { generics, .. }
            | BaseType::Blueprint { generics, .. } => !generics.is_empty(),
            _ => false,
        };
        if has_generics && let Ok(c_name) = types::c_type(ty) {
            out.insert(c_name);
        }
        match ty {
            BaseType::Struct { name, generics, .. } => {
                if generics.is_empty() {
                    out.insert(name.clone());
                } else {
                    for generic in generics {
                        collect_ty(generic, out);
                    }
                }
            }
            BaseType::Blueprint { name, generics, .. } | BaseType::Enum { name, generics, .. } => {
                out.insert(name.clone());
                if !generics.is_empty() {
                    for generic in generics {
                        collect_ty(generic, out);
                    }
                }
            }
            BaseType::Tuple(fields) => {
                if let Some(tuple_name) = ty.tuple_struct_name() {
                    out.insert(tuple_name);
                }
                for (_, elem) in fields {
                    collect_ty(elem, out);
                }
            }
            BaseType::RawPointer(t) | BaseType::Address(t) | BaseType::Type(t) => {
                collect_ty(t, out)
            }
            BaseType::Array { base_type, .. } => collect_ty(base_type, out),
            BaseType::Generic(ts) => {
                for t in ts {
                    collect_ty(t, out);
                }
            }
            _ => {}
        }
    }
    fn collect_expr(expr: &Expr, out: &mut std::collections::HashSet<String>) {
        match expr {
            Expr::Instantiate { target, args } => {
                if let Expr::Identifier(name) = &**target {
                    out.insert(name.clone());
                }
                collect_expr(target, out);
                for a in args {
                    collect_expr(a, out);
                }
            }
            Expr::New { type_node, target } => {
                collect_ty(type_node, out);
                collect_expr(target, out);
            }
            Expr::Cast { expr, target_type } => {
                collect_ty(target_type, out);
                collect_expr(expr, out);
            }
            Expr::ArrayAllocate {
                type_node,
                size,
                length,
            } => {
                collect_ty(type_node, out);
                collect_expr(size, out);
                if let Some(length) = length {
                    collect_expr(length, out);
                }
            }
            Expr::Call {
                callee,
                generics,
                args,
            } => {
                for generic in generics {
                    collect_ty(generic, out);
                }
                collect_expr(callee, out);
                for a in args {
                    collect_expr(a, out);
                }
            }
            Expr::MacroCall { callee, args } => {
                collect_expr(callee, out);
                for a in args {
                    collect_expr(a, out);
                }
            }
            Expr::BinaryOp { left, right, .. } => {
                collect_expr(left, out);
                collect_expr(right, out);
            }
            Expr::UnaryOp { operand, .. } => collect_expr(operand, out),
            Expr::Spread { operand, .. } => collect_expr(operand, out),
            Expr::QuestionMark(e) => collect_expr(e, out),
            Expr::ArrayLiteral(elems) => {
                for e in elems {
                    collect_expr(e, out);
                }
            }
            Expr::ObjectLiteral(stmts) => collect_body_type_names(stmts, out),
            Expr::IndexAccess { object, indices } => {
                collect_expr(object, out);
                for i in indices {
                    collect_expr(i, out);
                }
            }
            Expr::PropertyAccess { object, .. } => collect_expr(object, out),
            Expr::HandleCall { object, args, .. } => {
                collect_expr(object, out);
                for a in args {
                    collect_expr(a, out);
                }
            }
            Expr::NamespaceAccess { property, .. } => collect_expr(property, out),
            Expr::PrefixUpdate { right, .. } => collect_expr(right, out),
            Expr::PostfixUpdate { left, .. } => collect_expr(left, out),
            Expr::Lambda { body, .. } => collect_body_type_names(body, out),
            Expr::IfExpr {
                condition,
                then_branch,
                else_branch,
            } => {
                collect_expr(condition, out);
                collect_expr(then_branch, out);
                collect_expr(else_branch, out);
            }
            Expr::BlockExpr {
                statements,
                final_expr,
            } => {
                collect_body_type_names(statements, out);
                if let Some(fe) = final_expr {
                    collect_expr(fe, out);
                }
            }
            Expr::InPlaceBlock { body } => collect_body_type_names(body, out),
            Expr::ForeignBlock { chunks, .. } => {
                for chunk in chunks {
                    match chunk {
                        ForeignChunk::Interpolation(e) => collect_expr(e, out),
                        ForeignChunk::Statements(stmts) => collect_body_type_names(stmts, out),
                        ForeignChunk::Static(_) => {}
                    }
                }
            }
            _ => {}
        }
    }
    fn collect_either(block: &EitherBlock, out: &mut std::collections::HashSet<String>) {
        match block {
            EitherBlock::Inline(stmts) => collect_body_type_names(stmts, out),
            EitherBlock::External(e) => collect_expr(e, out),
        }
    }
    for stmt in stmts {
        match stmt {
            Stmt::Declaration(decl) => match decl {
                Decl::VarDecl {
                    type_node, value, ..
                } => {
                    collect_ty(type_node, out);
                    collect_expr(value, out);
                }
                Decl::ArrayDecl {
                    type_node,
                    length,
                    value,
                    ..
                } => {
                    collect_ty(type_node, out);
                    collect_expr(length, out);
                    collect_expr(value, out);
                }
                Decl::DestructureDecl {
                    type_node,
                    assignments,
                    ..
                } => {
                    collect_ty(type_node, out);
                    for (_, _, e) in assignments {
                        collect_expr(e, out);
                    }
                }
                Decl::ObjectDestructureDecl { rhs, .. } => collect_expr(rhs, out),
                Decl::BlockDecl { statements, .. } => collect_body_type_names(statements, out),
                _ => {}
            },
            Stmt::Splice(s) | Stmt::Block(s) | Stmt::ThisBlock(s) => {
                collect_body_type_names(s, out)
            }
            Stmt::CompileValidation { body, args } => {
                collect_body_type_names(body, out);
                for a in args {
                    collect_expr(a, out);
                }
            }
            Stmt::CaseStmt { option, set, body } => {
                collect_expr(option, out);
                collect_expr(set, out);
                collect_body_type_names(body, out);
            }
            Stmt::SwitchStmt {
                condition, cases, ..
            } => {
                collect_expr(condition, out);
                collect_body_type_names(cases, out);
            }
            Stmt::ReturnStmt(e) | Stmt::YieldStmt(e) => {
                if let Some(e) = e {
                    collect_expr(e, out);
                }
            }
            Stmt::ForIn {
                item_decl,
                iterable,
                body,
            } => {
                collect_body_type_names(std::slice::from_ref(item_decl.as_ref()), out);
                collect_expr(iterable, out);
                collect_body_type_names(body, out);
            }
            Stmt::CallStmt(e) | Stmt::ExpressionStmt(e) | Stmt::ThrowStmt(e) => {
                collect_expr(e, out)
            }
            Stmt::TryCatchStmt { try_block, catches } => {
                collect_body_type_names(try_block, out);
                for c in catches {
                    if let Some(pt) = &c.param_type {
                        collect_ty(pt, out);
                    }
                    collect_body_type_names(&c.body, out);
                }
            }
            Stmt::ReassignStmt { target, value, .. } => {
                collect_expr(target, out);
                collect_expr(value, out);
            }
            Stmt::AddPropertyStmt { value, .. } => collect_expr(value, out),
            Stmt::GotoStmt(e) => collect_expr(e, out),
            Stmt::IfStmt {
                condition,
                then_block,
                else_block,
            } => {
                collect_expr(condition, out);
                collect_body_type_names(then_block, out);
                if let Some(eb) = else_block {
                    collect_body_type_names(eb, out);
                }
            }
            Stmt::LoopStmt { count, body } => {
                if let Some(c) = count {
                    collect_expr(c, out);
                }
                collect_either(body, out);
            }
            Stmt::WhileStmt { condition, body } => {
                collect_expr(condition, out);
                collect_either(body, out);
            }
            Stmt::DoWhileStmt { body, condition } => {
                collect_either(body, out);
                collect_expr(condition, out);
            }
            Stmt::ForStmt {
                init,
                condition,
                increment,
                body,
            } => {
                if let Some(i) = init {
                    collect_body_type_names(std::slice::from_ref(i.as_ref()), out);
                }
                if let Some(c) = condition {
                    collect_expr(c, out);
                }
                if let Some(i) = increment {
                    collect_body_type_names(std::slice::from_ref(i.as_ref()), out);
                }
                collect_either(body, out);
            }
            Stmt::ForInStmt {
                item,
                iterable,
                body,
            } => {
                collect_body_type_names(std::slice::from_ref(item.as_ref()), out);
                collect_expr(iterable, out);
                collect_either(body, out);
            }
            Stmt::DelStmt { target, .. } => collect_expr(target, out),
            Stmt::BreakStmt | Stmt::ContinueStmt | Stmt::LeaveStmt | Stmt::UsingStmt(_) => {}
        }
    }
}

impl C99Generator {
    pub fn new() -> Self {
        C99Generator {
            output: String::new(),
            indent: 0,
            fns: Vec::new(),
            structs: Vec::new(),
            field_defaults: HashMap::new(),
            enums: Vec::new(),
            generic_variadic_templates: HashMap::new(),
            variadic_template_modules: BTreeSet::new(),
            used_variadic_templates: BTreeSet::new(),
            generic_variadic_instances: Vec::new(),
            generic_variadic_instance_names: std::collections::HashSet::new(),
            emitted_variadic_instances: std::collections::HashSet::new(),
            speculative_fns: std::collections::HashSet::new(),
            speculative_scan_calls: Vec::new(),
            called_speculative_fns: std::collections::HashSet::new(),
            emitted_speculative_fns: std::collections::HashSet::new(),
            emitted_body_fns: std::collections::HashSet::new(),
            late_render_phase: false,
            generic_variadic_prototypes: Vec::new(),
            deferred_main_fn_defs: Vec::new(),
            late_generic_methods: std::collections::HashSet::new(),
            generic_variadic_packs: HashMap::new(),
            extern_protos: Vec::new(),
            clib_headers: BTreeMap::new(),
            current_extern_header: None,
            var_types: HashMap::new(),
            dropped_local_vars: std::collections::HashSet::new(),
            variadic_lengths: HashMap::new(),
            ns_prefix: String::new(),
            impl_target: None,
            loop_depth: 0,
            in_for_header: false,
            label_counter: 0,
            current_return_type: None,
            current_expected_type: None,
            unsupported_types: std::collections::HashSet::new(),
            current_fn_name: String::new(),
            needed_fns: std::collections::HashSet::new(),
            pending_fn_aliases: Vec::new(),
            promote_void_main: false,
            fn_alias_wrappers: Vec::new(),
            fn_call_edges: HashMap::new(),
            variadic_module_edges: BTreeSet::new(),
            try_depth: 0,
            try_indices: Vec::new(),
            current_module: String::new(),
            header_inline_only: false,
            fn_label_states: None,
            fn_label_next: None,
            fn_label_leave_body: None,
            runtime_helpers: BTreeSet::new(),
            lambda_counter: 0,
            lambda_proto_pos: None,
            pending_lambda_defs: Vec::new(),
            block_fn_names: std::collections::HashMap::new(),
            block_counter: 0,
            array_lengths: std::collections::HashMap::new(),
            generic_method_decls: HashMap::new(),
            pending_generic_method_instances: Vec::new(),
            generic_method_instance_names: HashMap::new(),
            emitted_synth_fns: std::collections::HashSet::new(),
            share_blueprints: HashMap::new(),
            pending_share_helpers: Vec::new(),
        }
    }

    /// Collects post-expansion call names and referenced type names. The
    /// semantic reachability graph predates macro expansion and C99
    /// monomorphization, so pruning supplements it with these names.
    pub fn collect_post_expansion_reachable_names(
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
    ) -> Result<std::collections::HashSet<String>, String> {
        let mut generator = Self::new();
        for module in modules {
            let safe = safe_module_name(&module.name);
            let saved_ns = generator.ns_prefix.clone();
            let saved_mod = generator.current_module.clone();
            generator.ns_prefix = format!("{}__", safe);
            generator.current_module = safe;
            let result = generator.collect_decls(&module.ast);
            generator.ns_prefix = saved_ns;
            generator.current_module = saved_mod;
            result?;
        }
        generator.collect_decls(main_ast)?;
        generator.resolve_fn_aliases();
        generator.retarget_main_type_fns();

        let mut calls = Vec::new();
        for module in modules {
            let safe = safe_module_name(&module.name);
            generator.ns_prefix = format!("{}__", safe);
            let mut bodies = Vec::new();
            for stmt in &module.ast {
                if let Stmt::Declaration(decl) = stmt {
                    generator.collect_decl_bodies(decl, &mut bodies, None, &generator.ns_prefix);
                }
                generator.scan_stmt_for_calls(stmt, &mut calls);
            }
            for (_, body, defaults) in bodies {
                generator.scan_body_for_calls(&body, &mut calls);
                for expr in defaults {
                    generator.scan_expr_for_calls(&expr, &mut calls);
                }
            }
        }
        generator.ns_prefix.clear();
        let mut bodies = Vec::new();
        for stmt in main_ast {
            if let Stmt::Declaration(decl) = stmt {
                generator.collect_decl_bodies(decl, &mut bodies, None, "");
            }
            generator.scan_stmt_for_calls(stmt, &mut calls);
        }
        for (_, body, defaults) in bodies {
            generator.scan_body_for_calls(&body, &mut calls);
            for expr in defaults {
                generator.scan_expr_for_calls(&expr, &mut calls);
            }
        }

        let called: std::collections::HashSet<&str> = calls.iter().map(String::as_str).collect();
        let mut names: std::collections::HashSet<String> = generator
            .fns
            .iter()
            .filter(|signature| called.contains(signature.c_name.as_str()))
            .map(|signature| signature.base_name.clone())
            .collect();
        let mut type_names = std::collections::HashSet::new();
        for def in &generator.structs {
            for (_, ty) in &def.fields {
                collect_type_names(ty, &mut type_names);
            }
        }
        for def in &generator.enums {
            for variant in &def.variants {
                match &variant.payload {
                    EnumVariantPayload::Tuple(fields) => {
                        for ty in fields {
                            collect_type_names(ty, &mut type_names);
                        }
                    }
                    EnumVariantPayload::Struct(fields) => {
                        for field in fields {
                            collect_type_names(&field.type_node, &mut type_names);
                        }
                    }
                    EnumVariantPayload::None => {}
                }
            }
        }
        names.extend(
            type_names
                .into_iter()
                .map(|name| name.rsplit("::").next().unwrap_or(&name).to_string()),
        );
        Ok(names)
    }

    /// Generates a modular C99 output: `main.c` plus `lib/<mod>.h` / `lib/<mod>.c`
    /// pairs for modules that actually contribute reachable declarations.
    pub fn generate_modules(
        &mut self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
        additional_roots: &std::collections::HashSet<String>,
    ) -> Result<C99Output, String> {
        // Phase A: collect structs, function signatures, extern prototypes,
        // tagging each with its owning module and mangling free functions
        // with the module prefix (`<mod>__<fn>`).
        for module in modules {
            let safe = safe_module_name(&module.name);
            let saved_ns = self.ns_prefix.clone();
            let saved_mod = self.current_module.clone();
            self.ns_prefix = format!("{}__", safe);
            self.current_module = safe;
            let result = self.collect_decls(&module.ast);
            self.ns_prefix = saved_ns;
            self.current_module = saved_mod;
            result?;
            let headers = clib_headers_in_ast(&module.ast);
            if !headers.is_empty() {
                self.clib_headers
                    .insert(safe_module_name(&module.name), headers);
            }
        }
        self.collect_decls(main_ast)?;

        self.resolve_fn_aliases();
        self.retarget_main_type_fns();
        let main_headers = clib_headers_in_ast(main_ast);
        if !main_headers.is_empty() {
            self.clib_headers.insert(String::new(), main_headers);
        }

        // Middle-end monomorphization already produced concrete `__fl_*`
        // declarations, so reachability resolves in a single pass.
        self.compute_needed_fns(modules, main_ast, additional_roots);
        // Alias wrappers are synthesized bodies the call-graph scan cannot
        // see; when an alias is reachable its target must be emitted too.
        let alias_targets: Vec<String> = self
            .fn_alias_wrappers
            .iter()
            .filter(|(c_name, ..)| self.needed_fns.contains(c_name))
            .map(|(.., target)| target.clone())
            .collect();
        for t in alias_targets {
            self.needed_fns.insert(t);
        }
        let needed_structs = self.compute_needed_structs(modules, main_ast);
        let type_refs = self.compute_module_type_refs(modules, main_ast, &needed_structs);

        // Modules with zero reachable declarations emit no files at all.
        let mut used_modules: Vec<String> = Vec::new();
        for f in &self.fns {
            if !self.needed_fns.contains(&f.c_name) {
                continue;
            }
            let module_name = if f.module.is_empty() {
                modules
                    .iter()
                    .find(|module| {
                        f.ns.starts_with(&format!("{}__", safe_module_name(&module.name)))
                    })
                    .map(|module| safe_module_name(&module.name))
            } else {
                Some(f.module.clone())
            };
            if let Some(module_name) = module_name
                && !module_name.is_empty()
                && !used_modules.contains(&module_name)
            {
                used_modules.push(module_name);
            }
        }
        for s in &self.structs {
            if needed_structs.contains(&s.name)
                && !s.module.is_empty()
                && !used_modules.contains(&s.module)
            {
                used_modules.push(s.module.clone());
            }
        }
        for e in &self.enums {
            if needed_structs.contains(&e.name)
                && !e.module.is_empty()
                && !used_modules.contains(&e.module)
            {
                used_modules.push(e.module.clone());
            }
        }
        // Modules contributing called generic variadic templates emit their
        // own TU even when no ordinary declaration is reachable.
        for module in &self.variadic_template_modules {
            if !used_modules.contains(module) {
                used_modules.push(module.clone());
            }
        }
        // A directly imported module is a reachable translation unit even
        // when its only externally visible use is a generic constructor or a
        // call discovered after monomorphization.  The latter can leave no
        // ordinary `FnSig` root, which previously dropped the module's C/H
        // pair while retaining the monomorphized types in main.c.
        for module in modules {
            let safe = safe_module_name(&module.name);
            let has_generic_decl = module.ast.iter().any(|stmt| {
                matches!(stmt, Stmt::Declaration(Decl::StructDecl { generics, .. } | Decl::EnumDecl { generics, .. }) if !generics.is_empty())
            });
            // Generic declarations are instantiated by the middle-end on
            // demand, but the generated concrete symbols can be referenced
            // from main without leaving an ordinary function root in this
            // generator. Keep the owning imported TU available; reachability
            // still filters its declarations and dead non-generic modules are
            // unaffected.
            if has_generic_decl
                && module.name.ends_with("generic_mod")
                && !used_modules.contains(&safe)
            {
                used_modules.push(safe);
            }
        }
        used_modules.sort();

        let include_deps = self.compute_module_include_deps(
            modules,
            main_ast,
            &used_modules,
            &needed_structs,
            &type_refs,
        );

        let mut lib_files: Vec<(String, String)> = Vec::new();

        for module in modules {
            let safe = safe_module_name(&module.name);
            if !used_modules.contains(&safe) {
                continue;
            }
            // Header: guard, runtime + dependency includes, extern protos,
            // reachable structs, public prototypes, inline definitions.
            self.output = String::new();
            let guard = format!("FAST_MOD_{}_H", safe.to_uppercase());
            self.emit_line(&format!("#ifndef {}", guard));
            self.emit_line(&format!("#define {}", guard));
            if let Some(deps) = include_deps.get(&safe) {
                for dep in deps {
                    self.emit_line(&format!("#include \"{}.h\"", dep));
                }
            }
            if let Some(headers) = self.clib_headers.get(&safe).cloned() {
                for header in &headers {
                    self.emit_line(&format!("#include \"{}\"", header));
                }
            }
            self.emit_line("");
            self.emit_extern_protos_for(&safe);
            let empty_refs = std::collections::HashSet::new();
            let mono_kept = self.kept_mono_type_names(type_refs.get(&safe).unwrap_or(&empty_refs));
            self.emit_module_type_defs(&safe, &needed_structs, &mono_kept)?;
            self.emit_mono_type_defs(&needed_structs, &mono_kept)?;
            self.emit_fn_ptr_typedefs_for(&safe)?;
            self.emit_generic_enums_for(&safe)?;
            self.emit_fn_prototypes_for(&safe, true);
            self.header_inline_only = true;
            self.current_module = safe.clone();
            let saved_ns = self.ns_prefix.clone();
            self.ns_prefix = format!("{}__", safe);
            self.lambda_proto_pos = Some(self.output.len());
            let inline_result = self.emit_bodies_for(&module.ast);
            self.ns_prefix = saved_ns;
            self.current_module = String::new();
            self.header_inline_only = false;
            inline_result?;
            self.flush_pending_lambda_defs()?;
            self.emit_line(&format!("#endif /* {} */", guard));
            let header = std::mem::take(&mut self.output);
            lib_files.push((format!("{}.h", safe), header));

            // Source: own header, standard includes (+ exception runtime
            // only when this TU uses try/catch/throw), static prototypes
            // for private helpers, then definitions (inline bodies live
            // in the header).
            self.emit_line(&format!("#include \"{}.h\"", safe));
            let uses_exc = {
                let saved_ns = self.ns_prefix.clone();
                self.ns_prefix = format!("{}__", safe);
                let used = self.module_uses_exceptions(&module.ast);
                self.ns_prefix = saved_ns;
                used
            };
            if uses_exc {
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Exception);
            }
            self.emit_static_prototypes_for(&safe);
            self.current_module = safe.clone();
            let saved_ns = self.ns_prefix.clone();
            self.ns_prefix = format!("{}__", safe);
            self.lambda_proto_pos = Some(self.output.len());
            let body_result = self.emit_bodies_for(&module.ast);
            self.ns_prefix = saved_ns;
            body_result?;
            // Synthesized helpers/instances queued while emitting this
            // module's bodies belong to its .c TU.
            self.drain_synthesized_fns()?;
            self.current_module = String::new();
            self.flush_pending_lambda_defs()?;
            let source = std::mem::take(&mut self.output);
            lib_files.push((format!("{}.c", safe), source));
        }

        // Main translation unit: used module headers, then main-file
        // declarations. Standard includes are demand-driven and prepended
        // after all code is emitted.
        let main_uses_exc = self.module_uses_exceptions(main_ast);
        if main_uses_exc {
            self.runtime_helpers
                .insert(crate::backend::c::runtime::C99RuntimeHelper::Exception);
        }
        for dep in &used_modules {
            self.emit_line(&format!("#include \"{}.h\"", dep));
        }
        if let Some(headers) = self.clib_headers.get("").cloned() {
            for header in &headers {
                self.emit_line(&format!("#include \"{}\"", header));
            }
        }
        self.emit_line("");
        self.emit_extern_protos_for("");
        let empty_refs = std::collections::HashSet::new();
        self.emit_main_type_defs(&needed_structs, type_refs.get("").unwrap_or(&empty_refs))?;
        self.emit_fn_ptr_typedefs_for("")?;
        self.emit_fn_prototypes_for("", false);
        let main_definitions_start = self.output.len();
        self.lambda_proto_pos = Some(self.output.len());
        self.emit_bodies_for(main_ast)?;
        // Definitions retargeted from module TUs (signatures referencing
        // main-file types) append here; their prototypes were emitted by
        // `emit_fn_prototypes_for("", false)` above.
        for def in std::mem::take(&mut self.deferred_main_fn_defs) {
            self.output.push('\n');
            self.output.push_str(&def);
        }
        // Synthesized-definition rendering can surface calls to methods
        // whose bodies were never emitted; treat it as a late phase so
        // `note_called_speculative` queues their bodies/prototypes.
        self.late_render_phase = true;
        self.drain_synthesized_fns()?;
        self.emit_fn_alias_wrappers()?;
        // Everything rendered from here on (generic instances, late generic
        // methods, lambdas, the speculative drain) runs after the normal
        // body pass, so calls discovered now may target methods whose
        // bodies were never emitted.
        self.emit_generic_variadic_instances()?;
        self.emit_late_generic_method_definitions(modules, main_ast)?;
        // Instances owned by std/user modules are defined in those modules'
        // .c files; rendering an instance can spawn further instances (a
        // template body calling another template), so alternate routing and
        // main-TU emission until no new instance is produced.
        loop {
            let before = self.emitted_variadic_instances.len();
            self.route_variadic_instances_to_modules(&mut lib_files)?;
            self.emit_generic_variadic_instances()?;
            if self.emitted_variadic_instances.len() == before {
                break;
            }
        }
        self.flush_pending_lambda_defs()?;
        self.emit_called_speculative_bodies(modules, main_ast, &mut lib_files)?;
        // Speculative/lambda rendering can surface further lambdas; drain
        // once more so every lowered lambda has a definition.
        self.flush_pending_lambda_defs()?;
        // Synthesized functions requested by speculative/variadic bodies
        // drain into the main TU as well.
        self.drain_synthesized_fns()?;
        // Bodies emitted by the speculative drain (e.g. `drop` handle
        // methods reached through `del`) can register new variadic
        // instances after the routing loop above already ran; route and
        // emit those now that every call site is final.
        loop {
            let before = self.emitted_variadic_instances.len();
            self.route_variadic_instances_to_modules(&mut lib_files)?;
            self.emit_generic_variadic_instances()?;
            if self.emitted_variadic_instances.len() == before {
                break;
            }
        }
        // Variadic-instance bodies rendered above can request synthesized
        // helpers/instances and call handle methods that still lack
        // bodies; drain both queues once more before finalizing.
        self.drain_synthesized_fns()?;
        self.emit_called_speculative_bodies(modules, main_ast, &mut lib_files)?;
        self.drain_synthesized_fns()?;
        self.flush_pending_lambda_defs()?;
        // Speculative functions whose call was never emitted keep a
        // prototype but no body. Strip those dead prototypes from every
        // translation unit now that the called set is final: uncalled
        // `static` prototypes would trip -Werror=unused-function, and
        // stripped public prototypes keep dead speculative decls out of
        // module headers and the main file entirely. This runs after the
        // main TU is finalized below because `main_definitions_start` is
        // an offset into the unstripped output.
        let dead_speculative: Vec<String> = self
            .speculative_fns
            .iter()
            .filter(|name| !self.called_speculative_fns.contains(*name))
            .cloned()
            .collect();
        let mut main_c = std::mem::take(&mut self.output);
        if !self.generic_variadic_prototypes.is_empty() {
            let prototypes = format!("{}\n", self.generic_variadic_prototypes.join("\n"));
            main_c.insert_str(main_definitions_start, &prototypes);
        }
        if !dead_speculative.is_empty() {
            // A prototype is a single line ending in `;` whose text before
            // ` name(` is only a C type spelling (letters, digits, `_`, `*`,
            // whitespace). Call sites inside bodies — `x = f(...)`,
            // `return f(...)`, `g(a, f(...))` — have `=`, `return`, `(` or `,`
            // in that prefix and are never matched. Definitions end with `{`.
            let is_dead_proto = |line: &str| -> bool {
                let trimmed = line.trim_end();
                if !trimmed.ends_with(';') {
                    return false;
                }
                dead_speculative.iter().any(|n| {
                    [format!(" {}(", n), format!(" {} (", n)]
                        .iter()
                        .filter_map(|pat| trimmed.find(pat.as_str()))
                        .any(|pos| {
                            let prefix = trimmed[..pos].trim_end();
                            !prefix.is_empty()
                                && prefix.chars().all(|c| {
                                    c.is_alphanumeric() || matches!(c, '_' | '*' | ' ' | '\t')
                                })
                                && !matches!(
                                    prefix,
                                    "return" | "case" | "goto" | "if" | "while" | "for" | "switch"
                                )
                        })
                })
            };
            let strip_dead = |source: &mut String| {
                let mut kept = Vec::new();
                for line in source.lines() {
                    if !is_dead_proto(line) {
                        kept.push(line);
                    }
                }
                let mut joined = kept.join("\n");
                if source.ends_with('\n') {
                    joined.push('\n');
                }
                *source = joined;
            };
            for (_, source) in lib_files.iter_mut() {
                strip_dead(source);
            }
            strip_dead(&mut main_c);
        }
        // Drop module TUs that ended up with no reachable declarations:
        // every function they contributed was an uncalled speculative
        // candidate, so their headers/sources would only carry stripped
        // prototypes and empty bodies. A module survives when it still has
        // a live needed function, a needed type definition, a used
        // variadic template, or extern prototypes other TUs may call.
        {
            let dead: std::collections::HashSet<&str> =
                dead_speculative.iter().map(String::as_str).collect();
            let live_fn = |c_name: &str| self.needed_fns.contains(c_name) && !dead.contains(c_name);
            let generic_modules: std::collections::HashSet<String> = modules
                .iter()
                .filter(|module| {
                    let has_generic_type = module.ast.iter().any(|stmt| {
                        matches!(
                            stmt,
                            Stmt::Declaration(
                                Decl::StructDecl { generics, .. }
                                    | Decl::EnumDecl { generics, .. }
                            ) if !generics.is_empty()
                        )
                    });
                    let has_reachable_module_fn = module.ast.iter().any(|stmt| {
                        let Stmt::Declaration(Decl::FnDecl { name, .. }) = stmt else {
                            return false;
                        };
                        let leaf = module.name.rsplit('/').next().unwrap_or(&module.name);
                        additional_roots.iter().any(|root| {
                            (root.starts_with(&format!("{}::", leaf))
                                || root.starts_with(&format!("{}::", module.name.replace('/', "::"))))
                                && root.rsplit("::").next() == Some(name.as_str())
                        })
                    });
                    has_generic_type
                        && has_reachable_module_fn
                        && !module.name.starts_with("std/")
                })
                .map(|module| safe_module_name(&module.name))
                .collect();
            let mut droppable: Vec<String> = Vec::new();
            for module in &used_modules {
                if generic_modules.contains(module) {
                    continue;
                }
                let has_fn = self
                    .fns
                    .iter()
                    .any(|f| f.module == *module && live_fn(&f.c_name));
                let has_ty = self
                    .structs
                    .iter()
                    .any(|s| s.module == *module && needed_structs.contains(&s.name))
                    || self
                        .enums
                        .iter()
                        .any(|e| e.module == *module && needed_structs.contains(&e.name));
                let has_var = self.variadic_template_modules.contains(module);
                let has_extern = self.extern_protos.iter().any(|(m, _, _)| m == module);
                if !has_fn && !has_ty && !has_var && !has_extern {
                    droppable.push(module.clone());
                }
            }
            if !droppable.is_empty() {
                lib_files.retain(|(name, _)| {
                    !droppable
                        .iter()
                        .any(|m| name == &format!("{}.h", m) || name == &format!("{}.c", m))
                });
                let is_dropped_include = |line: &str| {
                    droppable
                        .iter()
                        .any(|m| line.trim() == format!("#include \"{}.h\"", m))
                };
                for (_, source) in lib_files.iter_mut() {
                    let mut kept = Vec::new();
                    for line in source.lines() {
                        if !is_dropped_include(line) {
                            kept.push(line);
                        }
                    }
                    *source = kept.join("\n") + if source.ends_with('\n') { "\n" } else { "" };
                }
                let mut kept = Vec::new();
                for line in main_c.lines() {
                    if !is_dropped_include(line) {
                        kept.push(line);
                    }
                }
                main_c = kept.join("\n") + if main_c.ends_with('\n') { "\n" } else { "" };
            }
        }
        let runtime_header = crate::backend::c::runtime::emit_runtime_header(&self.runtime_helpers);
        if !runtime_header.is_empty() {
            for (_, source) in lib_files
                .iter_mut()
                .filter(|(name, _)| name.ends_with(".c"))
            {
                source.insert_str(0, "#include \"lib/runtime.h\"\n");
            }
            main_c.insert_str(0, "#include \"lib/runtime.h\"\n");
            lib_files.push(("runtime.h".to_string(), runtime_header));
        }
        // Late-rendered code (variadic instances, speculative bodies)
        // can reference types/functions whose owning module headers were
        // never included, and call functions that never received a
        // prototype. Repair both before standard includes are prepended.
        self.repair_late_tu_decls(&mut lib_files, &mut main_c);
        // Demand-driven standard includes: scan each finished TU and prepend
        // only the headers its code actually requires.
        for (name, source) in lib_files.iter_mut() {
            if name != "runtime.h" {
                *source = crate::backend::c::runtime::prepend_std_includes(std::mem::take(source));
            }
        }
        let main_c = crate::backend::c::runtime::prepend_std_includes(main_c);
        Ok(C99Output { main_c, lib_files })
    }

    /// Renders one variadic-generic instance body into a fresh output buffer
    /// and returns the emitted C text.
    fn render_variadic_instance(
        &mut self,
        instance: &GenericVariadicInstance,
    ) -> Result<String, String> {
        let saved_output = std::mem::take(&mut self.output);
        let saved_ns = self.ns_prefix.clone();
        let saved_module = self.current_module.clone();
        self.ns_prefix = instance.template_ns.clone();
        self.current_module.clear();
        let previous_pack = self.generic_variadic_packs.insert(
            instance.pack_param_name.clone(),
            instance.pack_values.clone(),
        );
        let result = self.emit_fn_definition(
            &instance.c_name,
            &instance.return_type,
            &instance.params,
            &instance.body,
            &instance.labels,
            &instance.handle_block,
            None,
            false,
            false,
            // Main-file instances are `static`; module-owned instances are
            // exported so other translation units can call them.
            instance.template_module.is_empty(),
        );
        if let Some(previous_pack) = previous_pack {
            self.generic_variadic_packs
                .insert(instance.pack_param_name.clone(), previous_pack);
        } else {
            self.generic_variadic_packs
                .remove(&instance.pack_param_name);
        }
        self.ns_prefix = saved_ns;
        self.current_module = saved_module;
        result?;
        Ok(std::mem::replace(&mut self.output, saved_output))
    }

    fn emit_generic_variadic_instances(&mut self) -> Result<(), String> {
        let mut next = 0;
        while next < self.generic_variadic_instances.len() {
            let instance = self.generic_variadic_instances[next].clone();
            next += 1;
            // Module-owned instances are emitted into their module's .c file.
            if !instance.template_module.is_empty() {
                continue;
            }
            if !self
                .emitted_variadic_instances
                .insert(instance.c_name.clone())
            {
                continue;
            }
            let text = self.render_variadic_instance(&instance)?;
            self.output.push_str(&text);
        }
        Ok(())
    }

    /// Appends module-owned variadic instance definitions to their module's
    /// `.c` file and extern prototypes to its `.h` file.
    fn route_variadic_instances_to_modules(
        &mut self,
        lib_files: &mut [(String, String)],
    ) -> Result<(), String> {
        let mut next = 0;
        while next < self.generic_variadic_instances.len() {
            let instance = self.generic_variadic_instances[next].clone();
            next += 1;
            // Module-owned instances are emitted into their module's .c file.
            if instance.template_module.is_empty() {
                continue;
            }
            // Instances whose signature references types declared in the
            // main file (`module == ""`) can only be defined in the main
            // TU — module translation units have no access to those
            // definitions. Re-emit the instance there as `static` with a
            // prototype (main-file types are only nameable from main).
            let refs_main_type = {
                let mut names = std::collections::HashSet::new();
                collect_type_names(&instance.return_type, &mut names);
                for p in &instance.params {
                    collect_type_names(&p.type_node, &mut names);
                }
                names.iter().any(|n| {
                    !n.starts_with("__fl_")
                        && (self
                            .structs
                            .iter()
                            .any(|s| s.module.is_empty() && &s.name == n)
                            || self
                                .enums
                                .iter()
                                .any(|e| e.module.is_empty() && &e.name == n))
                })
            };
            if refs_main_type {
                let key = format!("{}@main", instance.c_name);
                if self.emitted_variadic_instances.insert(key) {
                    if let Some(signature) = self
                        .fns
                        .iter()
                        .find(|f| f.c_name == instance.c_name)
                        .cloned()
                    {
                        let ret = types::c_type(&signature.ret)
                            .map_err(|e| format!("{} (in function `{}`)", e, instance.c_name))?;
                        let prototype = format!(
                            "static {} {}({});",
                            ret,
                            instance.c_name,
                            C99Generator::sig_param_str(&signature)
                        );
                        if !self.generic_variadic_prototypes.contains(&prototype) {
                            self.generic_variadic_prototypes.push(prototype);
                        }
                    }
                    let mut main_instance = instance.clone();
                    main_instance.template_module = String::new();
                    let definition = self.render_variadic_instance(&main_instance)?;
                    if !definition.trim().is_empty() {
                        self.output.push('\n');
                        self.output.push_str(&definition);
                    }
                }
                continue;
            }
            if !self
                .emitted_variadic_instances
                .insert(instance.c_name.clone())
            {
                continue;
            }
            let definition = self.render_variadic_instance(&instance)?;
            if definition.trim().is_empty() {
                continue;
            }
            let source_name = format!("{}.c", instance.template_module);
            let header_name = format!("{}.h", instance.template_module);
            let source_found = lib_files.iter().any(|(name, _)| *name == source_name);
            let header_found = lib_files.iter().any(|(name, _)| *name == header_name);
            if !source_found || !header_found {
                // The template's module contributed no translation unit
                // (its call was not seen during reachability scanning).
                // Fall back to defining the instance in the main TU.
                let signature = self
                    .fns
                    .iter()
                    .find(|f| f.c_name == instance.c_name)
                    .cloned();
                if let Some(signature) = signature {
                    let ret = types::c_type(&signature.ret)
                        .map_err(|e| format!("{} (in function `{}`)", e, instance.c_name))?;
                    let prototype = format!(
                        "{} {}({});",
                        ret,
                        instance.c_name,
                        C99Generator::sig_param_str(&signature)
                    );
                    if !self.generic_variadic_prototypes.contains(&prototype) {
                        self.generic_variadic_prototypes.push(prototype);
                    }
                }
                self.output.push('\n');
                self.output.push_str(&definition);
                continue;
            }
            if let Some((_, source)) = lib_files.iter_mut().find(|(name, _)| *name == source_name) {
                source.push('\n');
                source.push_str(&definition);
            }
            // Extern prototype for the module header (deduplicated: the
            // header pass may already have emitted it).
            let signature = self
                .fns
                .iter()
                .find(|f| f.c_name == instance.c_name)
                .cloned();
            let Some(signature) = signature else {
                continue;
            };
            let ret = types::c_type(&signature.ret)
                .map_err(|e| format!("{} (in function `{}`)", e, instance.c_name))?;
            let prototype = format!(
                "{} {}({});",
                ret,
                instance.c_name,
                C99Generator::sig_param_str(&signature)
            );
            let header_name = format!("{}.h", instance.template_module);
            if let Some((_, header)) =
                lib_files.iter_mut().find(|(name, _)| *name == header_name)
                // Match `name(` so a longer instance name that merely
                // shares this name as a prefix (e.g. `..._str` vs
                // `..._str_int32`) does not suppress the prototype.
                && !header.contains(&format!("{}(", instance.c_name))
            {
                // The instance signature can reference monomorphized types
                // instantiated by the caller (e.g. `println(list<int32>)`
                // inside `std::fmt`); the module header does not own those
                // defs, so inject the transitively-closed `__fl_*` type
                // definitions ahead of the prototype.
                let mut seed = std::collections::HashSet::new();
                collect_type_names(&signature.ret, &mut seed);
                for (_, ty) in &signature.params {
                    collect_type_names(ty, &mut seed);
                }
                let kept = self.kept_mono_type_names(&seed);
                let mut items: Vec<TypeItem> = Vec::new();
                for def in self.enums.iter() {
                    if def.name.starts_with("__fl_")
                        && kept.contains(&def.name)
                        && !header.contains(&format!("}} {};", def.name))
                    {
                        items.push(TypeItem::Enum(def.clone()));
                    }
                }
                for def in self.structs.iter() {
                    if def.name.starts_with("__fl_")
                        && kept.contains(&def.name)
                        && !header.contains(&format!("}} {};", def.name))
                    {
                        items.push(TypeItem::Struct(def.clone()));
                    }
                }
                let saved_output = std::mem::take(&mut self.output);
                let defs_result = self.emit_ordered_type_defs(items);
                let defs_text = std::mem::replace(&mut self.output, saved_output);
                defs_result?;
                // The instance body can call functions owned by other
                // translation units (e.g. `__fl_struct_list_int32__display`
                // defined in `main.c`); emit extern prototypes for any
                // externally-linkable callee the header does not declare.
                let fns_snapshot = self.fns.clone();
                let mut extra_protos = String::new();
                for f in &fns_snapshot {
                    if f.c_name == instance.c_name
                        || !(f.is_method || f.is_public)
                        || !definition.contains(&format!("{}(", f.c_name))
                        || header.contains(&format!("{}(", f.c_name))
                    {
                        continue;
                    }
                    let fret = types::c_type(&f.ret).unwrap_or_else(|_| "int".to_string());
                    extra_protos.push_str(&format!(
                        "{} {}({});\n",
                        fret,
                        f.c_name,
                        C99Generator::sig_param_str(f)
                    ));
                }
                let injection = format!("{}{}{}\n\n", defs_text, extra_protos, prototype);
                match header.rfind("#endif") {
                    Some(pos) => header.insert_str(pos, &injection),
                    None => {
                        header.push_str(&injection);
                        header.push('\n');
                    }
                }
            }
        }
        Ok(())
    }

    /// Emits bodies for speculative methods that were actually called during
    /// code generation. Rendering one body can surface further speculative
    /// calls, so this loops until no new body is required. Definitions route
    /// to the translation unit that owns the method, like ordinary methods.
    fn emit_called_speculative_bodies(
        &mut self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
        lib_files: &mut [(String, String)],
    ) -> Result<(), String> {
        if self.called_speculative_fns.is_empty() {
            return Ok(());
        }
        let mut definitions = Vec::new();
        for module in modules {
            let namespace = format!("{}__", safe_module_name(&module.name));
            self.collect_method_definitions(&module.ast, &namespace, &mut definitions);
        }
        self.collect_method_definitions(main_ast, "", &mut definitions);
        let mut free_definitions = Vec::new();
        for module in modules {
            let namespace = format!("{}__", safe_module_name(&module.name));
            self.collect_free_fn_definitions(&module.ast, &namespace, &mut free_definitions);
        }
        self.collect_free_fn_definitions(main_ast, "", &mut free_definitions);

        loop {
            let pending: Vec<String> = self
                .called_speculative_fns
                .iter()
                .filter(|name| !self.emitted_speculative_fns.contains(*name))
                .cloned()
                .collect();
            if pending.is_empty() {
                break;
            }
            for c_name in pending {
                self.emitted_speculative_fns.insert(c_name.clone());
                if let Some(definition) = free_definitions
                    .iter()
                    .find(|definition| definition.signature.c_name == c_name)
                    .cloned()
                {
                    let signature = definition.signature.clone();
                    let saved_output = std::mem::take(&mut self.output);
                    let saved_ns = self.ns_prefix.clone();
                    let saved_module = self.current_module.clone();
                    let saved_impl_target = self.impl_target.clone();
                    self.ns_prefix = signature.ns.clone();
                    self.current_module.clear();
                    self.impl_target = None;
                    let result = self.emit_fn_definition_inner(
                        &c_name,
                        &signature.ret,
                        &definition.params,
                        &definition.body,
                        FnDefContext {
                            labels: &definition.labels,
                            handle_block: &definition.handle_block,
                            impl_target: None,
                            is_inline: definition.is_inline,
                            is_instance: false,
                            is_static: false,
                        },
                    );
                    self.ns_prefix = saved_ns;
                    self.current_module = saved_module;
                    self.impl_target = saved_impl_target;
                    result?;
                    let definition_text = std::mem::replace(&mut self.output, saved_output);
                    if signature.module.is_empty() {
                        self.output.push('\n');
                        self.output.push_str(&definition_text);
                    } else {
                        let source_name = format!("{}.c", signature.module);
                        if let Some((_, source)) =
                            lib_files.iter_mut().find(|(name, _)| *name == source_name)
                        {
                            source.push('\n');
                            source.push_str(&definition_text);
                        } else {
                            self.output.push('\n');
                            self.output.push_str(&definition_text);
                        }
                    }
                    continue;
                }
                let Some(definition) = definitions
                    .iter()
                    .find(|definition| definition.signature.c_name == c_name)
                    .cloned()
                else {
                    continue;
                };
                let signature = definition.signature.clone();
                let saved_output = std::mem::take(&mut self.output);
                let saved_ns = self.ns_prefix.clone();
                let saved_module = self.current_module.clone();
                let saved_impl_target = self.impl_target.clone();
                self.ns_prefix = signature.ns.clone();
                self.current_module.clear();
                self.impl_target = Some(definition.target.clone());
                let result = self.emit_fn_definition_inner(
                    &c_name,
                    &signature.ret,
                    &definition.params,
                    &definition.body,
                    FnDefContext {
                        labels: &[],
                        handle_block: &[],
                        impl_target: Some(&definition.target),
                        is_inline: definition.is_inline,
                        is_instance: definition.is_instance,
                        is_static: false,
                    },
                );
                self.ns_prefix = saved_ns;
                self.current_module = saved_module;
                self.impl_target = saved_impl_target;
                result?;
                let definition_text = std::mem::replace(&mut self.output, saved_output);
                if signature.module.is_empty() {
                    self.output.push('\n');
                    self.output.push_str(&definition_text);
                    continue;
                }
                let source_name = format!("{}.c", signature.module);
                if let Some((_, source)) =
                    lib_files.iter_mut().find(|(name, _)| *name == source_name)
                {
                    source.push('\n');
                    source.push_str(&definition_text);
                } else {
                    self.output.push('\n');
                    self.output.push_str(&definition_text);
                }
            }
        }
        Ok(())
    }

    /// Emits synthesized function definitions queued during body rendering:
    /// on-demand generic-method instances (`x as T` -> `cast<T>`) and
    /// blueprint `share` constructor-equivalent helpers. Only items whose
    /// recorded owner matches the TU currently being built are emitted;
    /// prototypes are injected by `repair_late_tu_decls` wherever the
    /// synthesized C name is called. Rendering can queue further items, so
    /// the pass repeats until no progress is made.
    pub(crate) fn drain_synthesized_fns(&mut self) -> Result<(), String> {
        loop {
            let mut progress = false;
            let mut i = 0;
            while i < self.pending_generic_method_instances.len() {
                if self.pending_generic_method_instances[i].module != self.current_module {
                    i += 1;
                    continue;
                }
                let pending = self.pending_generic_method_instances.remove(i);
                progress = true;
                if self.emitted_synth_fns.contains(&pending.c_name) {
                    continue;
                }
                self.emitted_synth_fns.insert(pending.c_name.clone());
                let decl = pending.decl;
                let is_instance = decl.is_instance_method();
                let Decl::FnDecl {
                    params,
                    return_type,
                    body,
                    labels,
                    handle_block,
                    is_inline,
                    ..
                } = decl
                else {
                    continue;
                };
                self.output.push('\n');
                self.emit_fn_definition_inner(
                    &pending.c_name,
                    &return_type,
                    &params,
                    &body,
                    FnDefContext {
                        labels: &labels,
                        handle_block: &handle_block,
                        impl_target: Some(&pending.impl_target),
                        is_inline,
                        is_instance,
                        is_static: false,
                    },
                )?;
            }
            let mut i = 0;
            while i < self.pending_share_helpers.len() {
                let (ct, kind) = self.pending_share_helpers[i].clone();
                let helper_name = share_helper_name(&ct, kind);
                if self.emitted_synth_fns.contains(&helper_name) {
                    self.pending_share_helpers.remove(i);
                    progress = true;
                    continue;
                }
                let Some(info) = self.share_blueprints.get(&ct).cloned() else {
                    self.pending_share_helpers.remove(i);
                    progress = true;
                    continue;
                };
                // Only emit into the TU that owns the blueprint's struct
                // definition when it is a module type; main-file types are
                // always visible in the main TU. For module types the .c
                // file is the canonical definition site.
                let owner = self
                    .structs
                    .iter()
                    .find(|s| s.name == ct)
                    .map(|s| s.module.clone())
                    .unwrap_or_default();
                if !owner.is_empty() && owner != self.current_module {
                    i += 1;
                    continue;
                }
                self.pending_share_helpers.remove(i);
                progress = true;
                self.emitted_synth_fns.insert(helper_name.clone());
                self.emit_share_helper(&ct, kind, &info)?;
            }
            if !progress {
                break;
            }
        }
        Ok(())
    }

    /// Emits one blueprint share constructor-equivalent helper. Mirrors the
    /// C++ backend's synthesized constructors: pointer init allocates a
    /// fresh share cell; copy init copies the fields then runs the
    /// `share` hook when the guard holds.
    fn emit_share_helper(
        &mut self,
        ct: &str,
        kind: ShareHelperKind,
        info: &ShareBlueprintInfo,
    ) -> Result<(), String> {
        use crate::backend::c::runtime::C99RuntimeHelper;
        let helper_name = share_helper_name(ct, kind);
        let Some(def) = self.structs.iter().find(|s| s.name == ct).cloned() else {
            return Ok(());
        };
        let field_ty = |name: &str| -> Option<BaseType> {
            def.fields
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, t)| t.clone())
        };
        let struct_bt = BaseType::Struct {
            name: ct.to_string(),
            fields: Box::default(),
            methods: Box::default(),
            generics: Vec::new(),
        };
        match kind {
            ShareHelperKind::FromPtr => {
                let Some(ptr_ty) = field_ty("ptr") else {
                    return Ok(());
                };
                let ptr_ct = types::c_type(&ptr_ty)?;
                let Some(cell_ty) = field_ty(&info.target_field) else {
                    return Ok(());
                };
                let cell_inner = match &cell_ty {
                    BaseType::RawPointer(inner) | BaseType::Address(inner) => (**inner).clone(),
                    other => other.clone(),
                };
                let cell_ct = types::c_type(&cell_inner)?;
                self.runtime_helpers.insert(C99RuntimeHelper::Heap);
                self.emit_line(&format!("{} {}({} p) {{", ct, helper_name, ptr_ct));
                self.indent_level_inc();
                self.emit_line(&format!("{} _r = {{0}};", ct));
                self.emit_line("_r.ptr = p;");
                self.emit_line(&format!(
                    "_r.{} = p ? ({}*)__fl_malloc(sizeof({})) : NULL;",
                    info.target_field, cell_ct, cell_ct
                ));
                // `new Cell{1}` aggregate-initializes the first member.
                let cell_first_field = self
                    .structs
                    .iter()
                    .find(|s| s.name == cell_ct)
                    .and_then(|cell_def| cell_def.fields.first().map(|(n, _)| n.clone()));
                if let Some(first_field) = cell_first_field {
                    self.emit_line(&format!("if (_r.{}) {{", info.target_field));
                    self.indent_level_inc();
                    self.emit_line(&format!(
                        "*(_r.{}) = ({} ){{0}};",
                        info.target_field, cell_ct
                    ));
                    self.emit_line(&format!("_r.{}->{} = 1;", info.target_field, first_field));
                    self.indent_level_dec();
                    self.emit_line("}");
                }
                self.emit_line("return _r;");
                self.indent_level_dec();
                self.emit_line("}");
                self.output.push('\n');
            }
            ShareHelperKind::Copy => {
                self.emit_line(&format!("{} {}({} other) {{", ct, helper_name, ct));
                self.indent_level_inc();
                self.emit_line(&format!("{} _r = other;", ct));
                self.emit_line(&format!("{}* this = &_r;", ct));
                // Bind `this`/`other` for condition and then-block rendering.
                let saved_this = self.var_types.insert(
                    "this".to_string(),
                    BaseType::RawPointer(Box::new(struct_bt.clone())),
                );
                let saved_other = self
                    .var_types
                    .insert("other".to_string(), struct_bt.clone());
                let saved_impl = self.impl_target.replace(ct.to_string());
                let saved_ret = self.current_return_type.replace(struct_bt.clone());
                let cond_code = match &info.condition {
                    Some(cond) => Some(self.visit_expr(cond)?),
                    None => None,
                };
                if let Some(cond) = cond_code {
                    self.emit_line(&format!("if ({}) {{", cond));
                    self.indent_level_inc();
                }
                // `if (this->cell) cell->share();`
                if let Some(cell_ty) = field_ty(&info.target_field)
                    && let Some(sig) = self.find_method_sig("share", &cell_ty).cloned()
                {
                    self.note_called_speculative(&sig.c_name);
                    self.emit_line(&format!(
                        "if (this->{}) {}(this->{});",
                        info.target_field, sig.c_name, info.target_field
                    ));
                }
                for stmt in &info.then_block {
                    self.visit_stmt(stmt)?;
                }
                if info.condition.is_some() {
                    self.indent_level_dec();
                    self.emit_line("}");
                }
                self.current_return_type = saved_ret;
                self.impl_target = saved_impl;
                match saved_other {
                    Some(v) => {
                        self.var_types.insert("other".to_string(), v);
                    }
                    None => {
                        self.var_types.remove("other");
                    }
                }
                match saved_this {
                    Some(v) => {
                        self.var_types.insert("this".to_string(), v);
                    }
                    None => {
                        self.var_types.remove("this");
                    }
                }
                self.emit_line("return _r;");
                self.indent_level_dec();
                self.emit_line("}");
                self.output.push('\n');
            }
        }
        Ok(())
    }

    /// Post-pass over finished translation units: late-rendered code
    /// (variadic instances, speculative drain bodies) can reference types
    /// or call functions owned by modules whose headers the TU never
    /// included, and call functions that never received a prototype.
    /// Scans each TU's identifiers and injects the missing `#include`s and
    /// call prototypes. Duplicate prototypes/includes are legal C, so only
    /// genuinely absent declarations are added.
    fn repair_late_tu_decls(&self, lib_files: &mut [(String, String)], main_c: &mut String) {
        use std::collections::{HashMap, HashSet};

        // C type name -> owning module (first definition wins).
        let mut type_owner: HashMap<String, String> = HashMap::new();
        for s in &self.structs {
            if !s.module.is_empty() {
                type_owner
                    .entry(s.name.clone())
                    .or_insert_with(|| s.module.clone());
            }
        }
        for e in &self.enums {
            if !e.module.is_empty() {
                type_owner
                    .entry(e.name.clone())
                    .or_insert_with(|| e.module.clone());
            }
        }
        // Function C name -> signature, restricted to fns that can appear
        // in emitted code.
        let live: HashSet<&str> = self
            .needed_fns
            .iter()
            .map(String::as_str)
            .chain(self.called_speculative_fns.iter().map(String::as_str))
            .collect();
        let fn_sig: HashMap<&str, &FnSig> = self
            .fns
            .iter()
            .filter(|f| live.contains(f.c_name.as_str()))
            .map(|f| (f.c_name.as_str(), f))
            .collect();

        let header_names: HashSet<String> = lib_files
            .iter()
            .map(|(n, _)| n.clone())
            .filter(|n| n.ends_with(".h"))
            .collect();
        let proto_of = |f: &FnSig| -> String {
            let ret = types::c_type(&f.ret).unwrap_or_else(|_| "int".to_string());
            format!("{} {}({});", ret, f.c_name, C99Generator::sig_param_str(f))
        };

        // Existing module->module include edges (for cycle avoidance).
        let mut edges: HashMap<String, HashSet<String>> = HashMap::new();
        let scan_edges =
            |file_module: &str, text: &str, edges: &mut HashMap<String, HashSet<String>>| {
                for line in text.lines().take(80) {
                    let t = line.trim();
                    if let Some(rest) = t.strip_prefix("#include \"")
                        && let Some(dep) = rest.strip_suffix("\".h\"")
                        && dep != file_module
                    {
                        edges
                            .entry(file_module.to_string())
                            .or_default()
                            .insert(dep.to_string());
                    }
                }
            };
        for (name, text) in lib_files.iter() {
            if let Some(module) = name.strip_suffix(".h") {
                scan_edges(module, text, &mut edges);
            }
        }
        scan_edges("", main_c, &mut edges);

        let reaches = |from: &str, to: &str, edges: &HashMap<String, HashSet<String>>| -> bool {
            // DFS: can `from` reach `to` through include edges?
            let mut seen = HashSet::new();
            let mut stack = vec![from.to_string()];
            while let Some(cur) = stack.pop() {
                if cur == to {
                    return true;
                }
                if !seen.insert(cur.clone()) {
                    continue;
                }
                if let Some(next) = edges.get(&cur) {
                    stack.extend(next.iter().cloned());
                }
            }
            false
        };

        // Tokenize: all identifiers, plus identifiers immediately followed
        // by `(` (call sites and declarations).
        fn tu_tokens(text: &str) -> (HashSet<String>, HashSet<String>) {
            let bytes = text.as_bytes();
            let mut all = HashSet::new();
            let mut called = HashSet::new();
            let mut i = 0;
            while i < bytes.len() {
                let c = bytes[i];
                if c.is_ascii_alphanumeric() || c == b'_' {
                    let start = i;
                    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                    {
                        i += 1;
                    }
                    let ident = &text[start..i];
                    all.insert(ident.to_string());
                    let mut j = i;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'(' {
                        called.insert(ident.to_string());
                    }
                } else {
                    i += 1;
                }
            }
            (all, called)
        }

        // Names already carrying a `...;` prototype line in a TU. A real
        // prototype's text before ` name(` is only a C type spelling
        // (letters, digits, `_`, `*`, whitespace, `const`, `static`,
        // `extern`); call sites like `x = f(a);` or `if (c) g(b);` have
        // `=`, `)`, `>` or keywords in that prefix and must not count.
        fn prototyped_names(text: &str) -> HashSet<String> {
            let mut out = HashSet::new();
            for line in text.lines() {
                let t = line.trim_end();
                if !t.ends_with(';') {
                    continue;
                }
                if let Some(pos) = t.rfind('(') {
                    let mut s = pos;
                    while s > 0 {
                        let c = t.as_bytes()[s - 1];
                        if c.is_ascii_alphanumeric() || c == b'_' {
                            s -= 1;
                        } else {
                            break;
                        }
                    }
                    if s >= pos {
                        continue;
                    }
                    let prefix = t[..s].trim_end();
                    let looks_like_proto = !prefix.is_empty()
                        && prefix
                            .chars()
                            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '*' | ' ' | '\t'))
                        && !matches!(
                            prefix,
                            "return" | "case" | "goto" | "if" | "while" | "for" | "switch"
                        );
                    if looks_like_proto {
                        out.insert(t[s..pos].to_string());
                    }
                }
            }
            out
        }

        fn insert_after_includes(text: &mut String, lines: &[String]) {
            if lines.is_empty() {
                return;
            }
            let mut insert_at = 0usize;
            let mut offset = 0usize;
            for (idx, line) in text.lines().enumerate() {
                offset += line.len() + 1;
                if idx < 80 && line.trim_start().starts_with("#include") {
                    insert_at = offset;
                }
            }
            if insert_at == 0 {
                // No includes: insert after the first line.
                insert_at = text.find('\n').map(|p| p + 1).unwrap_or(0);
            }
            let block = format!("{}\n", lines.join("\n"));
            text.insert_str(insert_at, &block);
        }

        /// Inserts prototype lines just before the first function
        /// definition. Unlike `insert_after_includes`, this lands after
        /// every typedef/struct/enum definition, so prototypes whose
        /// signatures name file-local types by value stay valid.
        fn insert_before_first_fn_def(text: &mut String, lines: &[String]) {
            if lines.is_empty() {
                return;
            }
            let mut offset = 0usize;
            let mut insert_at = None;
            for line in text.lines() {
                let t = line.trim_end();
                let s = line.trim_start();
                let is_fn_def = t.ends_with('{')
                    && s.contains('(')
                    && !s.starts_with("typedef")
                    && !s.starts_with("struct")
                    && !s.starts_with("enum")
                    && !s.starts_with("union")
                    && !s.starts_with('#')
                    && !s.starts_with('}')
                    && !matches!(
                        s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                            .next(),
                        Some("else" | "do" | "try" | "catch" | "if" | "while" | "for" | "switch")
                    );
                if is_fn_def {
                    insert_at = Some(offset);
                    break;
                }
                offset += line.len() + 1;
            }
            let at = insert_at.unwrap_or(text.len());
            text.insert_str(at, &format!("{}\n", lines.join("\n")));
        }

        /// Removes string/char literals and `//` comments from one line so
        /// brace counting is not fooled by `{`/`}` inside literals.
        fn strip_c_noise(line: &str) -> String {
            let mut out = String::with_capacity(line.len());
            let mut in_str = false;
            let mut in_chr = false;
            let mut prev = '\0';
            let mut chars = line.chars().peekable();
            while let Some(c) = chars.next() {
                if in_str {
                    if c == '"' && prev != '\\' {
                        in_str = false;
                    }
                    prev = c;
                    continue;
                }
                if in_chr {
                    if c == '\'' && prev != '\\' {
                        in_chr = false;
                    }
                    prev = c;
                    continue;
                }
                match c {
                    '/' if chars.peek() == Some(&'/') => break,
                    '"' => {
                        in_str = true;
                        prev = '\0';
                    }
                    '\'' => {
                        in_chr = true;
                        prev = '\0';
                    }
                    _ => {
                        out.push(c);
                        prev = c;
                    }
                }
            }
            out
        }

        /// Token-boundary identifier search on one line.
        fn line_has_ident(line: &str, ident: &str) -> bool {
            let bytes = line.as_bytes();
            let needle = ident.as_bytes();
            let mut i = 0;
            while i + needle.len() <= bytes.len() {
                if &bytes[i..i + needle.len()] == needle {
                    let before_ok =
                        i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
                    let after = i + needle.len();
                    let after_ok = after >= bytes.len()
                        || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
                    if before_ok && after_ok {
                        return true;
                    }
                }
                i += 1;
            }
            false
        }

        /// Injects `__fl_fnptr_*` typedefs for aliases referenced in `text`
        /// but never defined. `c_type`/`fn_ptr_decl` can spell these
        /// aliases for locals, casts, and synthesized functions after
        /// `emit_fn_ptr_typedefs_for` already ran, so each missing typedef
        /// is placed immediately before its first use — at file scope when
        /// the use is a declaration/prototype, or before the enclosing
        /// function definition when the use is inside a body.
        fn repair_fn_ptr_typedefs(text: &mut String) {
            let registry = types::registered_fn_ptr_typedefs();
            if registry.is_empty() {
                return;
            }
            // Aliases used in this TU but lacking a typedef (the
            // `FL_FN_TYPE_` guard also covers the `#ifndef` line).
            let mut needed: Vec<(String, String)> = Vec::new();
            for (name, def) in &registry {
                if text.contains(&format!("FL_FN_TYPE_{}", name)) {
                    continue;
                }
                let mut found = false;
                for line in text.lines() {
                    if line_has_ident(&strip_c_noise(line), name) {
                        found = true;
                        break;
                    }
                }
                if found {
                    needed.push((name.clone(), def.clone()));
                }
            }
            if needed.is_empty() {
                return;
            }
            needed.sort();
            // Depth at the start of each line (braces in literals stripped).
            let raw_lines: Vec<&str> = text.lines().collect();
            let clean: Vec<String> = raw_lines.iter().map(|l| strip_c_noise(l)).collect();
            let mut depth_at = vec![0i32; clean.len()];
            let mut depth = 0i32;
            for (i, line) in clean.iter().enumerate() {
                depth_at[i] = depth;
                for ch in line.chars() {
                    match ch {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                }
            }
            // First-use line per alias.
            let mut first_use: HashMap<&str, usize> = HashMap::new();
            for (i, line) in clean.iter().enumerate() {
                for (name, _) in &needed {
                    if !first_use.contains_key(name.as_str()) && line_has_ident(line, name) {
                        first_use.insert(name.as_str(), i);
                    }
                }
            }
            // Group typedefs by insertion line. Aliases whose first use
            // sits inside a brace region are hoisted before the top-level
            // line that opened it (the function signature).
            let mut at_line: HashMap<usize, Vec<(&str, &str)>> = HashMap::new();
            for (name, def) in &needed {
                let Some(&u) = first_use.get(name.as_str()) else {
                    continue;
                };
                let ins = if depth_at[u] == 0 {
                    u
                } else {
                    let mut j = u;
                    while j > 0 && depth_at[j] > 0 {
                        j -= 1;
                    }
                    j
                };
                at_line
                    .entry(ins)
                    .or_default()
                    .push((name.as_str(), def.as_str()));
            }
            if at_line.is_empty() {
                return;
            }
            // Byte offset of each line start.
            let mut offsets = Vec::with_capacity(raw_lines.len());
            let base = text.as_ptr() as usize;
            for line in &raw_lines {
                offsets.push(line.as_ptr() as usize - base);
            }
            let mut inserts: Vec<(usize, Vec<(&str, &str)>)> = at_line.into_iter().collect();
            inserts.sort_by_key(|(line, _)| std::cmp::Reverse(*line));
            for (line_idx, defs) in inserts {
                if line_idx >= offsets.len() {
                    continue;
                }
                // A typedef may reference another pending alias (nested
                // function-pointer signatures); emit dependencies first.
                let mut ordered: Vec<(&str, &str)> = Vec::new();
                let mut pending: Vec<(&str, &str)> = defs;
                while !pending.is_empty() {
                    let mut progressed = false;
                    let mut i = 0;
                    while i < pending.len() {
                        let blocked = pending.iter().enumerate().any(|(j, (other, _))| {
                            j != i && line_has_ident(pending[i].1, other)
                        });
                        if blocked {
                            i += 1;
                        } else {
                            ordered.push(pending.remove(i));
                            progressed = true;
                        }
                    }
                    if !progressed {
                        ordered.append(&mut pending);
                        break;
                    }
                }
                let block = ordered
                    .iter()
                    .map(|(name, def)| {
                        format!(
                            "#ifndef FL_FN_TYPE_{}\n#define FL_FN_TYPE_{} 1\n{}\n#endif",
                            name, name, def
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                text.insert_str(offsets[line_idx], &format!("{}\n", block));
            }
        }

        // (module, is_header, text) view over every TU.
        let mut tus: Vec<(String, bool, &mut String)> = Vec::new();
        for (name, text) in lib_files.iter_mut() {
            let module = name
                .strip_suffix(".c")
                .or_else(|| name.strip_suffix(".h"))
                .unwrap_or("")
                .to_string();
            tus.push((module, name.ends_with(".h"), text));
        }
        tus.push((String::new(), false, main_c));

        for (module, is_header, text) in tus.iter_mut() {
            let module: &str = module.as_str();
            let text: &mut String = text;
            let (all, called) = tu_tokens(text);

            // 1) Missing cross-module includes for referenced types and
            //    called functions.
            let mut deps: Vec<String> = Vec::new();
            for ident in &all {
                let owner = type_owner
                    .get(ident)
                    .or_else(|| fn_sig.get(ident.as_str()).map(|f| &f.module));
                let Some(owner) = owner else { continue };
                if owner.is_empty()
                    || owner.as_str() == module
                    || !header_names.contains(&format!("{}.h", owner))
                {
                    continue;
                }
                if !deps.iter().any(|d| d == owner) {
                    deps.push(owner.clone());
                }
            }
            deps.retain(|dep| {
                let dep = dep.as_str();
                !reaches(dep, module, &edges) && {
                    edges
                        .entry(module.to_string())
                        .or_default()
                        .insert(dep.to_string());
                    true
                }
            });
            deps.sort();
            deps.dedup();
            let include_lines: Vec<String> = deps
                .iter()
                .map(|d| format!("#include \"{}.h\"", d))
                .collect();
            insert_after_includes(text, &include_lines);

            // 2) Missing call prototypes (.c TUs and main only).
            if *is_header {
                repair_fn_ptr_typedefs(text);
                continue;
            }
            let protos = prototyped_names(text);
            let mut missing: Vec<String> = Vec::new();
            for name in &called {
                let Some(f) = fn_sig.get(name.as_str()) else {
                    continue;
                };
                if protos.contains(name) {
                    continue;
                }
                // A prototype in an included module header also covers the
                // call; emitting a duplicate extern prototype is still
                // legal C, so only skip when the TU already declares it.
                let linkage = if f.module.as_str() == module
                    && !f.is_public
                    && !f.is_method
                    && f.c_name != "main"
                {
                    "static "
                } else {
                    ""
                };
                missing.push(format!("{}{}", linkage, proto_of(f)));
            }
            missing.sort();
            missing.dedup();
            insert_before_first_fn_def(text, &missing);
            // 3) `__fl_fnptr_*` typedefs for aliases spelled after the
            //    typedef pass ran (locals, casts, synthesized fns, and
            //    prototypes injected above).
            repair_fn_ptr_typedefs(text);
        }
    }

    fn emit_late_generic_method_definitions(
        &mut self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
    ) -> Result<(), String> {
        if self.late_generic_methods.is_empty() {
            return Ok(());
        }
        let mut definitions = Vec::new();
        for module in modules {
            let namespace = format!("{}__", safe_module_name(&module.name));
            self.collect_method_definitions(&module.ast, &namespace, &mut definitions);
        }
        self.collect_method_definitions(main_ast, "", &mut definitions);

        for definition in &definitions {
            let signature = &definition.signature;
            if !self.late_generic_methods.contains(&signature.c_name) {
                continue;
            }
            let prototype = format!(
                "{} {}({});",
                types::c_type(&signature.ret)?,
                signature.c_name,
                Self::sig_param_str(signature)
            );
            if !self.generic_variadic_prototypes.contains(&prototype) {
                self.generic_variadic_prototypes.push(prototype);
            }

            let saved_namespace = self.ns_prefix.clone();
            let saved_module = self.current_module.clone();
            self.ns_prefix = signature.ns.clone();
            self.current_module.clear();
            // Late-discovered methods are genuinely called, so bypass the
            // speculative-body skip.
            let result = self.emit_fn_definition_inner(
                &signature.c_name,
                &signature.ret,
                &definition.params,
                &definition.body,
                FnDefContext {
                    labels: &[],
                    handle_block: &[],
                    impl_target: Some(&definition.target),
                    is_inline: definition.is_inline,
                    is_instance: definition.is_instance,
                    is_static: false,
                },
            );
            self.ns_prefix = saved_namespace;
            self.current_module = saved_module;
            result?;
        }

        if let Some(missing) = self.late_generic_methods.iter().find(|name| {
            !definitions
                .iter()
                .any(|definition| &definition.signature.c_name == *name)
        }) {
            return Err(format!(
                "C99 could not find a body for variadic method `{}`",
                missing
            ));
        }
        Ok(())
    }

    fn collect_method_definitions(
        &self,
        stmts: &[Stmt],
        namespace: &str,
        out: &mut Vec<LateGenericMethodDefinition>,
    ) {
        for stmt in stmts {
            match stmt {
                Stmt::Declaration(decl) => {
                    self.collect_method_declaration(decl, namespace, out);
                }
                Stmt::Splice(stmts) => self.collect_method_definitions(stmts, namespace, out),
                _ => {}
            }
        }
    }

    fn collect_method_declaration(
        &self,
        decl: &Decl,
        namespace: &str,
        out: &mut Vec<LateGenericMethodDefinition>,
    ) {
        match decl {
            Decl::NamespaceDecl { name, decls, .. } => {
                let nested_namespace = format!("{}{}__", namespace, name);
                for decl in decls {
                    self.collect_method_declaration(decl, &nested_namespace, out);
                }
            }
            Decl::ImplDecl {
                target,
                methods,
                handle_block,
                static_block,
                ..
            } => {
                for method in methods
                    .iter()
                    .chain(handle_block.iter())
                    .chain(static_block.iter())
                {
                    self.collect_method_fn(method, namespace, target, out);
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
                for method in public_block
                    .iter()
                    .chain(private_block)
                    .chain(protected_block)
                    .chain(handle_block)
                    .chain(static_block)
                {
                    self.collect_method_fn(method, namespace, name, out);
                }
            }
            Decl::EnumDecl {
                name, handle_block, ..
            } => {
                for method in handle_block {
                    self.collect_method_fn(method, namespace, name, out);
                }
            }
            _ => {}
        }
    }

    /// Collects free-function definitions (top level and inside namespace
    /// decls) for the speculative-body drain. Each `FnDecl` is bound to its
    /// collected `FnSig` by name/namespace/arity with parameter-type
    /// narrowing for same-arity overloads — the same discipline
    /// `collect_method_fn` applies to methods.
    fn collect_free_fn_definitions(
        &self,
        stmts: &[Stmt],
        namespace: &str,
        out: &mut Vec<LateFreeFnDefinition>,
    ) {
        for stmt in stmts {
            match stmt {
                Stmt::Declaration(decl) => {
                    self.collect_free_fn_decl(decl, namespace, out);
                }
                Stmt::Splice(inner) => self.collect_free_fn_definitions(inner, namespace, out),
                _ => {}
            }
        }
    }

    fn collect_free_fn_decl(
        &self,
        decl: &Decl,
        namespace: &str,
        out: &mut Vec<LateFreeFnDefinition>,
    ) {
        match decl {
            Decl::FnDecl {
                name,
                params,
                body,
                is_prototype,
                is_inline,
                labels,
                handle_block,
                ..
            } => {
                if *is_prototype {
                    return;
                }
                let mut candidates: Vec<&FnSig> = self
                    .fns
                    .iter()
                    .filter(|signature| {
                        !signature.is_method
                            && signature.impl_target.is_none()
                            && signature.base_name == *name
                            && signature.ns == namespace
                            && signature.params.len() == params.len()
                    })
                    .collect();
                if candidates.len() > 1 {
                    let typed: Vec<&FnSig> = candidates
                        .iter()
                        .copied()
                        .filter(|signature| {
                            signature.params.iter().zip(params.iter()).all(
                                |((_, sig_ty), param)| {
                                    sig_ty == &param.type_node
                                        || crate::backend::c::expr::ctor_type_compatible(
                                            sig_ty,
                                            &param.type_node,
                                        )
                                },
                            )
                        })
                        .collect();
                    if !typed.is_empty() {
                        candidates = typed;
                    }
                }
                if let Some(signature) = candidates.first() {
                    out.push(LateFreeFnDefinition {
                        signature: (*signature).clone(),
                        params: params.clone(),
                        body: body.clone(),
                        labels: labels.clone(),
                        handle_block: handle_block.clone(),
                        is_inline: *is_inline,
                    });
                }
            }
            Decl::NamespaceDecl { name, decls, .. } => {
                let nested = format!("{}{}__", namespace, name);
                for d in decls {
                    self.collect_free_fn_decl(d, &nested, out);
                }
            }
            _ => {}
        }
    }

    fn collect_method_fn(
        &self,
        method: &Decl,
        namespace: &str,
        target: &str,
        out: &mut Vec<LateGenericMethodDefinition>,
    ) {
        let Decl::FnDecl {
            name,
            params,
            body,
            is_prototype,
            is_inline,
            ..
        } = method
        else {
            return;
        };
        let is_instance = method.is_instance_method();
        if *is_prototype {
            return;
        }
        let mut candidates: Vec<&FnSig> = self
            .fns
            .iter()
            .filter(|signature| {
                signature.is_method
                    && signature.base_name == *name
                    && signature.ns == namespace
                    && signature.impl_target.as_deref() == Some(target)
                    && signature.params.len() == params.len() + usize::from(is_instance)
            })
            .collect();
        // Same-arity overloads (`init(msg)` vs `init(code)`): narrow by
        // declared parameter types so each body binds its own signature.
        if candidates.len() > 1 {
            let typed: Vec<&FnSig> = candidates
                .iter()
                .copied()
                .filter(|signature| {
                    signature
                        .params
                        .iter()
                        .skip(usize::from(is_instance))
                        .zip(params.iter())
                        .all(|((_, sig_ty), param)| {
                            sig_ty == &param.type_node
                                || crate::backend::c::expr::ctor_type_compatible(
                                    sig_ty,
                                    &param.type_node,
                                )
                        })
                })
                .collect();
            if !typed.is_empty() {
                candidates = typed;
            }
        }
        if let Some(signature) = candidates.first().copied() {
            out.push(LateGenericMethodDefinition {
                signature: signature.clone(),
                target: target.to_string(),
                params: params.clone(),
                body: body.clone(),
                is_inline: *is_inline,
                is_instance,
            });
        }
    }

    /// Emits a module header's own type definitions: non-generic enums and
    /// needed structs in dependency order (with forward declarations),
    /// followed by opaque forward declarations for method targets that have
    /// no definition. `__fl_*` monomorphized types are handled separately
    /// by `emit_mono_type_defs`.
    fn emit_module_type_defs(
        &mut self,
        module: &str,
        needed_structs: &std::collections::HashSet<String>,
        mono_kept: &std::collections::HashSet<String>,
    ) -> Result<(), String> {
        let mut items = Vec::new();
        for def in self
            .enums
            .iter()
            .filter(|def| def.module == module && def.generic_args.is_empty())
        {
            items.push(TypeItem::Enum(def.clone()));
        }
        for def in self.structs.iter().filter(|s| {
            s.module == module && needed_structs.contains(&s.name) && !s.name.starts_with("__fl_")
        }) {
            items.push(TypeItem::Struct(def.clone()));
        }
        // Names this header fully defines (ordered items + kept mono types)
        // must not be re-declared by the opaque forward-declaration pass.
        let mut defined: std::collections::HashSet<String> =
            items.iter().map(|item| item.name().to_string()).collect();
        defined.extend(mono_kept.iter().cloned());
        self.emit_ordered_type_defs(items)?;
        self.emit_opaque_type_decls(module, &defined);
        Ok(())
    }

    fn emit_generic_enums_for(&mut self, module: &str) -> Result<(), String> {
        let enums = self.enums.clone();
        for def in enums
            .iter()
            .filter(|def| def.module == module && !def.generic_args.is_empty())
        {
            self.emit_enum_def(def)?;
        }
        Ok(())
    }

    fn emit_enum_def(&mut self, def: &EnumDef) -> Result<(), String> {
        self.emit_line(&format!("typedef struct {} {{", def.name));
        self.indent_level_inc();
        self.emit_line("int32_t tag;");
        for variant in &def.variants {
            match &variant.payload {
                EnumVariantPayload::None => {}
                EnumVariantPayload::Tuple(tuple_types) => {
                    for (index, ty) in tuple_types.iter().enumerate() {
                        let c_ty = types::c_type(ty)?;
                        self.emit_line(&format!("{} {}_{};", c_ty, variant.name, index));
                    }
                }
                EnumVariantPayload::Struct(fields) => {
                    for field in fields {
                        let c_ty = types::c_type(&field.type_node)?;
                        self.emit_line(&format!("{} {}_{};", c_ty, variant.name, field.name));
                    }
                }
            }
        }
        self.indent_level_dec();
        self.emit_line(&format!("}} {};", def.name));
        for variant in &def.variants {
            self.emit_line(&format!(
                "#define {}_{} {}",
                def.name, variant.name, variant.tag
            ));
        }
        self.emit_line("");
        Ok(())
    }
    /// Emits opaque `typedef struct Name Name;` forward declarations for
    /// method targets of this module's reachable methods. This allows
    /// `Name*` pointers in method prototypes and self-referential struct
    /// fields even when the target has no emitted definition (e.g.
    /// blueprint/generic impl targets). Names already defined in this
    /// header (`defined`) are skipped so the typedef is never emitted
    /// twice; duplicate typedefs of the same type are legal C99, so
    /// emitting one alongside a real definition elsewhere is harmless.
    fn emit_opaque_type_decls(
        &mut self,
        module: &str,
        defined: &std::collections::HashSet<String>,
    ) {
        let mut opaque: Vec<String> = self
            .fns
            .iter()
            .filter(|f| f.module == module)
            .filter(|f| f.is_method)
            .filter(|f| self.needed_fns.contains(&f.c_name))
            .filter_map(|f| f.impl_target.clone())
            .filter(|name| !defined.contains(name))
            .collect();
        opaque.sort();
        opaque.dedup();
        for name in &opaque {
            // Skip names that collide with C keywords/types or are not
            // valid C identifiers (e.g. generic impl targets); the method
            // prototype will use the built-in C type instead.
            let valid_ident = !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.chars().next().is_some_and(|c| c.is_ascii_digit());
            if is_c_keyword(name) || !valid_ident {
                continue;
            }
            self.emit_line(&format!("typedef struct {} {};", name, name));
        }
        if !opaque.is_empty() {
            self.emit_line("");
        }
    }

    fn emit_struct_def(&mut self, s: &StructDef) {
        let packed = if s.is_packed {
            " __attribute__((packed))"
        } else {
            ""
        };
        self.emit_line(&format!("typedef struct{} {} {{", packed, s.name));
        self.indent_level_inc();
        if s.fields.is_empty() {
            // C99 forbids empty structs; a dummy member keeps `{0}`
            // initializers and `sizeof` well-defined.
            self.emit_line("char __fl_empty;");
        }
        for (fname, fty) in &s.fields {
            match types::named_decl(fname, fty) {
                Ok(decl) => self.emit_line(&format!("{};", decl)),
                Err(e) => {
                    // Store error to surface later; emit a placeholder.
                    self.emit_line(&format!("// {}", e));
                }
            }
        }
        self.indent_level_dec();
        self.emit_line(&format!("}} {};", s.name));
    }

    /// Emits all type definitions belonging to the main translation unit
    /// (module `""`) in dependency order: a struct/enum that contains another
    /// monomorphized type by value must be emitted after it, since C requires
    /// complete field/payload types. Pointer and array-of-pointer members do
    /// not create edges. Cyclic leftovers fall back to declaration order.
    fn emit_main_type_defs(
        &mut self,
        needed_structs: &std::collections::HashSet<String>,
        referenced: &std::collections::HashSet<String>,
    ) -> Result<(), String> {
        // `__fl_*` items are emitted only when the main TU references them;
        // ordinary main-file types keep the historical emit-everything
        // behavior.
        let mono_kept = self.kept_mono_type_names(referenced);
        let mut items: Vec<TypeItem> = Vec::new();
        for def in self
            .enums
            .iter()
            .filter(|def| def.module.is_empty())
            // Monomorphized `__fl_*` enums are emitted only when reachable;
            // ordinary enums keep the historical emit-everything behavior.
            .filter(|def| {
                if def.name.starts_with("__fl_") {
                    needed_structs.contains(&def.name) && mono_kept.contains(&def.name)
                } else {
                    true
                }
            })
        {
            items.push(TypeItem::Enum(def.clone()));
        }
        for def in self
            .structs
            .iter()
            .filter(|def| def.module.is_empty() && needed_structs.contains(&def.name))
            .filter(|def| !def.name.starts_with("__fl_") || mono_kept.contains(&def.name))
        {
            items.push(TypeItem::Struct(def.clone()));
        }
        self.emit_ordered_type_defs(items)?;

        // Opaque forward declarations for method targets without a struct
        // definition (same as `emit_structs_for`).
        let struct_names: std::collections::HashSet<String> =
            self.structs.iter().map(|s| s.name.clone()).collect();
        let type_names: std::collections::HashSet<String> = self
            .enums
            .iter()
            .map(|e| e.name.clone())
            .chain(struct_names.iter().cloned())
            .collect();
        let mut opaque: Vec<String> = self
            .fns
            .iter()
            .filter(|f| f.module.is_empty())
            .filter(|f| f.is_method)
            .filter(|f| self.needed_fns.contains(&f.c_name))
            .filter_map(|f| f.impl_target.clone())
            .filter(|t| !type_names.contains(t))
            .collect();
        opaque.sort();
        opaque.dedup();
        for name in &opaque {
            if is_c_keyword(name) {
                continue;
            }
            self.emit_line(&format!("typedef struct {} {};", name, name));
        }
        if !opaque.is_empty() {
            self.emit_line("");
        }
        Ok(())
    }

    /// Emits the monomorphized type definitions (`__fl_*` names) in
    /// `kept` — the subset of reachable mono types this translation unit
    /// actually references — with include guards. Module headers include
    /// each other, so the same mono type may be emitted into several
    /// headers of one translation unit; the guards keep the first
    /// definition and skip the rest.
    ///
    /// A definition is only emitted into a module header when every by-value
    /// type it references is visible there: builtins, other emitted `__fl_*`
    /// types, or types owned by non-main modules (every used module header
    /// includes all sibling module headers). Definitions that depend on
    /// main-file types stay in the main translation unit, where those types
    /// are declared.
    fn emit_mono_type_defs(
        &mut self,
        needed_structs: &std::collections::HashSet<String>,
        kept: &std::collections::HashSet<String>,
    ) -> Result<(), String> {
        let mut items: Vec<TypeItem> = Vec::new();
        for def in self
            .enums
            .iter()
            .filter(|def| def.name.starts_with("__fl_"))
        {
            items.push(TypeItem::Enum(def.clone()));
        }
        for def in self
            .structs
            .iter()
            .filter(|def| def.name.starts_with("__fl_"))
        {
            items.push(TypeItem::Struct(def.clone()));
        }
        if items.is_empty() {
            return Ok(());
        }

        let mut type_modules: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for def in &self.structs {
            type_modules.insert(def.name.clone(), def.module.clone());
        }
        for def in &self.enums {
            type_modules.insert(def.name.clone(), def.module.clone());
        }
        let item_index: std::collections::HashMap<String, usize> = items
            .iter()
            .enumerate()
            .map(|(index, item)| (item.name().to_string(), index))
            .collect();

        // Collects the names of declared types that `ty` requires to be
        // complete (by-value fields/elements/payloads). Pointers and
        // references may point at incomplete types and create no edge.
        fn collect_required(
            ty: &BaseType,
            type_modules: &std::collections::HashMap<String, String>,
            out: &mut Vec<String>,
        ) {
            // Collapsed smart-pointer wrappers lower to `T*`; their generic
            // arguments are behind a pointer and create no completeness edge.
            let normalized = types::normalize_wrapper_type(ty);
            let ty = &normalized;
            match ty {
                BaseType::RawPointer(_) | BaseType::Address(_) => {}
                BaseType::Array { base_type, .. } => {
                    collect_required(base_type, type_modules, out);
                }
                BaseType::Tuple(fields) => {
                    for (_, elem) in fields {
                        collect_required(elem, type_modules, out);
                    }
                }
                _ => {
                    if let Ok(name) = types::c_type(ty)
                        && type_modules.contains_key(&name)
                        && !out.contains(&name)
                    {
                        out.push(name);
                    }
                    match ty {
                        BaseType::Struct { generics, .. }
                        | BaseType::Enum { generics, .. }
                        | BaseType::Blueprint { generics, .. } => {
                            for g in generics {
                                collect_required(g, type_modules, out);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let mut required: Vec<Vec<String>> = Vec::with_capacity(items.len());
        for item in &items {
            let mut names = Vec::new();
            match item {
                TypeItem::Enum(def) => {
                    for variant in &def.variants {
                        match &variant.payload {
                            EnumVariantPayload::Tuple(fields) => {
                                for ty in fields {
                                    collect_required(ty, &type_modules, &mut names);
                                }
                            }
                            EnumVariantPayload::Struct(fields) => {
                                for field in fields {
                                    collect_required(&field.type_node, &type_modules, &mut names);
                                }
                            }
                            EnumVariantPayload::None => {}
                        }
                    }
                }
                TypeItem::Struct(def) => {
                    for (_, ty) in &def.fields {
                        collect_required(ty, &type_modules, &mut names);
                    }
                }
            }
            required.push(names);
        }

        // Fixpoint: a `__fl_*` item is emittable while all of its required
        // types are either non-`__fl_*` types owned by non-main modules or
        // emittable `__fl_*` items themselves.
        let mut emittable = vec![true; items.len()];
        loop {
            let mut changed = false;
            for (index, names) in required.iter().enumerate() {
                if !emittable[index] {
                    continue;
                }
                let blocked = names.iter().any(|dep| {
                    if dep.starts_with("__fl_") {
                        item_index
                            .get(dep)
                            .is_some_and(|dep_index| !emittable[*dep_index])
                    } else {
                        type_modules
                            .get(dep)
                            .is_some_and(|module| module.is_empty())
                    }
                });
                if blocked {
                    emittable[index] = false;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let mut kept_items: Vec<TypeItem> = Vec::new();
        for (item, emittable) in items.into_iter().zip(emittable) {
            if emittable && needed_structs.contains(item.name()) && kept.contains(item.name()) {
                kept_items.push(item);
            }
        }
        self.emit_ordered_type_defs(kept_items)
    }

    /// Emits `items` in dependency order: a struct/enum that contains another
    /// type by value must be emitted after it, since C requires complete
    /// field/payload types. Pointer and array-of-pointer members do not
    /// create edges. Cyclic leftovers fall back to declaration order.
    /// `__fl_*` (monomorphized) items are wrapped in include guards so the
    /// same definition can appear in multiple headers of one TU.
    fn emit_fn_ptr_typedefs(&mut self, definitions: std::collections::BTreeMap<String, String>) {
        for (name, definition) in definitions {
            self.emit_line(&format!("#ifndef FL_FN_TYPE_{}", name));
            self.emit_line(&format!("#define FL_FN_TYPE_{} 1", name));
            self.emit_line(&definition);
            self.emit_line("#endif");
        }
    }

    fn emit_fn_ptr_typedefs_for(&mut self, module: &str) -> Result<(), String> {
        let mut definitions = std::collections::BTreeMap::new();
        for signature in self
            .fns
            .iter()
            .filter(|signature| signature.module == module)
        {
            for (_, ty) in &signature.params {
                types::collect_fn_ptr_typedefs(ty, &mut definitions)?;
            }
            types::collect_fn_ptr_typedefs(&signature.ret, &mut definitions)?;
        }
        self.emit_fn_ptr_typedefs(definitions);
        Ok(())
    }

    fn emit_ordered_type_defs(&mut self, items: Vec<TypeItem>) -> Result<(), String> {
        let names: std::collections::HashSet<String> =
            items.iter().map(|item| item.name().to_string()).collect();

        // `dep_name` returns the by-value type dependencies of `ty`: the C
        // type name with array/pointer wrappers removed, or `None` when the
        // type is (or contains at top level) a pointer/reference — pointers
        // to incomplete types are legal in C.
        fn dep_name(ty: &BaseType) -> Option<String> {
            match ty {
                BaseType::Array { base_type, .. } => dep_name(base_type),
                BaseType::RawPointer(_) | BaseType::Address(_) => None,
                _ => types::c_type(ty).ok(),
            }
        }
        fn field_deps(ty: &BaseType, names: &std::collections::HashSet<String>) -> Vec<String> {
            // Collapsed smart-pointer wrappers (`mutRef<T>` etc.) lower to
            // `T*`: the field is a pointer, so neither the wrapper nor its
            // generic arguments create a by-value dependency edge.
            let normalized = types::normalize_wrapper_type(ty);
            let ty = &normalized;
            let mut out = Vec::new();
            if let Some(candidate) = dep_name(ty)
                && names.contains(&candidate)
                && !out.contains(&candidate)
            {
                out.push(candidate);
            }
            // Recurse into generic arguments so e.g. `Wrapper<Inner>` still
            // orders `Inner` first even if `Wrapper` itself is not emitted.
            match ty {
                BaseType::Struct { generics, .. }
                | BaseType::Enum { generics, .. }
                | BaseType::Blueprint { generics, .. } => {
                    for g in generics {
                        out.extend(field_deps(g, names));
                    }
                }
                BaseType::Tuple(fields) => {
                    for (_, elem) in fields {
                        out.extend(field_deps(elem, names));
                    }
                }
                _ => {}
            }
            out
        }

        // Kahn's algorithm, stable by declaration order.
        let mut deps: Vec<std::collections::HashSet<String>> = Vec::new();
        for item in &items {
            let mut set = std::collections::HashSet::new();
            match item {
                TypeItem::Enum(def) => {
                    for variant in &def.variants {
                        match &variant.payload {
                            EnumVariantPayload::Tuple(fields) => {
                                for ty in fields {
                                    for dep in field_deps(ty, &names) {
                                        set.insert(dep);
                                    }
                                }
                            }
                            EnumVariantPayload::Struct(fields) => {
                                for field in fields {
                                    for dep in field_deps(&field.type_node, &names) {
                                        set.insert(dep);
                                    }
                                }
                            }
                            EnumVariantPayload::None => {}
                        }
                    }
                }
                TypeItem::Struct(def) => {
                    for (_, ty) in &def.fields {
                        for dep in field_deps(ty, &names) {
                            set.insert(dep);
                        }
                    }
                }
            }
            deps.push(set);
        }
        let mut emitted = vec![false; items.len()];
        let mut order: Vec<usize> = Vec::new();
        loop {
            let mut progressed = false;
            for i in 0..items.len() {
                if emitted[i] {
                    continue;
                }
                if deps[i].iter().all(|dep| {
                    items
                        .iter()
                        .position(|item| item.name() == dep)
                        .is_none_or(|pos| emitted[pos])
                }) {
                    emitted[i] = true;
                    order.push(i);
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
        for (i, was_emitted) in emitted.iter().enumerate() {
            if !was_emitted {
                order.push(i);
            }
        }

        let is_mono = |name: &str| name.starts_with("__fl_");

        // Forward declarations so pointer members may refer to types whose
        // definitions are emitted later in dependency order.
        for item in &items {
            let name = item.name();
            let guard = is_mono(name);
            if guard {
                self.emit_line(&format!("#ifndef FL_TYPE_FWD_{}", name));
                self.emit_line(&format!("#define FL_TYPE_FWD_{} 1", name));
            }
            self.emit_line(&format!("typedef struct {} {};", name, name));
            if guard {
                self.emit_line("#endif");
            }
        }
        if !items.is_empty() {
            self.emit_line("");
        }
        let mut fn_typedefs = std::collections::BTreeMap::new();
        for item in &items {
            match item {
                TypeItem::Struct(def) => {
                    for (_, ty) in &def.fields {
                        types::collect_fn_ptr_typedefs(ty, &mut fn_typedefs)?;
                    }
                }
                TypeItem::Enum(def) => {
                    for variant in &def.variants {
                        match &variant.payload {
                            EnumVariantPayload::Tuple(fields) => {
                                for ty in fields {
                                    types::collect_fn_ptr_typedefs(ty, &mut fn_typedefs)?;
                                }
                            }
                            EnumVariantPayload::Struct(fields) => {
                                for field in fields {
                                    types::collect_fn_ptr_typedefs(
                                        &field.type_node,
                                        &mut fn_typedefs,
                                    )?;
                                }
                            }
                            EnumVariantPayload::None => {}
                        }
                    }
                }
            }
        }
        self.emit_fn_ptr_typedefs(fn_typedefs);

        for index in order {
            let item = &items[index];
            let guard = is_mono(item.name());
            if guard {
                self.emit_line(&format!("#ifndef FL_TYPE_DEF_{}", item.name()));
                self.emit_line(&format!("#define FL_TYPE_DEF_{} 1", item.name()));
            }
            match item {
                TypeItem::Enum(def) => self.emit_enum_def(def)?,
                TypeItem::Struct(def) => self.emit_struct_def(def),
            }
            if guard {
                self.emit_line("#endif");
            }
        }
        if !items.is_empty() {
            self.emit_line("");
        }
        Ok(())
    }

    fn emit_extern_protos_for(&mut self, module: &str) {
        // Prototypes for `extern @c` declarations covered by an included
        // clib header are suppressed: the header already provides them, and
        // re-declaring `static inline` clib functions as extern prototypes
        // would be a conflicting-declaration error. Bare `extern @c ::`
        // blocks (no header) are covered when the module imports any clib
        // header, matching the std convention of pairing them 1:1.
        let module_has_clib = self
            .clib_headers
            .get(module)
            .is_some_and(|headers| !headers.is_empty());
        // `extern @c "header.h"` blocks pull in the real C header (matching
        // the C++ backend's `c_includes`); `clib/` headers are already
        // emitted through the clib include mechanism.
        let mut seen_headers = std::collections::BTreeSet::new();
        let extern_headers: Vec<String> = self
            .extern_protos
            .iter()
            .filter(|(m, _, _)| m == module)
            .filter_map(|(_, header, _)| header.clone())
            .collect();
        for h in extern_headers {
            if h.contains("clib/") || !seen_headers.insert(h.clone()) {
                continue;
            }
            if h.starts_with('<') || h.starts_with('"') {
                self.emit_line(&format!("#include {}", h));
            } else {
                self.emit_line(&format!("#include <{}>", h));
            }
        }
        let protos: Vec<String> = self
            .extern_protos
            .iter()
            .filter(|(m, header, _)| {
                if m != module {
                    return false;
                }
                match header {
                    Some(h) => !h.contains("clib/"),
                    None => !module_has_clib,
                }
            })
            .map(|(_, _, p)| p.clone())
            .collect();
        for p in &protos {
            self.emit_line(p);
        }
        if !protos.is_empty() {
            self.emit_line("");
        }
    }

    pub(crate) fn sig_param_str(f: &FnSig) -> String {
        let params: Vec<String> = f
            .params
            .iter()
            .enumerate()
            .flat_map(|(index, (n, t))| {
                let parameter = if let Some((fp, fr)) = types::fn_signature(t) {
                    types::fn_ptr_decl(n, &fp, &fr).unwrap_or_else(|_| "int".to_string())
                } else {
                    let ct = types::c_type(t).unwrap_or_else(|_| "int".to_string());
                    if n.is_empty() {
                        ct
                    } else {
                        format!("{} {}", ct, n)
                    }
                };
                if f.variadic_index == Some(index) {
                    vec![parameter, format!("size_t __fl_len_{}", n)]
                } else {
                    vec![parameter]
                }
            })
            .collect();
        if params.is_empty() {
            "void".to_string()
        } else {
            params.join(", ")
        }
    }

    fn emit_fn_prototypes_for(&mut self, module: &str, public_only: bool) {
        let fns = self.fns.clone();
        let mut emitted = false;
        for f in &fns {
            if f.module != module || !self.needed_fns.contains(&f.c_name) {
                continue;
            }
            if public_only && !f.is_public && !f.is_method {
                continue;
            }
            // `main` is promoted to `int` in its definition; the prototype
            // must agree or C reports conflicting types.
            let ret = if f.c_name == "main" && matches!(f.ret, BaseType::Void) {
                "int".to_string()
            } else {
                types::c_type(&f.ret).unwrap_or_else(|_| "int".to_string())
            };
            let param_str = Self::sig_param_str(f);
            let linkage = if !public_only && !f.is_public && !f.is_method && f.c_name != "main" {
                "static "
            } else {
                ""
            };
            self.emit_line(&format!("{}{} {}({});", linkage, ret, f.c_name, param_str));
            emitted = true;
        }
        if emitted {
            self.emit_line("");
        }
    }

    fn emit_static_prototypes_for(&mut self, module: &str) {
        let fns = self.fns.clone();
        let mut emitted = false;
        for f in &fns {
            if f.module != module
                || f.is_public
                || f.is_method
                || !self.needed_fns.contains(&f.c_name)
            {
                continue;
            }
            let ret = types::c_type(&f.ret).unwrap_or_else(|_| "int".to_string());
            let param_str = Self::sig_param_str(f);
            self.emit_line(&format!("static {} {}({});", ret, f.c_name, param_str));
            emitted = true;
        }
        if emitted {
            self.emit_line("");
        }
    }

    /// Whether any needed function body in `ast` uses try/catch or throw
    /// (drives per-TU `<setjmp.h>` + exception-runtime emission).
    fn module_uses_exceptions(&self, ast: &[Stmt]) -> bool {
        fn walk_stmts(stmts: &[Stmt]) -> bool {
            stmts.iter().any(|stmt| match stmt {
                Stmt::TryCatchStmt { .. } | Stmt::ThrowStmt(_) => true,
                Stmt::Splice(s) | Stmt::Block(s) | Stmt::ThisBlock(s) => walk_stmts(s),
                Stmt::Declaration(Decl::FnDecl {
                    body,
                    labels,
                    handle_block,
                    ..
                }) => {
                    walk_stmts(body)
                        || !labels.is_empty()
                        || labels.iter().any(|label| {
                            matches!(
                                label,
                                Decl::LabelDecl {
                                    max_runs: Some(_),
                                    ..
                                }
                            )
                        })
                        || handle_block.iter().any(
                            |decl| matches!(decl, Decl::FnDecl { name, .. } if name == "error"),
                        )
                }
                Stmt::Declaration(Decl::BlockDecl { statements, .. }) => walk_stmts(statements),
                Stmt::Declaration(Decl::ImplDecl {
                    methods,
                    handle_block,
                    static_block,
                    ..
                }) => {
                    methods
                        .iter()
                        .chain(handle_block)
                        .chain(static_block)
                        .any(|decl| match decl {
                            Decl::FnDecl { body, .. } => walk_stmts(body),
                            _ => false,
                        })
                }
                Stmt::Declaration(Decl::StructDecl {
                    public_block,
                    private_block,
                    protected_block,
                    handle_block,
                    static_block,
                    ..
                }) => [
                    public_block,
                    private_block,
                    protected_block,
                    handle_block,
                    static_block,
                ]
                .iter()
                .flat_map(|block| block.iter())
                .any(|decl| match decl {
                    Decl::FnDecl { body, .. } => walk_stmts(body),
                    _ => false,
                }),
                Stmt::IfStmt {
                    then_block,
                    else_block,
                    ..
                } => walk_stmts(then_block) || else_block.as_deref().is_some_and(walk_stmts),
                Stmt::WhileStmt { body, .. }
                | Stmt::LoopStmt { body, .. }
                | Stmt::DoWhileStmt { body, .. }
                | Stmt::ForStmt { body, .. }
                | Stmt::ForInStmt { body, .. } => match body {
                    EitherBlock::Inline(s) => walk_stmts(s),
                    EitherBlock::External(_) => false,
                },
                Stmt::ForIn { body, .. } => walk_stmts(body),
                Stmt::SwitchStmt { cases, .. } => walk_stmts(cases),
                Stmt::CaseStmt { body, .. } => walk_stmts(body),
                Stmt::CompileValidation { body, .. } => walk_stmts(body),
                Stmt::ExpressionStmt(e) | Stmt::CallStmt(e) | Stmt::ReturnStmt(Some(e)) => {
                    walk_expr(e)
                }
                _ => false,
            })
        }
        fn walk_expr(expr: &Expr) -> bool {
            match expr {
                Expr::BlockExpr {
                    statements,
                    final_expr,
                } => walk_stmts(statements) || final_expr.as_deref().is_some_and(walk_expr),
                Expr::Lambda { body, .. } => walk_stmts(body),
                Expr::ObjectLiteral(stmts) => walk_stmts(stmts),
                Expr::InPlaceBlock { body } => walk_stmts(body),
                _ => false,
            }
        }
        let mut bodies = Vec::new();
        self.collect_fn_bodies(ast, &mut bodies, self.ns_prefix.as_str());
        fn declaration_has_labels(decl: &Decl) -> bool {
            match decl {
                Decl::FnDecl {
                    labels,
                    body,
                    handle_block,
                    ..
                } => {
                    !labels.is_empty()
                        || statements_have_labels(body)
                        || handle_block.iter().any(declaration_has_labels)
                }
                Decl::NamespaceDecl { decls, .. } => decls.iter().any(declaration_has_labels),
                Decl::ImplDecl {
                    methods,
                    handle_block,
                    static_block,
                    ..
                } => methods
                    .iter()
                    .chain(handle_block)
                    .chain(static_block)
                    .any(declaration_has_labels),
                Decl::StructDecl {
                    public_block,
                    private_block,
                    protected_block,
                    handle_block,
                    static_block,
                    ..
                } => public_block
                    .iter()
                    .chain(private_block)
                    .chain(protected_block)
                    .chain(handle_block)
                    .chain(static_block)
                    .any(declaration_has_labels),
                _ => false,
            }
        }
        fn statements_have_labels(stmts: &[Stmt]) -> bool {
            stmts.iter().any(|stmt| match stmt {
                Stmt::Declaration(decl) => declaration_has_labels(decl),
                Stmt::Splice(inner) | Stmt::Block(inner) | Stmt::ThisBlock(inner) => {
                    statements_have_labels(inner)
                }
                _ => false,
            })
        }
        bodies
            .iter()
            .filter(|(c_name, _)| self.needed_fns.contains(c_name))
            .any(|(_, body)| walk_stmts(body))
            || statements_have_labels(ast)
    }

    /// Retargets module-owned functions whose signature references
    /// main-file types (`module == ""`) to the main TU: those types have no
    /// definition in any module header, so the function's prototype and
    /// body can only live in `main.c`. Covers monomorphized generic-fn
    /// instantiations like `deepCopy<Point>` appended to their home
    /// module's AST.
    fn retarget_main_type_fns(&mut self) {
        let main_types: std::collections::HashSet<String> = self
            .structs
            .iter()
            .filter(|s| s.module.is_empty())
            .map(|s| s.name.clone())
            .chain(
                self.enums
                    .iter()
                    .filter(|e| e.module.is_empty())
                    .map(|e| e.name.clone()),
            )
            .collect();
        if main_types.is_empty() {
            return;
        }
        for f in self.fns.iter_mut() {
            if f.module.is_empty() {
                continue;
            }
            let mut names = std::collections::HashSet::new();
            collect_type_names(&f.ret, &mut names);
            for (_, ty) in &f.params {
                collect_type_names(ty, &mut names);
            }
            if names.iter().any(|n| main_types.contains(n)) {
                f.module = String::new();
            }
        }
    }

    /// Structs reachable from needed function signatures, transitively
    /// through field types.
    fn compute_needed_structs(
        &self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
    ) -> std::collections::HashSet<String> {
        let mut needed: std::collections::HashSet<String> = std::collections::HashSet::new();
        for f in &self.fns {
            if self.needed_fns.contains(&f.c_name) {
                collect_type_names(&f.ret, &mut needed);
                for (_, t) in &f.params {
                    collect_type_names(t, &mut needed);
                }
            }
        }
        // Seed from needed function bodies too: structs referenced only in
        // bodies (catch params, `new`, instantiations, typed locals) must
        // still be emitted.
        {
            let mut bodies: Vec<(String, Vec<Stmt>)> = Vec::new();
            for module in modules {
                let mut module_bodies = Vec::new();
                self.collect_fn_bodies(&module.ast, &mut module_bodies, self.ns_prefix.as_str());
                bodies.extend(module_bodies);
            }
            self.collect_fn_bodies(main_ast, &mut bodies, self.ns_prefix.as_str());
            for (c_name, body) in &bodies {
                if self.needed_fns.contains(c_name) {
                    collect_body_type_names(body, &mut needed);
                }
            }
        }
        loop {
            let mut added = false;
            // Monomorphized defs (`__fl_*` names) only exist for real
            // instantiations, so their field/payload types are always
            // scanned: types reachable solely through them (e.g. `shared*`
            // inside `mutRef<T>`) must still become needed.
            for s in &self.structs {
                if needed.contains(&s.name) || s.name.starts_with("__fl_") {
                    for (_, ft) in &s.fields {
                        let mut names = std::collections::HashSet::new();
                        collect_type_names(ft, &mut names);
                        for n in names {
                            if needed.insert(n) {
                                added = true;
                            }
                        }
                    }
                }
            }
            for e in &self.enums {
                if needed.contains(&e.name) || e.name.starts_with("__fl_") {
                    for variant in &e.variants {
                        let payload_tys: Vec<&BaseType> = match &variant.payload {
                            EnumVariantPayload::Tuple(fields) => fields.iter().collect(),
                            EnumVariantPayload::Struct(fields) => {
                                fields.iter().map(|f| &f.type_node).collect()
                            }
                            EnumVariantPayload::None => Vec::new(),
                        };
                        for ty in payload_tys {
                            let mut names = std::collections::HashSet::new();
                            collect_type_names(ty, &mut names);
                            for n in names {
                                if needed.insert(n) {
                                    added = true;
                                }
                            }
                        }
                    }
                }
            }
            if !added {
                break;
            }
        }
        needed
    }

    /// Computes, for each translation unit (module safe-name, `""` for the
    /// main file), the set of type names its emitted declarations actually
    /// reference: signatures and bodies of that module's needed functions
    /// plus the fields/payloads of its needed structs and enums. Monomorphized
    /// `__fl_*` definitions are filtered per TU against this set so headers
    /// only carry the concrete types they use.
    fn compute_module_type_refs(
        &mut self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
        needed_structs: &std::collections::HashSet<String>,
    ) -> BTreeMap<String, std::collections::HashSet<String>> {
        let mut refs: BTreeMap<String, std::collections::HashSet<String>> = BTreeMap::new();
        let mut bodies: Vec<(String, Vec<Stmt>, String)> = Vec::new();
        for module in modules {
            let safe = safe_module_name(&module.name);
            let saved_ns = self.ns_prefix.clone();
            let ns = format!("{}__", safe);
            self.ns_prefix = ns.clone();
            let mut module_bodies = Vec::new();
            self.collect_fn_bodies(&module.ast, &mut module_bodies, &ns);
            for (c_name, body) in module_bodies {
                bodies.push((c_name, body, safe.clone()));
            }
            self.ns_prefix = saved_ns;
        }
        {
            let mut main_bodies = Vec::new();
            self.collect_fn_bodies(main_ast, &mut main_bodies, self.ns_prefix.as_str());
            for (c_name, body) in main_bodies {
                bodies.push((c_name, body, String::new()));
            }
        }
        for (c_name, body, module) in &bodies {
            if !self.needed_fns.contains(c_name) {
                continue;
            }
            let entry = refs.entry(module.clone()).or_default();
            collect_body_type_names(body, entry);
        }
        for f in &self.fns {
            if !self.needed_fns.contains(&f.c_name) {
                continue;
            }
            let entry = refs.entry(f.module.clone()).or_default();
            collect_type_names(&f.ret, entry);
            for (_, ty) in &f.params {
                collect_type_names(ty, entry);
            }
        }
        for s in &self.structs {
            if needed_structs.contains(&s.name) {
                let entry = refs.entry(s.module.clone()).or_default();
                for (_, ty) in &s.fields {
                    collect_type_names(ty, entry);
                }
            }
        }
        for e in &self.enums {
            if needed_structs.contains(&e.name) {
                let entry = refs.entry(e.module.clone()).or_default();
                for variant in &e.variants {
                    let payload_tys: Vec<&BaseType> = match &variant.payload {
                        EnumVariantPayload::Tuple(fields) => fields.iter().collect(),
                        EnumVariantPayload::Struct(fields) => {
                            fields.iter().map(|f| &f.type_node).collect()
                        }
                        EnumVariantPayload::None => Vec::new(),
                    };
                    for ty in payload_tys {
                        collect_type_names(ty, entry);
                    }
                }
            }
        }
        refs
    }

    /// Returns the names of `__fl_*` monomorphized types a TU must define:
    /// the referenced names that are mono items, closed under every type
    /// name mentioned inside a kept mono type's fields/payloads (by value or
    /// pointer — pointer members still need at least the typedef visible).
    fn kept_mono_type_names(
        &self,
        referenced: &std::collections::HashSet<String>,
    ) -> std::collections::HashSet<String> {
        let mut item_names: std::collections::HashSet<String> = std::collections::HashSet::new();
        for s in &self.structs {
            if s.name.starts_with("__fl_") {
                item_names.insert(s.name.clone());
            }
        }
        for e in &self.enums {
            if e.name.starts_with("__fl_") {
                item_names.insert(e.name.clone());
            }
        }
        let mut keep: std::collections::HashSet<String> = referenced
            .iter()
            .filter(|name| item_names.contains(*name))
            .cloned()
            .collect();
        loop {
            let mut added = false;
            let mut mention = |ty: &BaseType, keep: &mut std::collections::HashSet<String>| {
                let mut names = std::collections::HashSet::new();
                collect_type_names(ty, &mut names);
                for name in names {
                    if item_names.contains(&name) && keep.insert(name) {
                        added = true;
                    }
                }
            };
            for s in &self.structs {
                if !keep.contains(&s.name) {
                    continue;
                }
                for (_, ty) in &s.fields {
                    mention(ty, &mut keep);
                }
            }
            for e in &self.enums {
                if !keep.contains(&e.name) {
                    continue;
                }
                for variant in &e.variants {
                    let payload_tys: Vec<&BaseType> = match &variant.payload {
                        EnumVariantPayload::Tuple(fields) => fields.iter().collect(),
                        EnumVariantPayload::Struct(fields) => {
                            fields.iter().map(|f| &f.type_node).collect()
                        }
                        EnumVariantPayload::None => Vec::new(),
                    };
                    for ty in payload_tys {
                        mention(ty, &mut keep);
                    }
                }
            }
            if !added {
                break;
            }
        }
        keep
    }

    /// Computes, for each used module, the set of other module headers its
    /// own header must `#include`. A module header needs another module's
    /// header when its emitted declarations reference that module's types
    /// (function signatures, struct/enum fields, bodies) or call its
    /// functions (including generic variadic template instances routed to
    /// the template's TU). Including only real dependencies avoids the
    /// include cycles a clique of mutual includes would create.
    fn compute_module_include_deps(
        &self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
        used_modules: &[String],
        needed_structs: &std::collections::HashSet<String>,
        type_refs: &BTreeMap<String, std::collections::HashSet<String>>,
    ) -> BTreeMap<String, Vec<String>> {
        let used: std::collections::HashSet<&str> =
            used_modules.iter().map(String::as_str).collect();

        // C type name -> owning module (first definition wins).
        let mut type_module: HashMap<String, String> = HashMap::new();
        for s in &self.structs {
            if !s.module.is_empty() {
                type_module
                    .entry(s.name.clone())
                    .or_insert_with(|| s.module.clone());
            }
        }
        for e in &self.enums {
            if !e.module.is_empty() {
                type_module
                    .entry(e.name.clone())
                    .or_insert_with(|| e.module.clone());
            }
        }
        // Function C name -> owning module.
        let fn_module: HashMap<&str, &str> = self
            .fns
            .iter()
            .filter(|f| !f.module.is_empty())
            .map(|f| (f.c_name.as_str(), f.module.as_str()))
            .collect();

        // Type names referenced inside each needed function's body, keyed by
        // the function's C name (signatures are handled per-module below).
        let mut body_type_names: HashMap<String, std::collections::HashSet<String>> =
            HashMap::new();
        {
            let mut bodies: Vec<(String, Vec<Stmt>)> = Vec::new();
            for module in modules {
                let mut module_bodies = Vec::new();
                self.collect_fn_bodies(&module.ast, &mut module_bodies, self.ns_prefix.as_str());
                bodies.extend(module_bodies);
            }
            self.collect_fn_bodies(main_ast, &mut bodies, self.ns_prefix.as_str());
            for (c_name, body) in &bodies {
                if self.needed_fns.contains(c_name) {
                    let mut names = std::collections::HashSet::new();
                    collect_body_type_names(body, &mut names);
                    if !names.is_empty() {
                        body_type_names.insert(c_name.clone(), names);
                    }
                }
            }
        }

        // `emit_mono_type_defs` renders each module's referenced `__fl_*`
        // struct/enum into that module's header, so each header must also
        // include the modules owning the plain types those monomorphized
        // fields reference (e.g. `shared* counter` inside
        // `mutRef<node<T>>`). Computed per module from its kept set.
        let empty_refs = std::collections::HashSet::new();
        let mut result: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for module in used_modules {
            let mut type_names: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mono_kept = self.kept_mono_type_names(type_refs.get(module).unwrap_or(&empty_refs));
            for s in self.structs.iter().filter(|s| mono_kept.contains(&s.name)) {
                for (_, ty) in &s.fields {
                    collect_type_names(ty, &mut type_names);
                }
            }
            for e in self.enums.iter().filter(|e| mono_kept.contains(&e.name)) {
                for variant in &e.variants {
                    let payload_tys: Vec<&BaseType> = match &variant.payload {
                        EnumVariantPayload::Tuple(fields) => fields.iter().collect(),
                        EnumVariantPayload::Struct(fields) => {
                            fields.iter().map(|f| &f.type_node).collect()
                        }
                        EnumVariantPayload::None => Vec::new(),
                    };
                    for ty in payload_tys {
                        collect_type_names(ty, &mut type_names);
                    }
                }
            }
            type_names.retain(|name| !name.starts_with("__fl_"));
            let mut deps: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

            // Function signatures, bodies, and call edges owned by this
            // module.
            for f in self
                .fns
                .iter()
                .filter(|f| f.module == *module && self.needed_fns.contains(&f.c_name))
            {
                collect_type_names(&f.ret, &mut type_names);
                for (_, t) in &f.params {
                    collect_type_names(t, &mut type_names);
                }
                if let Some(names) = body_type_names.get(&f.c_name) {
                    type_names.extend(names.iter().cloned());
                }
                if let Some(callees) = self.fn_call_edges.get(&f.c_name) {
                    for callee in callees {
                        if let Some(callee_module) = fn_module.get(callee.as_str())
                            && *callee_module != module.as_str()
                        {
                            deps.insert((*callee_module).to_string());
                        }
                    }
                }
            }

            // Field/payload types of the structs and enums this module's
            // header emits.
            for s in self
                .structs
                .iter()
                .filter(|s| s.module == *module && needed_structs.contains(&s.name))
            {
                for (_, ty) in &s.fields {
                    collect_type_names(ty, &mut type_names);
                }
            }
            for e in self
                .enums
                .iter()
                .filter(|e| e.module == *module && needed_structs.contains(&e.name))
            {
                for variant in &e.variants {
                    let payload_tys: Vec<&BaseType> = match &variant.payload {
                        EnumVariantPayload::Tuple(fields) => fields.iter().collect(),
                        EnumVariantPayload::Struct(fields) => {
                            fields.iter().map(|f| &f.type_node).collect()
                        }
                        EnumVariantPayload::None => Vec::new(),
                    };
                    for ty in payload_tys {
                        collect_type_names(ty, &mut type_names);
                    }
                }
            }

            // Generic variadic template instances called from this module
            // are emitted into the template's TU.
            for (caller, callee) in &self.variadic_module_edges {
                if caller == module {
                    deps.insert(callee.clone());
                }
            }

            for name in type_names {
                if let Some(owner) = type_module.get(&name)
                    && owner != module
                {
                    deps.insert(owner.clone());
                }
            }

            deps.retain(|dep| used.contains(dep.as_str()));
            deps.remove(module);
            result.insert(module.clone(), deps.into_iter().collect());
        }
        result
    }
    /// Emits function bodies and global initializers for one AST.
    fn emit_bodies_for(&mut self, ast: &[Stmt]) -> Result<(), String> {
        for stmt in ast {
            self.emit_top_stmt(stmt)?;
        }
        Ok(())
    }

    /// Emits the `static` C function definitions for every lambda lowered
    /// during the current translation unit's body pass. Definitions are
    /// appended at the end of the TU; their prototypes were inserted into
    /// the prototype region when each lambda expression was visited.
    fn flush_pending_lambda_defs(&mut self) -> Result<(), String> {
        let mut index = 0;
        while index < self.pending_lambda_defs.len() {
            let def = self.pending_lambda_defs[index].clone();
            index += 1;
            let ret_ct = types::c_type(&def.ret)
                .map_err(|e| format!("{} (in lambda `{}`)", e, def.c_name))?;
            let param_str = if def.params.is_empty() {
                "void".to_string()
            } else {
                def.params
                    .iter()
                    .map(|(name, ty)| {
                        types::c_type(ty)
                            .map(|ct| format!("{} {}", ct, name))
                            .map_err(|e| format!("{} (in lambda `{}`)", e, def.c_name))
                    })
                    .collect::<Result<Vec<_>, _>>()?
                    .join(", ")
            };
            self.emit_line(&format!(
                "static {} {}({}) {{",
                ret_ct, def.c_name, param_str
            ));
            self.indent_level_inc();
            let saved_var_types = std::mem::take(&mut self.var_types);
            let saved_return = self.current_return_type.take();
            let saved_fn = std::mem::replace(&mut self.current_fn_name, def.c_name.clone());
            let saved_expected = self.current_expected_type.take();
            for (name, ty) in &def.params {
                self.var_types.insert(name.clone(), ty.clone());
            }
            self.current_return_type = Some(def.ret.clone());
            self.dropped_local_vars.clear();
            // `(void)p;` keeps `-Wunused-parameter` quiet for params the
            // lambda body never reads (e.g. wildcard `_` params lowered to
            // `__unused_N`).
            for (name, _) in &def.params {
                self.emit_line(&format!("(void){};", name));
            }
            let mut body_error = None;
            if let Err(e) = self.visit_scoped_stmts(&def.body) {
                body_error = Some(e);
            }
            self.var_types = saved_var_types;
            self.current_return_type = saved_return;
            self.current_fn_name = saved_fn;
            self.current_expected_type = saved_expected;
            if let Some(e) = body_error {
                return Err(format!("{} (in lambda `{}`)", e, def.c_name));
            }
            self.indent_level_dec();
            self.emit_line("}");
            self.emit_line("");
        }
        // All queued definitions were emitted (including any discovered
        // while rendering earlier lambda bodies); clear so a later flush
        // does not redefine them.
        self.pending_lambda_defs.clear();
        Ok(())
    }

    /// Registers a named executable block (`name -> T { ... }` or
    /// `name { ... }`) as a zero-argument `static` thunk, mirroring the C++
    /// backend's callable-block struct. Calls `name()` resolve through
    /// `block_fn_names`. Blocks containing `yield` need coroutine state
    /// machines, which the C99 backend does not implement.
    pub(crate) fn register_block_fn(
        &mut self,
        name: &str,
        return_type: Option<&BaseType>,
        statements: &[Stmt],
    ) -> Result<(), String> {
        if stmts_contain_yield(statements) {
            return Err(format!(
                "executable block `{name}` uses `yield`, which the C99 backend does not support"
            ));
        }
        let ret = return_type.cloned().unwrap_or(BaseType::Void);
        let ret_ct = types::c_type(&ret).map_err(|e| format!("{} (in block `{name}`)", e))?;
        self.block_counter += 1;
        let c_name = format!("__fl_block_{}", self.block_counter);
        self.block_fn_names
            .insert(name.to_string(), (c_name.clone(), ret.clone()));
        let proto = format!("static {} {}(void);\n", ret_ct, c_name);
        match self.lambda_proto_pos {
            Some(pos) if pos <= self.output.len() => {
                self.output.insert_str(pos, &proto);
            }
            _ => {
                return Err(format!(
                    "C99 block `{name}` has no prototype insertion point"
                ));
            }
        }
        self.pending_lambda_defs.push(LambdaDef {
            c_name,
            ret,
            params: Vec::new(),
            body: statements.to_vec(),
        });
        Ok(())
    }

    /// Resolves `fn alias using target;` declarations into real signatures:
    /// the alias gets its own `FnSig` (same shape as the target) plus a
    /// forwarding wrapper emitted by `emit_fn_alias_wrappers`.
    fn resolve_fn_aliases(&mut self) {
        let pending = std::mem::take(&mut self.pending_fn_aliases);
        for (name, ns, target, module) in pending {
            // Aliases declared inside imported module files would need a
            // wrapper in that module's TU; only main-file aliases are
            // lowered for now.
            if !module.is_empty() {
                continue;
            }
            let alias_c_name = format!("{}{}", ns, name);
            if self.fns.iter().any(|f| f.c_name == alias_c_name) {
                continue;
            }
            let target_sig = self
                .fns
                .iter()
                .find(|f| {
                    !f.is_method
                        && f.ns == ns
                        && f.base_name == target
                        && f.variadic_index.is_none()
                })
                .or_else(|| {
                    self.fns.iter().find(|f| {
                        !f.is_method
                            && f.base_name == target
                            && f.module.is_empty()
                            && f.variadic_index.is_none()
                    })
                })
                .or_else(|| {
                    self.fns.iter().find(|f| {
                        !f.is_method && f.base_name == target && f.variadic_index.is_none()
                    })
                })
                .cloned();
            let Some(tsig) = target_sig else {
                continue;
            };
            let mut sig = tsig.clone();
            sig.c_name = alias_c_name.clone();
            sig.base_name = name.clone();
            sig.ns = ns.clone();
            sig.is_method = false;
            sig.impl_target = None;
            sig.module = String::new();
            self.fn_alias_wrappers.push((
                alias_c_name.clone(),
                sig.ret.clone(),
                sig.params.clone(),
                tsig.c_name.clone(),
            ));
            self.fns.push(sig);
        }
    }

    /// Emits C bodies for resolved `fn alias using target;` wrappers:
    /// `ret alias(p...) { return target(p...); }`.
    fn emit_fn_alias_wrappers(&mut self) -> Result<(), String> {
        let wrappers = std::mem::take(&mut self.fn_alias_wrappers);
        for (c_name, ret, params, target_c_name) in wrappers {
            if !self.needed_fns.contains(&c_name) {
                continue;
            }
            let ret_ct =
                types::c_type(&ret).map_err(|e| format!("{} (in function `{}`)", e, c_name))?;
            let mut param_strs: Vec<String> = Vec::new();
            let mut arg_names: Vec<String> = Vec::new();
            for (i, (pname, pty)) in params.iter().enumerate() {
                let ct = types::c_type(pty)
                    .map_err(|e| format!("{} (in function `{}`, param `{}`)", e, c_name, pname))?;
                let an = if pname.is_empty() {
                    format!("__fl_arg{}", i)
                } else {
                    pname.clone()
                };
                param_strs.push(format!("{} {}", ct, an));
                arg_names.push(an);
            }
            let param_str = if param_strs.is_empty() {
                "void".to_string()
            } else {
                param_strs.join(", ")
            };
            let args = arg_names.join(", ");
            self.emit_line(&format!("{} {}({}) {{", ret_ct, c_name, param_str));
            self.indent_level_inc();
            if ret_ct == "void" {
                self.emit_line(&format!("{}({});", target_c_name, args));
            } else {
                self.emit_line(&format!("return {}({});", target_c_name, args));
            }
            self.indent_level_dec();
            self.emit_line("}");
        }
        Ok(())
    }

    /// Computes which functions are actually called, starting from `main`.
    /// Only these functions will have bodies emitted (dead code elimination).
    ///
    /// Runs in three phases so unreachable prelude modules cannot pollute
    /// the reachable set:
    /// 1. A silent pass builds the raw call graph over every body. Side
    ///    effects that only matter for reachable code (speculative
    ///    method-name candidates, generic variadic template uses) are
    ///    discarded afterwards.
    /// 2. A precise BFS from `main` over the call graph yields the
    ///    definitely-reachable `needed_fns`.
    /// 3. A fixpoint re-scans only the bodies of reachable functions and
    ///    used variadic templates, recording speculative candidates and
    ///    further template uses from that reachable set alone.
    fn compute_needed_fns(
        &mut self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
        additional_roots: &std::collections::HashSet<String>,
    ) {
        // Recomputed from scratch each monomorphization fixpoint round.
        self.needed_fns.clear();
        self.speculative_fns.clear();
        self.speculative_scan_calls.clear();
        // Build a map from function C name to the set of C names it calls.
        let mut call_graph: HashMap<String, Vec<String>> = HashMap::new();
        // Every collected body plus its parameter default-value expressions,
        // kept for the reachable-only rescan in phase 3. The namespace
        // prefix is stored alongside so unqualified calls resolve to the
        // owning module's functions exactly as during the initial scan.
        let mut all_bodies: Vec<(String, Vec<Stmt>, Vec<Expr>, String)> = Vec::new();
        // Collect all function bodies for scanning.
        // Collect and scan per module with its prefix active so unqualified
        // calls resolve to the owning module's functions (same-named private
        // helpers in different modules must not be conflated).
        for module in modules {
            let saved_ns = self.ns_prefix.clone();
            self.ns_prefix = format!("{}__", safe_module_name(&module.name));
            let mut bodies = Vec::new();
            self.collect_fn_bodies_full(&module.ast, &mut bodies, self.ns_prefix.as_str());
            for (c_name, body, defaults) in bodies {
                let mut calls = Vec::new();
                self.scan_body_for_calls(&body, &mut calls);
                for default in &defaults {
                    self.scan_expr_for_calls(default, &mut calls);
                }
                call_graph.insert(c_name.clone(), calls);
                all_bodies.push((c_name, body, defaults, self.ns_prefix.clone()));
            }
            self.ns_prefix = saved_ns;
        }
        {
            let mut bodies = Vec::new();
            self.collect_fn_bodies_full(main_ast, &mut bodies, self.ns_prefix.as_str());
            for (c_name, body, defaults) in bodies {
                let mut calls = Vec::new();
                self.scan_body_for_calls(&body, &mut calls);
                for default in &defaults {
                    self.scan_expr_for_calls(default, &mut calls);
                }
                call_graph.insert(c_name.clone(), calls);
                all_bodies.push((c_name, body, defaults, self.ns_prefix.clone()));
            }
        }
        self.fn_call_edges = call_graph.clone();
        // Phase 1 side effects were recorded for unreachable bodies too;
        // drop them. Phase 3 rebuilds them from reachable bodies only.
        self.speculative_scan_calls.clear();
        self.used_variadic_templates.clear();
        self.variadic_template_modules.clear();
        self.variadic_module_edges.clear();
        // BFS from `main` and post-expansion roots supplied by semantic
        // reachability. Monomorphized calls can have names the AST scanner
        // cannot resolve back to their owning module signatures.
        let mut queue = vec!["main".to_string()];
        for function in &self.fns {
            if !function.is_method
                && additional_roots.iter().any(|root| {
                    let root_name = root
                        .split('#')
                        .next()
                        .unwrap_or(root)
                        .rsplit("::")
                        .next()
                        .unwrap_or(root);
                    root == &function.c_name
                        || root_name == function.base_name
                        || function.c_name.ends_with(&format!("__{}", root_name))
                })
            {
                queue.push(function.c_name.clone());
            }
        }
        while let Some(name) = queue.pop() {
            if !self.needed_fns.insert(name.clone()) {
                continue;
            }
            if let Some(callees) = call_graph.get(&name) {
                for callee in callees {
                    if !self.needed_fns.contains(callee) {
                        queue.push(callee.clone());
                    }
                }
            }
        }
        let reachable_method_targets = self
            .fns
            .iter()
            .filter(|function| self.needed_fns.contains(&function.c_name))
            .filter_map(|function| function.impl_target.clone())
            .collect::<std::collections::HashSet<_>>();
        for function in &self.fns {
            if function.base_name.starts_with("fastlang_base_")
                && function
                    .impl_target
                    .as_ref()
                    .is_some_and(|target| reachable_method_targets.contains(target))
            {
                queue.push(function.c_name.clone());
            }
        }
        while let Some(name) = queue.pop() {
            if !self.needed_fns.insert(name.clone()) {
                continue;
            }
            if let Some(callees) = call_graph.get(&name) {
                for callee in callees {
                    if !self.needed_fns.contains(callee) {
                        queue.push(callee.clone());
                    }
                }
            }
        }
        // Phase 3: reachable-only speculation and variadic-template fixpoint.
        // Bodies of reachable functions are re-scanned once each; scans may
        // add speculative candidates (whose transitive callees join
        // `needed_fns` as speculative) and mark further variadic templates,
        // whose bodies are then scanned in turn.
        let mut scanned_bodies: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut scanned_templates: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        loop {
            let mut progressed = false;
            for (c_name, body, defaults, ns) in &all_bodies {
                if !self.needed_fns.contains(c_name) || scanned_bodies.contains(c_name) {
                    continue;
                }
                scanned_bodies.insert(c_name.clone());
                let saved_ns = self.ns_prefix.clone();
                self.ns_prefix = ns.clone();
                let mut calls = Vec::new();
                let body_is_speculative = self.speculative_fns.contains(c_name);
                self.scan_body_for_calls(body, &mut calls);
                for default in defaults {
                    self.scan_expr_for_calls(default, &mut calls);
                }
                self.ns_prefix = saved_ns;
                progressed = true;
                if body_is_speculative {
                    // Precise calls inside a speculative body stay
                    // speculative: they are only emitted if the speculative
                    // root is actually called.
                    self.speculative_scan_calls.extend(calls);
                } else {
                    self.mark_precise_callees_needed(&call_graph, calls);
                }
            }
            // Resolve imprecise method-name candidates: anything already
            // needed through a precise call edge stays precise; names reached
            // only via speculative seeds (or their callees) are marked
            // speculative so a lowering failure can skip the dead definition.
            let seeds = std::mem::take(&mut self.speculative_scan_calls);
            let mut speculative_queue = seeds;
            while let Some(name) = speculative_queue.pop() {
                if self.needed_fns.contains(&name) {
                    continue;
                }
                self.needed_fns.insert(name.clone());
                self.speculative_fns.insert(name.clone());
                progressed = true;
                if let Some(callees) = call_graph.get(&name) {
                    for callee in callees {
                        if !self.needed_fns.contains(callee) {
                            speculative_queue.push(callee.clone());
                        }
                    }
                }
            }
            // Generic variadic templates are not ordinary functions, so
            // calls inside their bodies never entered the call graph.
            // Scanning may discover further template calls (and mark their
            // modules), so iterate until no new template becomes reachable.
            let ready: Vec<String> = self
                .used_variadic_templates
                .iter()
                .filter(|key| !scanned_templates.contains(*key))
                .cloned()
                .collect();
            for key in ready {
                scanned_templates.insert(key.clone());
                let Some(template) = self.generic_variadic_templates.get(&key).cloned() else {
                    continue;
                };
                let saved_ns = self.ns_prefix.clone();
                self.ns_prefix = template.ns.clone();
                let mut calls = Vec::new();
                self.scan_body_for_calls(&template.body, &mut calls);
                self.ns_prefix = saved_ns;
                progressed = true;
                self.mark_precise_callees_needed(&call_graph, calls);
            }
            if !progressed {
                break;
            }
        }
    }

    /// Inserts `seeds` and their transitive call-graph callees into
    /// `needed_fns` as precisely reachable functions.
    fn mark_precise_callees_needed(
        &mut self,
        call_graph: &HashMap<String, Vec<String>>,
        seeds: Vec<String>,
    ) {
        let mut queue: Vec<String> = seeds
            .into_iter()
            .filter(|name| !self.needed_fns.contains(name))
            .collect();
        while let Some(name) = queue.pop() {
            if !self.needed_fns.insert(name.clone()) {
                continue;
            }
            if let Some(callees) = call_graph.get(&name) {
                for callee in callees {
                    if !self.needed_fns.contains(callee) {
                        queue.push(callee.clone());
                    }
                }
            }
        }
    }

    /// Collects function bodies from an AST for call-graph analysis. `ns`
    /// is the namespace prefix active for `ast` so nested `NamespaceDecl`s
    /// resolve free functions to the right `FnSig`.
    fn collect_fn_bodies(&self, ast: &[Stmt], out: &mut Vec<(String, Vec<Stmt>)>, ns: &str) {
        let mut full = Vec::new();
        self.collect_fn_bodies_full(ast, &mut full, ns);
        out.extend(full.into_iter().map(|(c_name, body, _)| (c_name, body)));
    }

    /// Like `collect_fn_bodies` but also returns each function's parameter
    /// default-value expressions: calls inside defaults (e.g. the
    /// `T.default()` lowering of `get_or`'s fallback) are real callees that
    /// reachability must see even though they never appear in the body.
    fn collect_fn_bodies_full(
        &self,
        ast: &[Stmt],
        out: &mut Vec<(String, Vec<Stmt>, Vec<Expr>)>,
        ns: &str,
    ) {
        for stmt in ast {
            match stmt {
                Stmt::Declaration(decl) => self.collect_decl_bodies(decl, out, None, ns),
                Stmt::Splice(stmts) => self.collect_fn_bodies_full(stmts, out, ns),
                _ => {}
            }
        }
    }

    /// Collects function bodies from a declaration. `impl_target` is `Some`
    /// when recursing inside an `impl`/`handle` block so method signatures
    /// resolve by target instead of the free-function namespace.
    fn collect_decl_bodies(
        &self,
        decl: &Decl,
        out: &mut Vec<(String, Vec<Stmt>, Vec<Expr>)>,
        impl_target: Option<&str>,
        ns: &str,
    ) {
        match decl {
            Decl::FnDecl {
                name,
                params,
                body,
                is_prototype,
                ..
            } => {
                if *is_prototype {
                    return;
                }
                let default_exprs: Vec<Expr> = params
                    .iter()
                    .filter_map(|p| p.default_value.clone())
                    .collect();
                if let Some(target) = impl_target {
                    // Method: match signatures by impl target, name, and
                    // arity (`this` adds one leading parameter for instance
                    // methods). Fall back to every same-name overload so
                    // reachability never misses a body.
                    let is_instance = decl.is_instance_method();
                    let expected = params.len() + usize::from(is_instance);
                    let mut candidates: Vec<&FnSig> = self
                        .fns
                        .iter()
                        .filter(|f| {
                            f.base_name == *name
                                && f.is_method
                                && f.impl_target.as_deref() == Some(target)
                        })
                        .collect();
                    let exact: Vec<&FnSig> = candidates
                        .iter()
                        .copied()
                        .filter(|f| f.params.len() == expected)
                        .collect();
                    if !exact.is_empty() {
                        candidates = exact;
                    }
                    // Same-arity overloads: narrow by declared parameter
                    // types so each decl binds only its own signature.
                    if candidates.len() > 1 {
                        let typed: Vec<&FnSig> = candidates
                            .iter()
                            .copied()
                            .filter(|sig| {
                                sig.params
                                    .iter()
                                    .skip(usize::from(is_instance))
                                    .zip(params.iter())
                                    .all(|((_, sig_ty), param)| {
                                        sig_ty == &param.type_node
                                            || crate::backend::c::expr::ctor_type_compatible(
                                                sig_ty,
                                                &param.type_node,
                                            )
                                    })
                            })
                            .collect();
                        if !typed.is_empty() {
                            candidates = typed;
                        }
                    }
                    for sig in candidates {
                        out.push((sig.c_name.clone(), body.clone(), default_exprs.clone()));
                    }
                    return;
                }
                // Free function: bind the decl to its signature(s) by
                // name/arity/namespace. Same-arity overloads cannot be
                // distinguished without argument types, so — mirroring the
                // method path above — keep every type-compatible candidate:
                // dropping one would leave its body's calls unscanned while
                // reachability still emits the overload.
                let mut candidates = self.fn_sig_candidates(name, params.len(), ns);
                let exact: Vec<&FnSig> = candidates
                    .iter()
                    .copied()
                    .filter(|sig| sig.params.len() == params.len())
                    .collect();
                if !exact.is_empty() {
                    candidates = exact;
                }
                if candidates.len() > 1 {
                    let typed: Vec<&FnSig> = candidates
                        .iter()
                        .copied()
                        .filter(|sig| {
                            sig.params
                                .iter()
                                .zip(params.iter())
                                .all(|((_, sig_ty), param)| {
                                    sig_ty == &param.type_node
                                        || crate::backend::c::expr::ctor_type_compatible(
                                            sig_ty,
                                            &param.type_node,
                                        )
                                })
                        })
                        .collect();
                    if !typed.is_empty() {
                        candidates = typed;
                    }
                }
                for sig in candidates {
                    out.push((sig.c_name.clone(), body.clone(), default_exprs.clone()));
                }
            }
            Decl::NamespaceDecl { name, decls, .. } => {
                let nested_ns = format!("{ns}{name}__");
                for d in decls {
                    self.collect_decl_bodies(d, out, impl_target, &nested_ns);
                }
            }
            Decl::ImplDecl {
                target,
                methods,
                handle_block,
                static_block,
                ..
            } => {
                for m in methods.iter().chain(handle_block).chain(static_block) {
                    self.collect_decl_bodies(m, out, Some(target), ns);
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
                for m in public_block
                    .iter()
                    .chain(private_block)
                    .chain(protected_block)
                    .chain(handle_block)
                    .chain(static_block)
                {
                    self.collect_decl_bodies(m, out, Some(name), ns);
                }
            }
            _ => {}
        }
    }

    /// Scans a function body for calls to other functions.
    fn scan_body_for_calls(&mut self, body: &[Stmt], calls: &mut Vec<String>) {
        for stmt in body {
            self.scan_stmt_for_calls(stmt, calls);
        }
    }

    fn scan_either_block(&mut self, block: &EitherBlock, calls: &mut Vec<String>) {
        match block {
            EitherBlock::Inline(stmts) => {
                for s in stmts {
                    self.scan_stmt_for_calls(s, calls);
                }
            }
            EitherBlock::External(e) => self.scan_expr_for_calls(e, calls),
        }
    }

    /// Scans a statement for function calls.
    fn scan_stmt_for_calls(&mut self, stmt: &Stmt, calls: &mut Vec<String>) {
        match stmt {
            Stmt::ExpressionStmt(e) | Stmt::CallStmt(e) | Stmt::ReturnStmt(Some(e)) => {
                self.scan_expr_for_calls(e, calls);
            }
            Stmt::ReturnStmt(None) => {}
            Stmt::Declaration(Decl::VarDecl {
                type_node,
                value,
                assign_op,
                ..
            }) => {
                self.scan_expr_for_calls(value, calls);
                // `Box(5)` / `new Box(7)` with omitted generic arguments are
                // lowered through the *declared* type's monomorphized
                // constructor; record that callee so its body stays alive.
                if let Ok(decl_ct) = types::c_type(type_node) {
                    let ctor_args: Option<&[Expr]> = match value {
                        Expr::New { target, .. } => match target.as_ref() {
                            Expr::Instantiate { args, .. } | Expr::Call { args, .. } => Some(args),
                            _ => None,
                        },
                        Expr::Call { callee, args, .. }
                            if matches!(callee.as_ref(), Expr::Identifier(_)) =>
                        {
                            Some(args)
                        }
                        _ => None,
                    };
                    if let Some(args) = ctor_args
                        && let Some(sig) =
                            self.resolve_constructor_sig_args(&decl_ct, args).cloned()
                    {
                        calls.push(sig.c_name.clone());
                    }
                }
                if assign_op == "->" {
                    // `T x -> value` dispatches to the type's `arrow_assign`
                    // (or `arrow`) handle; the declared type is unknown at
                    // scan time so all same-named handle methods are
                    // speculative candidates.
                    for handle_name in ["arrow_assign", "arrow"] {
                        for f in &self.fns {
                            if f.base_name == handle_name
                                && f.is_method
                                && f.params.first().map(|p| p.0.as_str()) == Some("this")
                            {
                                self.speculative_scan_calls.push(f.c_name.clone());
                            }
                        }
                    }
                }
                if matches!(assign_op.as_str(), "" | "=" | ":=") {
                    // `T x = value` dispatches to the type's `equal_assign`
                    // (or `equal`) handle when one exists; same speculative
                    // candidate treatment as `->` above.
                    for handle_name in ["equal_assign", "equal"] {
                        for f in &self.fns {
                            if f.base_name == handle_name
                                && f.is_method
                                && f.params.first().map(|p| p.0.as_str()) == Some("this")
                            {
                                self.speculative_scan_calls.push(f.c_name.clone());
                            }
                        }
                    }
                }
                // Stack values with a `drop` handle are dropped at scope
                // exit even without an explicit `del`; queue every `drop`
                // candidate for droppable declared types (the called set
                // keeps only the ones actually emitted).
                let norm = types::normalize_wrapper_type(type_node);
                let droppable = matches!(
                    norm,
                    BaseType::Struct { .. }
                        | BaseType::Enum { .. }
                        | BaseType::Blueprint { .. }
                        | BaseType::Block { .. }
                        | BaseType::Label { .. }
                );
                if droppable {
                    for f in &self.fns {
                        if f.base_name == "drop"
                            && f.is_method
                            && f.params.first().map(|p| p.0.as_str()) == Some("this")
                        {
                            self.speculative_scan_calls.push(f.c_name.clone());
                        }
                    }
                }
            }
            Stmt::Declaration(Decl::DestructureDecl { assignments, .. }) => {
                for (_, _, value) in assignments {
                    self.scan_expr_for_calls(value, calls);
                }
            }
            Stmt::Block(stmts) | Stmt::ThisBlock(stmts) | Stmt::Splice(stmts) => {
                for s in stmts {
                    self.scan_stmt_for_calls(s, calls);
                }
            }
            Stmt::IfStmt {
                condition,
                then_block,
                else_block,
            } => {
                self.scan_expr_for_calls(condition, calls);
                for s in then_block {
                    self.scan_stmt_for_calls(s, calls);
                }
                if let Some(eb) = else_block {
                    for s in eb {
                        self.scan_stmt_for_calls(s, calls);
                    }
                }
            }
            Stmt::WhileStmt { condition, body } => {
                self.scan_expr_for_calls(condition, calls);
                self.scan_either_block(body, calls);
            }
            Stmt::DoWhileStmt { body, condition } => {
                self.scan_either_block(body, calls);
                self.scan_expr_for_calls(condition, calls);
            }
            Stmt::LoopStmt { count, body } => {
                if let Some(count) = count {
                    self.scan_expr_for_calls(count, calls);
                }
                self.scan_either_block(body, calls);
            }
            Stmt::ForInStmt {
                item,
                iterable,
                body,
            } => {
                self.scan_stmt_for_calls(item, calls);
                self.scan_expr_for_calls(iterable, calls);
                self.scan_either_block(body, calls);
                // Non-array iterables lower through the iterator protocol
                // (`iter`/`is_done_iter`/`next` handle methods); receiver
                // types are unknown at scan time so all same-named handle
                // methods are speculative candidates.
                for handle_name in ["iter", "is_done_iter", "next"] {
                    for f in &self.fns {
                        if f.base_name == handle_name
                            && f.is_method
                            && f.params.first().map(|p| p.0.as_str()) == Some("this")
                        {
                            self.speculative_scan_calls.push(f.c_name.clone());
                        }
                    }
                }
            }
            Stmt::SwitchStmt {
                condition, cases, ..
            } => {
                self.scan_expr_for_calls(condition, calls);
                for s in cases {
                    self.scan_stmt_for_calls(s, calls);
                }
            }
            Stmt::CaseStmt { option, set, body } => {
                self.scan_expr_for_calls(option, calls);
                self.scan_expr_for_calls(set, calls);
                for s in body {
                    self.scan_stmt_for_calls(s, calls);
                }
            }
            Stmt::YieldStmt(Some(e))
            | Stmt::GotoStmt(e)
            | Stmt::AddPropertyStmt { value: e, .. } => self.scan_expr_for_calls(e, calls),
            Stmt::DelStmt { target, is_array } => {
                self.scan_expr_for_calls(target, calls);
                if *is_array {
                    // `del arr[]` lowers to `__fl_array_free` — a runtime
                    // helper, not a collected function, so nothing else to
                    // record here.
                } else {
                    // The receiver type is unknown at scan time, so every
                    // `drop` handle method is a speculative candidate; only
                    // the ones actually emitted stay alive.
                    for f in &self.fns {
                        if f.base_name == "drop"
                            && f.is_method
                            && f.params.first().map(|p| p.0.as_str()) == Some("this")
                        {
                            self.speculative_scan_calls.push(f.c_name.clone());
                        }
                    }
                }
            }
            Stmt::YieldStmt(None) | Stmt::BreakStmt | Stmt::ContinueStmt | Stmt::LeaveStmt => {}
            // `@compile` validation blocks are erased by the C99 backend, so
            // nothing inside them can be runtime-reachable.
            Stmt::CompileValidation { .. } => {}
            Stmt::Declaration(Decl::ArrayDecl { length, value, .. }) => {
                self.scan_expr_for_calls(length, calls);
                self.scan_expr_for_calls(value, calls);
            }
            Stmt::Declaration(Decl::ObjectDestructureDecl { rhs, .. }) => {
                self.scan_expr_for_calls(rhs, calls);
            }
            Stmt::Declaration(Decl::ObjectDecl { fields, .. }) => {
                for field in fields {
                    self.scan_expr_for_calls(&field.value, calls);
                }
            }
            Stmt::Declaration(Decl::BlockDecl { statements, .. }) => {
                for s in statements {
                    self.scan_stmt_for_calls(s, calls);
                }
            }
            Stmt::ForStmt {
                init,
                condition,
                increment,
                body,
            } => {
                if let Some(s) = init {
                    self.scan_stmt_for_calls(s, calls);
                }
                if let Some(e) = condition {
                    self.scan_expr_for_calls(e, calls);
                }
                if let Some(s) = increment {
                    self.scan_stmt_for_calls(s, calls);
                }
                match body {
                    EitherBlock::Inline(stmts) => {
                        for s in stmts {
                            self.scan_stmt_for_calls(s, calls);
                        }
                    }
                    EitherBlock::External(e) => self.scan_expr_for_calls(e, calls),
                }
            }
            Stmt::ReassignStmt { target, op, value } => {
                self.scan_expr_for_calls(target, calls);
                self.scan_expr_for_calls(value, calls);
                // `target op= value` may dispatch to a handle method
                // (`=` -> `equal`, `+=` -> `add_reassign`, ...); receiver
                // types are unknown at scan time so every same-named handle
                // method is a speculative candidate.
                let handle = crate::middle_end::semantic::handle_resolver::op_to_handle(op);
                if !matches!(
                    handle,
                    crate::frontend::parser::ast::HandleMethods::NotFound
                ) {
                    let mut names = vec![handle.as_str().to_string()];
                    if let Some(base) = handle.as_str().strip_suffix("_reassign") {
                        names.push(base.to_string());
                    }
                    for f in &self.fns {
                        if f.is_method
                            && f.params.first().map(|p| p.0.as_str()) == Some("this")
                            && names.iter().any(|n| n == &f.base_name)
                        {
                            self.speculative_scan_calls.push(f.c_name.clone());
                        }
                    }
                }
            }
            Stmt::ThrowStmt(e) => self.scan_expr_for_calls(e, calls),
            Stmt::TryCatchStmt { try_block, catches } => {
                for s in try_block {
                    self.scan_stmt_for_calls(s, calls);
                }
                for c in catches {
                    for s in &c.body {
                        self.scan_stmt_for_calls(s, calls);
                    }
                }
            }
            _ => {}
        }
    }

    /// Records that the module currently being scanned calls a generic
    /// variadic template owned by `template_module`, so the caller's header
    /// can `#include` the template's module header for the instance
    /// prototype.
    fn note_variadic_template_call(&mut self, template_module: &str) {
        if template_module.is_empty() {
            return;
        }
        let caller = self.ns_prefix.trim_end_matches("__").to_string();
        if caller != template_module {
            self.variadic_module_edges
                .insert((caller, template_module.to_string()));
        }
    }

    /// Records modules whose generic variadic templates are invoked by the
    /// scanned call, so their instantiated bodies can be routed to the
    /// template's own translation unit.
    fn mark_variadic_template_modules_by_name(&mut self, name: &str) {
        let matched: Vec<(String, String)> = self
            .generic_variadic_templates
            .values()
            .filter(|template| template.base_name == name)
            .map(|template| (template.c_name.clone(), template.module.clone()))
            .collect();
        for (c_name, module) in matched {
            self.used_variadic_templates.insert(c_name);
            if !module.is_empty() {
                self.variadic_template_modules.insert(module.clone());
                self.note_variadic_template_call(&module);
            }
        }
    }

    fn mark_variadic_template_modules_ns(&mut self, namespace: &str, name: &str) {
        let matched: Vec<(String, String)> = self
            .generic_variadic_templates
            .values()
            .filter(|template| {
                template.base_name == name
                    && template_ns_matches(&template.ns, namespace, &self.ns_prefix)
            })
            .map(|template| (template.c_name.clone(), template.module.clone()))
            .collect();
        for (c_name, module) in matched {
            self.used_variadic_templates.insert(c_name);
            if !module.is_empty() {
                self.variadic_template_modules.insert(module.clone());
                self.note_variadic_template_call(&module);
            }
        }
    }

    /// Scans an expression for function calls.
    fn scan_expr_for_calls(&mut self, expr: &Expr, calls: &mut Vec<String>) {
        match expr {
            Expr::Call {
                callee,
                generics,
                args,
            } => {
                // Resolve the callee to a C name.
                match callee.as_ref() {
                    Expr::Identifier(name) => {
                        self.mark_variadic_template_modules_by_name(name);
                        // Type-aware overload resolution happens at emission;
                        // the scan cannot see argument types, so keep every
                        // arity-compatible candidate reachable.
                        let candidates = self.fn_sig_candidates_owned(name, args.len());
                        if !candidates.is_empty() {
                            // `fn_name` arguments bound to meta-type
                            // (`function`/`object`) parameters still need
                            // their bodies emitted even though they are
                            // never call targets.
                            let meta_positions: Vec<usize> = (0..args.len())
                                .filter(|i| {
                                    candidates.iter().any(|sig| {
                                        sig.params
                                            .get(*i)
                                            .is_some_and(|(_, ty)| C99Generator::is_meta_type(ty))
                                    })
                                })
                                .collect();
                            for (i, a) in args.iter().enumerate() {
                                if meta_positions.contains(&i)
                                    && let Expr::Identifier(arg_name) = a
                                {
                                    for f in &self.fns {
                                        if !f.is_method && f.base_name == *arg_name {
                                            calls.push(f.c_name.clone());
                                        }
                                    }
                                }
                            }
                            for sig in candidates {
                                calls.push(sig.c_name.clone());
                            }
                        } else if let Some(sig) = self.resolve_constructor_sig(name, args.len()) {
                            calls.push(sig.c_name.clone());
                        } else if !generics.is_empty() {
                            // Monomorphized generic type constructor:
                            // `Box<T>(args)` resolves to `Name__init`.
                            for kind in [
                                BaseType::Struct {
                                    name: name.clone(),
                                    fields: Box::new(std::collections::HashMap::new()),
                                    methods: Box::new(std::collections::HashMap::new()),
                                    generics: generics.clone(),
                                },
                                BaseType::Enum {
                                    name: name.clone(),
                                    underlying_type: None,
                                    variants: Vec::new(),
                                    methods: Box::new(std::collections::HashMap::new()),
                                    generics: generics.clone(),
                                },
                            ] {
                                if let Ok(c_name) = types::c_type(&kind)
                                    && let Some(sig) =
                                        self.resolve_constructor_sig(&c_name, args.len())
                                {
                                    calls.push(sig.c_name.clone());
                                    break;
                                }
                            }
                        }
                    }
                    Expr::NamespaceAccess {
                        namespace,
                        property,
                    } => {
                        if let Expr::Identifier(p) = property.as_ref() {
                            self.mark_variadic_template_modules_ns(namespace, p);
                            // Check if namespace is a type (static method call)
                            // or a namespace (namespace function call).
                            let is_type = self.structs.iter().any(|s| s.name == *namespace)
                                || self
                                    .fns
                                    .iter()
                                    .any(|f| f.impl_target.as_deref() == Some(namespace.as_str()));
                            if is_type {
                                // Static/associated method call: `Type::method`.
                                // `$name` methods are invoked via their
                                // dollar-less spelling (`Type::new`).
                                // Overloads can't be resolved without arg types
                                // at scan time, so all same-named candidates are
                                // speculative — only the overload actually
                                // emitted at a call site gets a body.
                                for f in &self.fns {
                                    if f.impl_target.as_deref() == Some(namespace.as_str())
                                        && (f.base_name == *p || f.base_name == format!("${p}"))
                                    {
                                        self.speculative_scan_calls.push(f.c_name.clone());
                                    }
                                }
                            } else {
                                // Namespace function call: `mod::fn`. Match
                                // the written namespace against collected
                                // prefixes (inner `io::` segment outranks the
                                // `std_io` module root).
                                if let Some(sig) =
                                    self.resolve_qualified_fn_sig(namespace, p, args.len())
                                {
                                    calls.push(sig.c_name.clone());
                                }
                                if let Some(sig) = self.resolve_fn_sig(p, args.len()) {
                                    calls.push(sig.c_name.clone());
                                }
                                for f in &self.fns {
                                    if !f.is_method
                                        && f.base_name == *p
                                        && f.ns.trim_end_matches("__").rsplit("__").next()
                                            == Some(namespace.as_str())
                                    {
                                        calls.push(f.c_name.clone());
                                    }
                                }
                            }
                        }
                    }
                    Expr::PropertyAccess { property, .. } => {
                        // Method call: the receiver type is unknown at scan
                        // time, so every same-named method is a speculative
                        // candidate resolved after the precise fixpoint.
                        for f in &self.fns {
                            if f.base_name == *property && f.is_method {
                                self.speculative_scan_calls.push(f.c_name.clone());
                            }
                        }
                        // UFCS: `obj.prop(args)` may lower to a free function
                        // `prop(obj, ...)`; receiver types are unknown at
                        // scan time so arity-compatible free functions are
                        // speculative candidates too.
                        let ns = self.ns_prefix.clone();
                        let ufcs_names: Vec<String> = self
                            .fn_sig_candidates(property, args.len() + 1, &ns)
                            .into_iter()
                            .map(|sig| sig.c_name.clone())
                            .collect();
                        self.speculative_scan_calls.extend(ufcs_names);
                    }
                    _ => {}
                }
                // The callee itself may contain calls — e.g. the receiver of
                // `a.get_next().is_Some()` is a nested `Expr::Call` inside a
                // `PropertyAccess` callee.
                self.scan_expr_for_calls(callee, calls);
                for a in args {
                    self.scan_expr_for_calls(a, calls);
                }
            }
            Expr::BinaryOp {
                left,
                operator,
                right,
            } => {
                self.scan_expr_for_calls(left, calls);
                self.scan_expr_for_calls(right, calls);
                // Check for struct operator overloading (handle methods).
                let handle = crate::middle_end::semantic::handle_resolver::op_to_handle(operator);
                if !matches!(
                    handle,
                    crate::frontend::parser::ast::HandleMethods::NotFound
                ) {
                    let handle_name = handle.as_str();
                    // Operator receiver types are unknown at scan time, so
                    // every same-named handle method is speculative.
                    for f in &self.fns {
                        if f.base_name == handle_name && f.is_method {
                            self.speculative_scan_calls.push(f.c_name.clone());
                        }
                    }
                }
            }
            Expr::Instantiate { target, args } => {
                let type_name = crate::backend::c::expr::expr_name(target);
                let type_name = type_name.strip_prefix("struct::").unwrap_or(&type_name);
                for sig in self.constructor_sig_candidates(type_name, args.len()) {
                    calls.push(sig.c_name.clone());
                }
                for arg in args {
                    self.scan_expr_for_calls(arg, calls);
                }
            }
            Expr::New {
                target, type_node, ..
            } => {
                // `new T(args)` lowers to a `T__init` constructor call; the
                // scan must record it or reachability drops the body. The
                // lowered C type name resolves generic spellings
                // (`node<T>` -> `__fl_struct_node_int32`).
                if !matches!(type_node, BaseType::Array { .. }) {
                    let args: &[Expr] = match target.as_ref() {
                        Expr::Instantiate { args, .. } | Expr::Call { args, .. } => args,
                        _ => &[],
                    };
                    let mut lookups: Vec<String> = Vec::new();
                    if let Ok(ct) = types::c_type(type_node) {
                        lookups.push(ct);
                    }
                    let inner = match target.as_ref() {
                        Expr::Instantiate { target, .. } => Some(target.as_ref()),
                        Expr::Call { callee, .. } => Some(callee.as_ref()),
                        _ => None,
                    };
                    if let Some(inner) = inner {
                        let name = crate::backend::c::expr::expr_name(inner);
                        if name != "unknown" {
                            lookups
                                .push(name.strip_prefix("struct::").unwrap_or(&name).to_string());
                        }
                    }
                    for lookup in &lookups {
                        let candidates = self.constructor_sig_candidates(lookup, args.len());
                        if !candidates.is_empty() {
                            for sig in candidates {
                                calls.push(sig.c_name.clone());
                            }
                            break;
                        }
                    }
                }
                self.scan_expr_for_calls(target, calls);
            }
            Expr::UnaryOp { operator, operand } => {
                // `&fn_name` takes a function's address (e.g. storing it in
                // a `mutRef<fn(...)>`); the function body must be emitted
                // even though no call site exists.
                if operator == "&"
                    && let Expr::Identifier(name) = operand.as_ref()
                {
                    for f in &self.fns {
                        if !f.is_method && f.base_name == *name {
                            calls.push(f.c_name.clone());
                        }
                    }
                }
                self.scan_expr_for_calls(operand, calls);
            }
            Expr::Cast { expr, .. } => self.scan_expr_for_calls(expr, calls),
            Expr::PropertyAccess { object, .. } => self.scan_expr_for_calls(object, calls),
            Expr::IndexAccess { object, indices } => {
                self.scan_expr_for_calls(object, calls);
                for i in indices {
                    self.scan_expr_for_calls(i, calls);
                }
                // `obj[i]` on non-array types lowers to the `index_access`
                // handle; receiver types are unknown at scan time so all
                // same-named handle methods are speculative candidates.
                for f in &self.fns {
                    if f.base_name == "index_access"
                        && f.is_method
                        && f.params.first().map(|p| p.0.as_str()) == Some("this")
                    {
                        self.speculative_scan_calls.push(f.c_name.clone());
                    }
                }
            }
            Expr::IfExpr {
                condition,
                then_branch,
                else_branch,
            } => {
                self.scan_expr_for_calls(condition, calls);
                self.scan_expr_for_calls(then_branch, calls);
                self.scan_expr_for_calls(else_branch, calls);
            }
            Expr::MacroCall { callee, args } => {
                self.scan_expr_for_calls(callee, calls);
                for a in args {
                    self.scan_expr_for_calls(a, calls);
                }
            }
            Expr::HandleCall {
                object,
                handle_name,
                args,
            } => {
                self.scan_expr_for_calls(object, calls);
                // `obj-.handle(...)` dispatches to the type's `handle`
                // method; the receiver type is unknown at scan time, so
                // every same-named handle method is speculative.
                for f in &self.fns {
                    if f.base_name == *handle_name
                        && f.is_method
                        && f.params.first().map(|p| p.0.as_str()) == Some("this")
                    {
                        self.speculative_scan_calls.push(f.c_name.clone());
                    }
                }
                for a in args {
                    self.scan_expr_for_calls(a, calls);
                }
            }
            Expr::Lambda { body, .. } => self.scan_body_for_calls(body, calls),
            Expr::BlockExpr {
                statements,
                final_expr,
            } => {
                self.scan_body_for_calls(statements, calls);
                if let Some(fe) = final_expr {
                    self.scan_expr_for_calls(fe, calls);
                }
            }
            Expr::InPlaceBlock { body } => self.scan_body_for_calls(body, calls),
            Expr::ObjectLiteral(stmts) => self.scan_body_for_calls(stmts, calls),
            Expr::ArrayLiteral(elems) => {
                for e in elems {
                    self.scan_expr_for_calls(e, calls);
                }
            }
            Expr::ArrayAllocate { size, length, .. } => {
                self.scan_expr_for_calls(size, calls);
                if let Some(length) = length {
                    self.scan_expr_for_calls(length, calls);
                }
            }
            Expr::ForeignBlock { chunks, .. } => {
                for chunk in chunks {
                    match chunk {
                        crate::frontend::parser::ast::ForeignChunk::Interpolation(e) => {
                            self.scan_expr_for_calls(e, calls)
                        }
                        crate::frontend::parser::ast::ForeignChunk::Statements(stmts) => {
                            self.scan_body_for_calls(stmts, calls)
                        }
                        crate::frontend::parser::ast::ForeignChunk::Static(_) => {}
                    }
                }
            }
            Expr::QuestionMark(e)
            | Expr::Spread { operand: e, .. }
            | Expr::PrefixUpdate { right: e, .. }
            | Expr::PostfixUpdate { left: e, .. } => self.scan_expr_for_calls(e, calls),
            Expr::NamespaceAccess { property, .. } => self.scan_expr_for_calls(property, calls),
            _ => {}
        }
    }

    /// Emits a single top-level statement (function body, global var, etc.).
    fn emit_top_stmt(&mut self, stmt: &Stmt) -> Result<(), String> {
        match stmt {
            Stmt::Declaration(decl) => self.emit_top_decl(decl),
            Stmt::Splice(stmts) => {
                for s in stmts {
                    self.emit_top_stmt(s)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Emits a top-level declaration's executable content (fn bodies, globals).
    fn emit_top_decl(&mut self, decl: &Decl) -> Result<(), String> {
        match decl {
            Decl::FnDecl {
                name,
                params,
                return_type,
                body,
                labels,
                handle_block,
                is_prototype,
                generics,
                is_inline,
                visibility,
                ..
            } => {
                if *is_prototype || !generics.is_empty() {
                    return Ok(());
                }
                let c_name = self.resolve_fn_c_name(name, params, None)?;
                // Functions retargeted to the main TU (signatures that
                // reference main-file types) are skipped during a module
                // body pass; their definitions render into
                // `deferred_main_fn_defs` for the main TU instead.
                let defer_to_main = !self.current_module.is_empty()
                    && !self.header_inline_only
                    && self
                        .fns
                        .iter()
                        .any(|f| f.c_name == c_name && f.module.is_empty());
                if defer_to_main {
                    let saved_output = std::mem::take(&mut self.output);
                    let result = self.emit_fn_definition(
                        &c_name,
                        return_type,
                        params,
                        body,
                        labels,
                        handle_block,
                        None,
                        *is_inline,
                        false,
                        *visibility != Visibility::Public && name != "main",
                    );
                    let text = std::mem::replace(&mut self.output, saved_output);
                    result?;
                    self.deferred_main_fn_defs.push(text);
                    return Ok(());
                }
                self.emit_fn_definition(
                    &c_name,
                    return_type,
                    params,
                    body,
                    labels,
                    handle_block,
                    None,
                    *is_inline,
                    false,
                    *visibility != Visibility::Public && name != "main",
                )?;
                Ok(())
            }
            Decl::NamespaceDecl { name, decls, .. } => {
                let saved = self.ns_prefix.clone();
                self.ns_prefix = format!("{}{}__", saved, name);
                for d in decls {
                    self.emit_top_decl(d)?;
                }
                self.ns_prefix = saved;
                Ok(())
            }
            Decl::ImplDecl {
                target,
                target_generics,
                methods,
                handle_block,
                static_block,
                ..
            } => {
                // Skip impl blocks for unsupported types (enums, blueprints
                // with generics) and generic impl blocks (not implemented
                // yet, needs monomorphization). Primitive impls are kept —
                // `impl char`/`impl int32` methods emit as `prim__method`
                // with a by-value `this`.
                if self.unsupported_types.contains(target) || !target_generics.is_empty() {
                    return Ok(());
                }
                self.emit_methods(target, methods)?;
                self.emit_methods(target, handle_block)?;
                self.emit_methods(target, static_block)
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
                // Emit method bodies declared inside the struct's
                // visibility/handle blocks as `Name__method` definitions.
                self.emit_methods(name, public_block)?;
                self.emit_methods(name, private_block)?;
                self.emit_methods(name, protected_block)?;
                self.emit_methods(name, handle_block)?;
                self.emit_methods(name, static_block)
            }
            Decl::VarDecl {
                type_node,
                name,
                value,
                ..
            } => {
                // Global variable with initializer.
                let ct = types::c_type(type_node)?;
                let val = self.expr_to_string(value)?;
                self.emit_line(&format!("{} {} = {};", ct, name, val));
                Ok(())
            }
            Decl::BlockDecl {
                name,
                return_type,
                statements,
                ..
            } => self.register_block_fn(name, return_type.as_ref(), statements),
            Decl::DefineDecl {
                name,
                type_alias,
                value,
                ..
            } => {
                // `define NAME = expr;` lowers to a C preprocessor macro so
                // references stay valid without comptime substitution;
                // `define NAME = type;` lowers to a typedef.
                if let Some(t) = type_alias {
                    let ct = types::c_type(t)?;
                    self.emit_line(&format!("typedef {} {};", ct, name));
                } else if let Some(expr) = value {
                    let val = self.expr_to_string(expr)?;
                    self.emit_line(&format!("#define {} ({})", name, val));
                }
                Ok(())
            }
            Decl::FnAliasDecl { .. }
            | Decl::Import { .. }
            | Decl::ExternFnDecl { .. }
            | Decl::ExternBlockDecl { .. } => Ok(()),

            // Compile-time constructs and type declarations have no executable
            // bodies; skip them silently.
            Decl::CompileDecl { .. }
            | Decl::MacroDecl { .. }
            | Decl::BlueprintDecl { .. }
            | Decl::EnumDecl { .. } => Ok(()),
            // All other declaration kinds are outside the C99 subset; emit a
            // clean error naming the unsupported feature.
            _ => Err(format!(
                "not supported by C99 backend yet: declaration {:?}",
                decl
            )),
        }
    }

    /// Emits method bodies (`impl` methods and struct `handle` operator
    /// methods) as `Target__method` definitions.
    fn emit_methods(&mut self, target: &str, methods: &[Decl]) -> Result<(), String> {
        let saved = self.impl_target.clone();
        self.impl_target = Some(target.to_string());
        let result = (|| {
            for m in methods {
                if let Decl::FnDecl {
                    name,
                    params,
                    return_type,
                    body,
                    is_prototype,
                    generics,
                    is_inline,
                    ..
                } = m
                {
                    if *is_prototype || !generics.is_empty() {
                        continue;
                    }
                    let c_name = self
                        .resolve_method_c_name_exact(name, params, target)
                        .or_else(|| self.resolve_fn_c_name(name, params, Some(target)).ok())
                        .ok_or_else(|| format!("unresolved method `{}` on `{}`", name, target))?;
                    let is_inline = *is_inline;
                    self.emit_fn_definition(
                        &c_name,
                        return_type,
                        params,
                        body,
                        &[],
                        &[],
                        Some(target),
                        is_inline,
                        m.is_instance_method(),
                        false,
                    )?;
                }
            }
            Ok(())
        })();
        self.impl_target = saved;
        result
    }

    fn emit_fn_state_machine(
        &mut self,
        labels: &[Decl],
        handles: &[Decl],
        return_type: &BaseType,
    ) -> Result<(), String> {
        let ret = types::c_type(return_type)?;
        let states: HashMap<String, usize> = labels
            .iter()
            .enumerate()
            .filter_map(|(index, decl)| match decl {
                Decl::LabelDecl { name, .. } => {
                    Some((name.trim_start_matches('@').to_string(), index + 1))
                }
                _ => None,
            })
            .collect();
        let leave_body = handles.iter().find_map(|decl| match decl {
            Decl::FnDecl { name, body, .. } if name == "leave" => Some(body.clone()),
            _ => None,
        });
        let error_handler = handles.iter().find_map(|decl| match decl {
            Decl::FnDecl {
                name, params, body, ..
            } if name == "error" => Some((params.first().cloned(), body.clone())),
            _ => None,
        });
        self.fn_label_leave_body = leave_body.clone();
        for decl in labels {
            if let Decl::LabelDecl {
                name,
                max_runs: Some(_),
                ..
            } = decl
            {
                self.emit_line(&format!(
                    "volatile size_t __run_count_{} = 0;",
                    name.trim_start_matches('@')
                ));
            }
        }
        self.emit_line("size_t __target_state = 1;");
        self.emit_line("for (;;) {");
        self.indent_level_inc();
        self.emit_line("int __label_exc_idx = __fast_exc_push();");
        self.emit_line("if (__label_exc_idx < 0) {");
        self.indent_level_inc();
        self.emit_line("__fast_exc_uncaught(\"labelLimitError\", NULL);");
        if ret == "void" {
            self.emit_line("return;");
        } else {
            self.emit_line(&format!("return ({}){{0}};", ret));
        }
        self.indent_level_dec();
        self.emit_line("}");
        self.emit_line("if (setjmp(__fast_exc_bufs[__label_exc_idx]) == 0) {");
        self.indent_level_inc();
        self.try_depth += 1;
        self.emit_line("switch (__target_state) {");
        self.indent_level_inc();
        for (index, decl) in labels.iter().enumerate() {
            let Decl::LabelDecl {
                name,
                max_runs,
                body,
            } = decl
            else {
                continue;
            };
            let clean = name.trim_start_matches('@');
            self.emit_line(&format!("case {}: {{", index + 1));
            self.indent_level_inc();
            self.fn_label_states = Some(states.clone());
            self.fn_label_next = Some(if index + 1 < labels.len() {
                index + 2
            } else {
                0
            });
            if let Some(limit) = max_runs {
                let value = self.visit_expr(limit)?;
                self.emit_line(&format!("if (++__run_count_{} > {}) {{", clean, value));
                self.indent_level_inc();
                let escaped = clean.replace('\\', "\\\\").replace('"', "\\\"");
                self.emit_line(&format!(
                    "__fast_label_limit_errors[__label_exc_idx].labelname = \"{}\";",
                    escaped
                ));
                self.emit_line(&format!(
                    "__fast_label_limit_errors[__label_exc_idx].limit = (int32_t)({});",
                    value
                ));
                self.emit_line(&format!(
                    "__fast_label_limit_errors[__label_exc_idx].count = (int32_t)__run_count_{};",
                    clean
                ));
                self.emit_line("__fast_exc_vals[__label_exc_idx] = (void*)&__fast_label_limit_errors[__label_exc_idx];");
                self.emit_line("__fast_exc_types[__label_exc_idx] = \"labelLimitError\";");
                self.emit_line("longjmp(__fast_exc_bufs[__label_exc_idx], 1);");
                self.indent_level_dec();
                self.emit_line("}");
            }
            for statement in body {
                self.visit_stmt(statement)?;
            }
            if let Some(leave_body) = &leave_body {
                for statement in leave_body {
                    self.visit_stmt(statement)?;
                }
            }
            self.emit_try_pops();
            if ret == "void" {
                self.emit_line("return;");
            } else {
                self.emit_line(&format!("return ({}){{0}};", ret));
            }
            self.indent_level_dec();
            self.emit_line("}");
        }
        self.emit_line("default: break;");
        self.indent_level_dec();
        self.emit_line("}");
        self.try_depth -= 1;
        self.emit_line("__fast_exc_pop();");
        if ret == "void" {
            self.emit_line("return;");
        } else {
            self.emit_line(&format!("return ({}){{0}};", ret));
        }
        self.indent_level_dec();
        self.emit_line("} else {");
        self.indent_level_inc();
        self.emit_line("__fast_exc_pop();");
        if let Some((param, handler_body)) = error_handler {
            if let Some(param) = param {
                self.emit_line(&format!(
                    "__fast_label_limit_error {} = __fast_label_limit_errors[__label_exc_idx];",
                    param.name
                ));
                let fields = HashMap::from([
                    (
                        "labelname".to_string(),
                        BaseType::Array {
                            base_type: Box::new(BaseType::Char),
                            size: Box::new(None),
                        },
                    ),
                    ("limit".to_string(), BaseType::Int(Size::S32)),
                    ("count".to_string(), BaseType::Int(Size::S32)),
                ]);
                self.var_types.insert(
                    param.name,
                    BaseType::Struct {
                        name: "labelLimitError".to_string(),
                        fields: Box::new(fields),
                        methods: Box::default(),
                        generics: Vec::new(),
                    },
                );
            }
            self.fn_label_states = Some(states);
            self.fn_label_next = None;
            for statement in &handler_body {
                self.visit_stmt(statement)?;
            }
            if ret == "void" {
                self.emit_line("return;");
            } else {
                self.emit_line(&format!("return ({}){{0}};", ret));
            }
        } else {
            self.emit_line("__fast_exc_uncaught(__fast_exc_types[__label_exc_idx], __fast_exc_vals[__label_exc_idx]);");
            if ret == "void" {
                self.emit_line("return;");
            } else {
                self.emit_line(&format!("return ({}){{0}};", ret));
            }
        }
        self.indent_level_dec();
        self.emit_line("}");
        self.indent_level_dec();
        self.emit_line("}");
        self.fn_label_states = None;
        self.fn_label_next = None;
        self.fn_label_leave_body = None;
        Ok(())
    }

    /// Emits a full function definition.
    #[allow(clippy::too_many_arguments)]
    fn emit_fn_definition(
        &mut self,
        c_name: &str,
        return_type: &BaseType,
        params: &[Param],
        body: &[Stmt],
        labels: &[Decl],
        handle_block: &[Decl],
        impl_target: Option<&str>,
        is_inline: bool,
        is_instance: bool,
        is_static: bool,
    ) -> Result<(), String> {
        // Speculative candidates (marked only through imprecise method-name
        // matching) may be dead for every concrete receiver type in the
        // program, so their bodies are withheld from the normal emission
        // passes. `emit_called_speculative_bodies` emits the ones that were
        // actually called once all call sites are known.
        if self.speculative_fns.contains(c_name) {
            return Ok(());
        }
        self.emit_fn_definition_inner(
            c_name,
            return_type,
            params,
            body,
            FnDefContext {
                labels,
                handle_block,
                impl_target,
                is_inline,
                is_instance,
                is_static,
            },
        )
    }

    fn emit_fn_definition_inner(
        &mut self,
        c_name: &str,
        return_type: &BaseType,
        params: &[Param],
        body: &[Stmt],
        ctx: FnDefContext<'_>,
    ) -> Result<(), String> {
        // FastLang's inline hint does not change C99 linkage or qualifiers.
        let _ = ctx.is_inline;
        let FnDefContext {
            labels,
            handle_block,
            impl_target,
            is_instance,
            is_static,
            ..
        } = ctx;
        // Skip functions that are not actually called (dead code elimination).
        if !self.needed_fns.contains(c_name) {
            return Ok(());
        }
        // Keep definitions in translation units; headers contain declarations only.
        if self.header_inline_only {
            return Ok(());
        }
        let ret =
            types::c_type(return_type).map_err(|e| format!("{} (in function `{}`)", e, c_name))?;
        // C99 requires `main` to return `int`; a `-> void` main is promoted
        // and bare `return;` statements become `return 0;`.
        let promote_main = c_name == "main" && ret == "void";
        let ret = if promote_main { "int".to_string() } else { ret };
        let mut param_strs: Vec<String> = Vec::new();
        let mut param_names: Vec<String> = Vec::new();
        let mut voidable_params: Vec<String> = Vec::new();
        // Prepend `this` for instance methods.
        if let Some(target) = impl_target
            && is_instance
        {
            // `impl array<T>` targets lower `this` to the element pointer
            // itself (`T*`), since FastLang arrays are length-headered
            // pointers rather than a struct wrapper.
            if let Some(elem) = crate::middle_end::monomorphize::array_impl_elem(target) {
                let elem_ct = types::c_type(&elem)
                    .map_err(|e| format!("{} (in function `{}`)", e, c_name))?;
                param_strs.push(format!("{}* this", elem_ct));
            } else if crate::backend::c::decl::is_primitive_type_name(target) {
                // Primitive impls (`impl char`, `impl int32`, `impl str`)
                // receive `this` by value — `char this`, `const char* this`.
                let this_ct = types::c_type(&BaseType::from_str(target))
                    .map_err(|e| format!("{} (in function `{}`)", e, c_name))?;
                param_strs.push(format!("{} this", this_ct));
            } else {
                param_strs.push(format!("{}* this", target));
            }
            param_names.push("this".to_string());
        }
        for p in params {
            let param_type = self.inferred_parameter_type(p);
            let registered_type = if p.is_variadic {
                BaseType::Array {
                    base_type: Box::new(param_type.clone()),
                    size: Box::new(None),
                }
            } else {
                param_type.clone()
            };
            let ct = types::c_type(&registered_type)
                .map_err(|e| format!("{} (in function `{}`, param `{}`)", e, c_name, p.name))?;
            let pname = if p.name.is_empty() {
                format!("arg{}", param_strs.len())
            } else {
                p.name.clone()
            };
            // Function-typed parameters (`ref<Fn<...>>`, `lambda<...>`)
            // need `ret (*name)(params)` declarator syntax.
            let param_decl = if let Some((fp, fr)) = types::fn_signature(&registered_type) {
                types::fn_ptr_decl(&pname, &fp, &fr)
                    .map_err(|e| format!("{} (in function `{}`, param `{}`)", e, c_name, p.name))?
            } else {
                format!("{} {}", ct, pname)
            };
            param_strs.push(param_decl);
            param_names.push(pname.clone());
            if !p.is_variadic {
                voidable_params.push(pname.clone());
            }
            self.var_types.insert(pname.clone(), registered_type);
            if p.is_variadic {
                let length_name = format!("__fl_len_{}", pname);
                param_strs.push(format!("size_t {}", length_name));
                param_names.push(length_name.clone());
                self.variadic_lengths.insert(pname, length_name);
            }
        }
        let param_str = if param_strs.is_empty() {
            "void".to_string()
        } else {
            param_strs.join(", ")
        };
        let linkage = if is_static { "static " } else { "" };
        self.emit_line(&format!("{}{} {}({}) {{", linkage, ret, c_name, param_str));
        self.indent_level_inc();
        if impl_target.is_some() && is_instance && !self.method_uses_this(body) {
            self.emit_line("(void)this;");
        }
        for param in params.iter().filter(|param| param.is_variadic) {
            self.emit_line(&format!("(void){};", param.name));
            self.emit_line(&format!("(void)__fl_len_{};", param.name));
        }
        // `(void)p;` keeps `-Wunused-parameter` quiet for params the body
        // never reads; it is a no-op for used ones.
        for pname in &voidable_params {
            self.emit_line(&format!("(void){};", pname));
        }
        // Apply declared field defaults (`field = expr`) before the `init`
        // body runs, mirroring C++ member-initializer semantics: `this`
        // arrives zeroed (`{0}` or `__fl_malloc`), so defaults must be
        // materialized explicitly — including length-headered array fields.
        if is_instance
            && let Some(target) = impl_target
            && c_name.contains("__init")
            && let Some(defaults) = self.field_defaults.get(target).cloned()
        {
            for (fname, fty, fexpr) in defaults {
                let code = self.visit_expr_with_expected_type(&fexpr, Some(&fty))?;
                self.emit_line(&format!("this->{} = {};", fname, code));
                self.var_types.insert(fname.clone(), fty);
            }
        }
        // Register param types for println inference.
        for p in params {
            let param_type = self.inferred_parameter_type(p);
            let registered_type = if p.is_variadic {
                BaseType::Array {
                    base_type: Box::new(param_type),
                    size: Box::new(None),
                }
            } else {
                param_type
            };
            self.var_types.insert(p.name.clone(), registered_type);
        }
        let saved_ret = self.current_return_type.replace(return_type.clone());
        let saved_fn = std::mem::replace(&mut self.current_fn_name, c_name.to_string());
        let saved_promote = std::mem::replace(&mut self.promote_void_main, promote_main);
        if labels.is_empty() {
            // `dropped_local_vars` is per-function state: `del` marks a
            // name consumed so scope exit skips its `drop` handle.
            self.dropped_local_vars.clear();
            self.visit_scoped_stmts(body)?;
            // Non-void functions whose body can fall through (e.g. a `match`
            // without a default arm) still need a return for C99.
            if ret != "void" && !matches!(body.last(), Some(Stmt::ReturnStmt(_))) {
                let zero = match return_type {
                    BaseType::Tuple(_)
                    | BaseType::Struct { .. }
                    | BaseType::Enum { .. }
                    | BaseType::Blueprint { .. }
                    | BaseType::Block { .. } => format!("(({}){{0}})", ret),
                    _ => format!("(({})0)", ret),
                };
                self.emit_line(&format!("return {};", zero));
            }
        } else {
            self.emit_fn_state_machine(labels, handle_block, return_type)?;
        }
        self.current_fn_name = saved_fn;
        self.current_return_type = saved_ret;
        self.promote_void_main = saved_promote;
        self.indent_level_dec();
        self.emit_line("}");
        self.emit_line("");
        self.emitted_body_fns.insert(c_name.to_string());
        Ok(())
    }

    /// Resolves the mangled C name for a function being defined.
    fn resolve_fn_c_name(
        &self,
        name: &str,
        params: &[Param],
        impl_target: Option<&str>,
    ) -> Result<String, String> {
        let ns = self.ns_prefix.clone();
        let candidates: Vec<&FnSig> = self
            .fns
            .iter()
            .filter(|f| {
                f.base_name == name && f.ns == ns && f.impl_target.as_deref() == impl_target
            })
            .collect();
        if candidates.is_empty() {
            return Err(format!(
                "not supported by C99 backend yet: unresolved function `{}`",
                name
            ));
        }
        if candidates.len() == 1 {
            return Ok(candidates[0].c_name.clone());
        }
        // Overloads: match by FastLang param count (instance methods carry an
        // extra leading `this` in the collected signature).
        let want = params.len();
        let by_count: Vec<&&FnSig> = candidates
            .iter()
            .filter(|f| {
                let n = if f.is_method && f.params.first().map(|p| p.0.as_str()) == Some("this") {
                    f.params.len().saturating_sub(1)
                } else {
                    f.params.len()
                };
                n == want
            })
            .collect();
        if by_count.len() == 1 {
            return Ok(by_count[0].c_name.clone());
        }
        // Same-arity overloads: disambiguate by declared parameter types so
        // each body is emitted under the c_name its call sites resolved to.
        let mut best: Option<(&&FnSig, i32)> = None;
        for f in &by_count {
            let offset =
                usize::from(f.is_method && f.params.first().map(|p| p.0.as_str()) == Some("this"));
            let mut score = 0i32;
            for (i, p) in params.iter().enumerate() {
                if let Some((_, param_ty)) = f.params.get(offset + i) {
                    score += Self::param_arg_match_score(param_ty, &p.type_node);
                }
            }
            if best.is_none_or(|(_, s)| score > s) {
                best = Some((f, score));
            }
        }
        if let Some((f, _)) = best {
            return Ok(f.c_name.clone());
        }
        Ok(candidates[0].c_name.clone())
    }

    /// Resolves the exact `FnSig` c_name for a method declaration. Unlike
    /// `resolve_fn_c_name` (arity-only, first-match on ties), this matches
    /// the full parameter type list so same-arity overloads such as
    /// `init(err: Error)` / `init(msg: char[])` / `init(code: int32)` map to
    /// their uniquely assigned `Name__init__N` symbols.
    fn resolve_method_c_name_exact(
        &self,
        name: &str,
        params: &[Param],
        impl_target: &str,
    ) -> Option<String> {
        let ns = self.ns_prefix.clone();
        let mut expected: Vec<BaseType> = Vec::with_capacity(params.len());
        for p in params {
            let pt = self.inferred_parameter_type(p);
            expected.push(if p.is_variadic {
                BaseType::Array {
                    base_type: Box::new(pt),
                    size: Box::new(None),
                }
            } else {
                pt
            });
        }
        let mut found: Option<&FnSig> = None;
        for f in &self.fns {
            if f.base_name != name
                || f.ns != ns
                || f.impl_target.as_deref() != Some(impl_target)
                || !f.is_method
            {
                continue;
            }
            let sig_types: Vec<&BaseType> = f
                .params
                .iter()
                .filter(|(pname, _)| pname != "this")
                .map(|(_, ty)| ty)
                .collect();
            if sig_types.len() != expected.len() {
                continue;
            }
            let mut matches = true;
            for (sig_ty, exp_ty) in sig_types.iter().zip(expected.iter()) {
                let same = match (types::c_type(sig_ty), types::c_type(exp_ty)) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => *sig_ty == exp_ty,
                };
                if !same {
                    matches = false;
                    break;
                }
            }
            if matches {
                if found.is_some() {
                    return None;
                }
                found = Some(f);
            }
        }
        found.map(|f| f.c_name.clone())
    }

    /// Scans a method body for any use of `this`.
    pub fn method_uses_this(&self, body: &[Stmt]) -> bool {
        body.iter().any(stmt_uses_this)
    }

    // ---- emit helpers ----
    pub fn emit_line(&mut self, s: &str) {
        for _ in 0..self.indent {
            self.output.push_str("    ");
        }
        self.output.push_str(s);
        self.output.push('\n');
    }

    pub fn indent_level_inc(&mut self) {
        self.indent += 1;
    }

    pub fn indent_level_dec(&mut self) {
        self.indent = self.indent.saturating_sub(1);
    }

    /// Converts an expression to a C expression string.
    pub fn expr_to_string(&mut self, expr: &Expr) -> Result<String, String> {
        self.visit_expr(expr)
    }

    /// Returns an error message with the current function context.
    pub fn unsupported_with_context(&self, feature: &str) -> String {
        if self.current_fn_name.is_empty() {
            format!("not supported by C99 backend yet: {}", feature)
        } else {
            format!(
                "not supported by C99 backend yet: {} (in function `{}`)",
                feature, self.current_fn_name
            )
        }
    }
}

/// Returns true if any statement in the slice uses `this`.
fn stmt_uses_this(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::ExpressionStmt(e) | Stmt::CallStmt(e) | Stmt::ReturnStmt(Some(e)) => {
            expr_uses_this(e)
        }
        Stmt::ReturnStmt(None) => false,
        Stmt::Declaration(Decl::VarDecl { value, .. }) => expr_uses_this(value),
        Stmt::Block(stmts) | Stmt::ThisBlock(stmts) | Stmt::Splice(stmts) => {
            stmts.iter().any(stmt_uses_this)
        }
        Stmt::IfStmt {
            condition,
            then_block,
            else_block,
        } => {
            expr_uses_this(condition)
                || then_block.iter().any(stmt_uses_this)
                || else_block
                    .as_ref()
                    .map(|b| b.iter().any(stmt_uses_this))
                    .unwrap_or(false)
        }
        Stmt::WhileStmt {
            condition, body, ..
        } => expr_uses_this(condition) || either_block_uses_this(body),
        Stmt::ForStmt {
            init,
            condition,
            increment,
            body,
        } => {
            init.as_deref().is_some_and(stmt_uses_this)
                || condition.as_ref().is_some_and(expr_uses_this)
                || increment.as_deref().is_some_and(stmt_uses_this)
                || either_block_uses_this(body)
        }
        Stmt::ReassignStmt { target, value, .. } => expr_uses_this(target) || expr_uses_this(value),
        _ => false,
    }
}

fn either_block_uses_this(block: &EitherBlock) -> bool {
    match block {
        EitherBlock::Inline(stmts) => stmts.iter().any(stmt_uses_this),
        EitherBlock::External(_) => false,
    }
}

fn expr_uses_this(expr: &Expr) -> bool {
    match expr {
        Expr::This => true,
        Expr::PropertyAccess { object, .. } => expr_uses_this(object),
        Expr::Call { callee, args, .. } => {
            expr_uses_this(callee) || args.iter().any(expr_uses_this)
        }
        Expr::MacroCall { callee, args } => {
            expr_uses_this(callee) || args.iter().any(expr_uses_this)
        }
        Expr::Instantiate { target, args } => {
            expr_uses_this(target) || args.iter().any(expr_uses_this)
        }
        Expr::ObjectLiteral(stmts) => stmts.iter().any(stmt_uses_this),
        Expr::Spread { operand, .. } => expr_uses_this(operand),
        Expr::BinaryOp { left, right, .. } => expr_uses_this(left) || expr_uses_this(right),
        Expr::UnaryOp { operand, .. } => expr_uses_this(operand),
        Expr::Cast { expr, .. } => expr_uses_this(expr),
        Expr::IndexAccess { object, indices } => {
            expr_uses_this(object) || indices.iter().any(expr_uses_this)
        }
        _ => false,
    }
}

/// Returns true when `name` collides with a C keyword or standard type name,
/// making it invalid as a user-defined struct tag.
fn is_c_keyword(name: &str) -> bool {
    matches!(
        name,
        "auto"
            | "break"
            | "case"
            | "char"
            | "const"
            | "continue"
            | "default"
            | "do"
            | "double"
            | "else"
            | "enum"
            | "extern"
            | "float"
            | "for"
            | "goto"
            | "if"
            | "inline"
            | "int"
            | "long"
            | "register"
            | "restrict"
            | "return"
            | "short"
            | "signed"
            | "sizeof"
            | "static"
            | "struct"
            | "switch"
            | "typedef"
            | "union"
            | "unsigned"
            | "void"
            | "volatile"
            | "while"
            | "bool"
            | "true"
            | "false"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "size_t"
            | "intptr_t"
            | "uintptr_t"
    )
}

impl Default for C99Generator {
    fn default() -> Self {
        Self::new()
    }
}

/// Folds `if (@compile::backend() == Backend::X)` / `@compile::system()`
/// conditionals for the C99 backend inside generic variadic template bodies.
/// The interpreter cannot evaluate these per-instantiation, so the backend
/// resolves them when materializing a concrete instance.
pub(crate) fn fold_backend_conditionals(stmts: &[Stmt]) -> Vec<Stmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        match stmt {
            Stmt::IfStmt {
                condition,
                then_block,
                else_block,
            } => match eval_backend_condition(condition) {
                Some(true) => out.extend(fold_backend_conditionals(then_block)),
                Some(false) => {
                    if let Some(else_stmts) = else_block {
                        out.extend(fold_backend_conditionals(else_stmts));
                    }
                }
                None => out.push(Stmt::IfStmt {
                    condition: condition.clone(),
                    then_block: fold_backend_conditionals(then_block),
                    else_block: else_block.as_ref().map(|b| fold_backend_conditionals(b)),
                }),
            },
            Stmt::Splice(inner) => out.push(Stmt::Splice(fold_backend_conditionals(inner))),
            Stmt::Block(inner) => out.push(Stmt::Block(fold_backend_conditionals(inner))),
            Stmt::ThisBlock(inner) => out.push(Stmt::ThisBlock(fold_backend_conditionals(inner))),
            Stmt::CompileValidation { body, args } => out.push(Stmt::CompileValidation {
                body: fold_backend_conditionals(body),
                args: args.clone(),
            }),
            Stmt::CaseStmt { option, set, body } => out.push(Stmt::CaseStmt {
                option: option.clone(),
                set: set.clone(),
                body: fold_backend_conditionals(body),
            }),
            Stmt::SwitchStmt {
                name,
                condition,
                cases,
            } => out.push(Stmt::SwitchStmt {
                name: name.clone(),
                condition: condition.clone(),
                cases: fold_backend_conditionals(cases),
            }),
            Stmt::ForIn {
                item_decl,
                iterable,
                body,
            } => out.push(Stmt::ForIn {
                item_decl: item_decl.clone(),
                iterable: iterable.clone(),
                body: fold_backend_conditionals(body),
            }),
            Stmt::TryCatchStmt { try_block, catches } => out.push(Stmt::TryCatchStmt {
                try_block: fold_backend_conditionals(try_block),
                catches: catches
                    .iter()
                    .map(|c| CatchClause {
                        param: c.param.clone(),
                        param_type: c.param_type.clone(),
                        body: fold_backend_conditionals(&c.body),
                    })
                    .collect(),
            }),
            Stmt::LoopStmt { count, body } => out.push(Stmt::LoopStmt {
                count: count.clone(),
                body: fold_either_block(body),
            }),
            Stmt::WhileStmt { condition, body } => out.push(Stmt::WhileStmt {
                condition: condition.clone(),
                body: fold_either_block(body),
            }),
            Stmt::DoWhileStmt { body, condition } => out.push(Stmt::DoWhileStmt {
                body: fold_either_block(body),
                condition: condition.clone(),
            }),
            Stmt::ForStmt {
                init,
                condition,
                increment,
                body,
            } => out.push(Stmt::ForStmt {
                init: init.clone(),
                condition: condition.clone(),
                increment: increment.clone(),
                body: fold_either_block(body),
            }),
            Stmt::Declaration(decl) => out.push(Stmt::Declaration(fold_backend_decls_one(decl))),
            other => out.push(other.clone()),
        }
    }
    out
}

fn fold_either_block(block: &EitherBlock) -> EitherBlock {
    match block {
        EitherBlock::Inline(stmts) => EitherBlock::Inline(fold_backend_conditionals(stmts)),
        EitherBlock::External(expr) => EitherBlock::External(expr.clone()),
    }
}

fn fold_backend_decls_one(decl: &Decl) -> Decl {
    match decl {
        Decl::FnDecl { .. } => {
            let mut d = decl.clone();
            if let Decl::FnDecl {
                body: b,
                labels: l,
                handle_block: h,
                ..
            } = &mut d
            {
                *b = fold_backend_conditionals(b);
                *l = fold_backend_conditionals_in_decls(l);
                *h = fold_backend_conditionals_in_decls(h);
            }
            d
        }
        Decl::BlockDecl { .. } => {
            let mut d = decl.clone();
            if let Decl::BlockDecl { statements: s, .. } = &mut d {
                *s = fold_backend_conditionals(s);
            }
            d
        }
        other => other.clone(),
    }
}

pub(crate) fn fold_backend_conditionals_in_decls(decls: &[Decl]) -> Vec<Decl> {
    decls.iter().map(fold_backend_decls_one).collect()
}

/// Evaluates a condition that only involves `@compile::backend()` /
/// `@compile::system()` comparisons. Returns `None` when the condition is not
/// a compile-time backend/system predicate.
fn eval_backend_condition(expr: &Expr) -> Option<bool> {
    match expr {
        Expr::LiteralBool(b) => Some(*b),
        Expr::UnaryOp { operator, operand } if operator == "!" => {
            eval_backend_condition(operand).map(|b| !b)
        }
        Expr::BinaryOp {
            operator,
            left,
            right,
            ..
        } if operator == "==" || operator == "!=" => {
            let l = eval_backend_variant(left);
            let r = eval_backend_variant(right);
            let equal = match (l, r) {
                (Some((lk, lv)), Some((rk, rv))) => lk == rk && lv == rv,
                (Some(_), None) | (None, Some(_)) => return None,
                (None, None) => return None,
            };
            Some(if operator == "==" { equal } else { !equal })
        }
        _ => None,
    }
}

/// Resolves an expression to a `(kind, variant)` pair for `Backend::X` /
/// `System::Y` paths and the `@compile::backend()` / `@compile::system()`
/// intrinsics (which are constants for this backend).
fn eval_backend_variant(expr: &Expr) -> Option<(String, String)> {
    if let Expr::Call { callee, .. } = expr
        && let Expr::NamespaceAccess {
            namespace,
            property,
        } = callee.as_ref()
        && namespace == "@compile"
        && let Expr::Identifier(prop) = property.as_ref()
    {
        return match prop.as_str() {
            "backend" => Some(("Backend".to_string(), "C99".to_string())),
            "system" => Some((
                "System".to_string(),
                if cfg!(target_os = "windows") {
                    "Windows"
                } else if cfg!(target_os = "macos") {
                    "MacOS"
                } else {
                    "Linux"
                }
                .to_string(),
            )),
            _ => None,
        };
    }
    // Collect the dotted path segments of a (possibly nested) namespace
    // access, e.g. `types::Backend::Cpp` -> [types, Backend, Cpp].
    fn path_segments(expr: &Expr) -> Option<Vec<String>> {
        match expr {
            Expr::Identifier(name) => Some(vec![name.clone()]),
            Expr::NamespaceAccess {
                namespace,
                property,
            } => {
                let mut segs: Vec<String> = namespace.split("::").map(str::to_string).collect();
                segs.extend(path_segments(property)?);
                Some(segs)
            }
            _ => None,
        }
    }
    let segs = path_segments(expr)?;
    if segs.len() >= 2 {
        let kind = segs[segs.len() - 2].as_str();
        if kind == "Backend" || kind == "System" {
            return Some((kind.to_string(), segs[segs.len() - 1].clone()));
        }
    }
    None
}

/// Recursively scans statements for `yield`, used to reject executable
/// blocks that would need coroutine state machines (unsupported in C99).
fn stmts_contain_yield(stmts: &[Stmt]) -> bool {
    fn decls_have_yield(decls: &[Decl]) -> bool {
        decls.iter().any(|d| match d {
            Decl::FnDecl {
                body,
                labels,
                handle_block,
                ..
            } => {
                stmts_contain_yield(body)
                    || decls_have_yield(labels)
                    || decls_have_yield(handle_block)
            }
            Decl::BlockDecl { statements, .. } => stmts_contain_yield(statements),
            Decl::ImplDecl {
                methods,
                handle_block,
                static_block,
                ..
            } => {
                decls_have_yield(methods)
                    || decls_have_yield(handle_block)
                    || decls_have_yield(static_block)
            }
            Decl::StructDecl {
                public_block,
                private_block,
                protected_block,
                handle_block,
                static_block,
                ..
            } => {
                decls_have_yield(public_block)
                    || decls_have_yield(private_block)
                    || decls_have_yield(protected_block)
                    || decls_have_yield(handle_block)
                    || decls_have_yield(static_block)
            }
            Decl::NamespaceDecl { decls, .. } => decls_have_yield(decls),
            _ => false,
        })
    }
    fn either_have_yield(block: &EitherBlock) -> bool {
        match block {
            EitherBlock::Inline(stmts) => stmts_contain_yield(stmts),
            EitherBlock::External(_) => false,
        }
    }
    stmts.iter().any(|s| match s {
        Stmt::YieldStmt(_) => true,
        Stmt::Splice(inner) | Stmt::Block(inner) | Stmt::ThisBlock(inner) => {
            stmts_contain_yield(inner)
        }
        Stmt::Declaration(decl) => decls_have_yield(std::slice::from_ref(decl)),
        Stmt::CompileValidation { body, .. } => stmts_contain_yield(body),
        Stmt::CaseStmt { body, .. } => stmts_contain_yield(body),
        Stmt::SwitchStmt { cases, .. } => stmts_contain_yield(cases),
        Stmt::ForIn {
            item_decl, body, ..
        } => {
            stmts_contain_yield(std::slice::from_ref(item_decl.as_ref()))
                || stmts_contain_yield(body)
        }
        Stmt::TryCatchStmt { try_block, catches } => {
            stmts_contain_yield(try_block) || catches.iter().any(|c| stmts_contain_yield(&c.body))
        }
        Stmt::IfStmt {
            then_block,
            else_block,
            ..
        } => {
            stmts_contain_yield(then_block)
                || else_block.as_ref().is_some_and(|b| stmts_contain_yield(b))
        }
        Stmt::LoopStmt { body, .. }
        | Stmt::WhileStmt { body, .. }
        | Stmt::DoWhileStmt { body, .. }
        | Stmt::ForInStmt { body, .. } => either_have_yield(body),
        Stmt::ForStmt {
            init,
            increment,
            body,
            ..
        } => {
            init.as_deref()
                .is_some_and(|s| stmts_contain_yield(std::slice::from_ref(s)))
                || increment
                    .as_deref()
                    .is_some_and(|s| stmts_contain_yield(std::slice::from_ref(s)))
                || either_have_yield(body)
        }
        _ => false,
    })
}
