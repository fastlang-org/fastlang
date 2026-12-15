# FastLang Status Ledger (Update at the End of Every Unit)

## Last Verified

- `Final consolidation verification` (2026-12-15): final sequential runs on
  the current tree passed FS, C99 `38/38`, C99 parity, interpreter parity,
  examples `7/7`, and project CLI. `cargo clippy --offline --all-targets`
  exited successfully with 277 warning headers, excluding environment
  hard-link diagnostics. The C99 object pipeline recorded `11.686s` cold and
  `9.617s` warm for `48_std_coverage.fast`; parser macro dispatch retained
  existing specificity behavior (`SPECIFIC`, then `GENERIC`).

- `C99 parallel object consolidation` (2026-12-15): C99 generated main and
  module translation units now compile as parallel object jobs with bounded
  scoped workers. Each object uses a deterministic FNV-1a sidecar hash over
  source bytes, directly included local headers, compiler identity, and
  flags; matching objects skip the C compiler. `48_std_coverage.fast` timing
  was `11.686s` on the first run and `9.617s` warm. C99 focused verification
  returned `38/38` after retaining a source fallback for clib link inputs.

- `Macro dispatch index` (2026-12-15): parser macro candidates now retain
  registration order through their indexed declaration sequence and use a
  leading concrete token map plus wildcard indices for statement dispatch.
  The existing full matcher and specificity ordering remain authoritative;
  `unit_macro_specificity.fast` still emits `SPECIFIC` then `GENERIC`.

- `Final pre-release optimization pass` (2026-12-15): the parsed-file cache
  in `src/loader/mod.rs` is keyed by canonical path and mtime and preserves
  macro registration on cache hits. Sequential verification remained green:
  FS passed; C99 focused `38/38`; C99 parity passed; interpreter parity
  passed; examples `7/7`; and project CLI passed. `cargo clippy
  --offline --all-targets` exited successfully with 277 warning headers
  (excluding environment hard-link diagnostics). `48_std_coverage.fast`
  measured 25.314s on the first post-cache run and 24.332s on the following
  warm-cache run; this is an observed timing sample, not a controlled
  benchmark.

- `Final S1 handoff consolidation` (2026-12-15): C99 focused suite `38/38`;
  C99 parity passed; interpreter parity passed; filesystem suite passed;
  examples passed; project CLI passed; and `cargo clippy --offline
  --all-targets` exited successfully with 278 actual Clippy warning headers
  (the two environment hard-linking diagnostics are excluded from that
  count). The C99 module-pruning fix preserves the imported generic helper TU.
  Typed FFI now supports cached zero-argument scalar/pointer returns and
  homogeneous scalar/pointer calls for arities 1..6, with explicit
  unsupported-signature errors. The VM modularization and complete legacy
  evaluator purge remain outstanding and are not marked as release-complete.

- `Round 4 Part 2 (in progress)` (2026-12-15): FS suite passed; the C99
  focused suite remains `37/38` because module artifacts for
  `31_generic_mono_across_modules.fast` are still dropped by the generator's
  late reachability pruning. `cargo check --offline` and `cargo clippy
  --offline --all-targets` exit successfully, but the raw warning-line count
  is currently 284 and therefore does not meet the 280 gate. Typed FFI now
  has a signature model, cached symbol registry, typed zero-argument scalar
  calls, and explicit UnsupportedFeature handling; one-argument and wider
  arity marshaling remain unfinished. The VM has not yet been physically
  modularized or fully migrated off the legacy evaluator.

- `Round 3 partial consolidation` (2026-12-15): `cargo check --offline`
  passed; `test_project_system_cli` passed after preserving namespaces from
  public re-exports; `tests/c99/31_generic_mono_across_modules.fast` compiled
  successfully; and `build --timings` emitted the requested structured stage
  summary to stderr. Added CLI timing telemetry, a 10-second interpreter
  parity fixture guard, libloading boundary scaffolding, and interpreter
  intrinsics for filesystem helpers, clocks/sleep, and TOML documents.
  The full 100%-suite gate is still outstanding: the aggregate C99 and
  interpreter parity runners exceeded the session window, and the complete
  single-engine migration plus callable C ABI trampoline layer is not yet
  finished.

- `Round 2: unified Value interpreter / contextual Backend::Interpreter`
  (2026-12-15): `cargo check` passes. The Value VM, interpreter backend
  aliases, default standalone-script execution, unsupported-feature fallback
  to C99, backend-aware `std::fmt`, and the low-level intrinsic registry are
  wired. Module-qualified `#[run(...)]` targets now retain structured AST
  namespaces, and interpreter `main` returns become process exit codes.
  The focused project CLI test is not yet green: its public-import re-export
  case still rejects `leaf_mod::leaf_value` during semantic resolution. The
  long parity/C99 aggregate runners were stopped after exceeding their normal
  bounded run window and need a fresh isolated run.

- `Value Interpreter foundation & Backend::Interpreter wiring` (2026-12-15):
  `cargo check` passed; FS suite `127/127` passed; C99 parity `127/127`
  passed; examples `7/7` passed; the focused C99 suite reported `37/38`
  because `31_generic_mono_across_modules.fast` failed its existing module
  emission assertion (`module_ok=false`, `mono_ok=true`). Clippy passed with
  280 warnings (no new `#[allow]` attributes). The new Value VM is wired for
  direct interpreter execution and currently covers literals, arrays,
  functions, control flow, basic struct values, operators, and the explicit
  native-stdlib registry.

- `Unit Macro-Attr-Polish & S1 Release Readiness` (`0.1.6-s1nsnf`): full sequential suite verification run once on the final working tree — FS `121 passed / 0 failed` (123 `tests/*.fast` files minus web/syscall opt-outs; includes new `fail_72`/`fail_73`/`fail_74` EXPECT_ERROR fixtures), C99 parity `121 passed / 0 failed`, C99 `38/38`, Examples `7/7`.
- `cargo clippy --all-targets` reported 279 warnings (<= 280 budget, no new `#[allow]`).
- Manually verified fixtures (not suite-scanned, `tests/fixtures/`): `unit_macro_attr_tokenstream.fast` and `unit_macro_hygiene.fast` pass under both `--backend cpp` and `--backend c99`; new `unit_macro_attr_forms.fast` (all 3 attribute definition forms + stacked attributes + positional `in {}`/`return in {}` emission), `unit_comptime_tokenkind.fast` (TokenKind payload extraction: LiteralInt/Operator/LiteralStr/Group/Unknown + raw `###{...}`), `unit_type_reflection.fast` (`impl type<T>`/`type<&T>` inspection and mutation via `typeof` and attribute-bound `item`), and `unit_macro_specificity.fast` (specificity ranking) all pass.
- Known limitation: dual-span provenance data (`ExpnId`, `ExpansionInfo { call_site, def_site }`, `SyntaxContext` marks on token-stream spans) is recorded during expansion, but post-expansion diagnostics do not yet render both def-site and call-site locations.
- Older verification counts below are historical and superseded by the once-run results above.

## Done

- Added the production-interpreter foundation: real `Value` variants for
  primitives, arrays, structs, enums, functions, references, types,
  token-stream values, AST items, and TOML documents; `ControlFlow`;
  reference-counted `EnvFrame`s; immutable shared `ProgramTables`; bidirectional
  constant Value/Expr lowering; and an explicit native standard-library
  registry.
- Added `--backend interpreter` execution through the validated compiler
  pipeline, with a first Value-based VM supporting direct function calls,
  conditionals, loops, arrays, basic struct construction/property mutation,
  operators, and native printing/filesystem/math/string operations.
- Preserved cross-module generic C99 helper translation units through late
  reachability pruning; focused C99 coverage is now 38/38.
- Added cached typed C ABI dispatch for homogeneous scalar and pointer
  signatures at arities 0..6, including NUL-terminated strings and opaque
  handles, with explicit `UnsupportedFeature` results for aggregate,
  callback, variadic, and unsupported heterogeneous signatures. Direct FFI
  loading lazily rebuilds stale sibling `clib/*.c` sources.
- Added deterministic in-process parsed-file caching for loader inputs using
  canonical paths and modification timestamps; cache hits retain the same
  macro-pattern registration behavior as a fresh parse.
- Added bounded parallel C99 translation-unit compilation with deterministic
  FNV-1a object sidecars and source fallback linking for native C++ builds.
- Added parser-side first-token macro dispatch with wildcard fallback and
  deduplicated registration-order candidate indices.
- C99 object installation now uses job-specific temporary files before
  replacement, preventing concurrent fixture builds from linking a partially
  written object.
- Automated `tests/fixtures/*.fast` alongside the top-level filesystem suite
  without duplicating the fixture sources.

- `Span` / `SyntaxContext` plumbing; legacy `set`/`method`/`flag`/`Label`/`Statement`/`ToString` removed.
- `name :: { }` module blocks; declaration-level rule; attribute pass in interpreter (aliases moved out of parser).
- `Unit Macro-Attr-Complete`: general compile-time expression evaluation and method dispatch; real TokenStream/TokenKind values and reflection; pattern-driven macro matching with hygienic introduced locals and local discovery through returned block expressions; user-defined attribute declarations, target validation, execution, replacement, and item mutation. `add_field` updates struct layout and visibility metadata and emits a typed default initializer. Built-in `@compile`, `@sys`, and `@dependency` directives retain precedence over generic label-macro matching. Added `tests/fixtures/unit_macro_attr_tokenstream.fast` and `tests/fixtures/unit_macro_hygiene.fast`.
- `--emit-expanded` + `backend_ready` verifier; `EXPECT_ERROR` in test runner.
- Unified module loader (`public import`, `as`, `using` paths, directory-first precedence, load-time cycle detection, scoped `std::*`).
- Modular C99 output (`build/lib/<mod>.{h,c}` per reachable module, standard C99 headers, per-TU `setjmp`, `fast_runtime.h` removed).
- Level-2 recursive multi-typed destructuring, heterogeneous tuple returns, positional struct spread.
- `protected` keyword + inline member visibility + semantic access enforcement (`check_member_visibility`).
- Trailing default generic type arguments (`Result<T, E = char[]>`); non-throwing `Option`/`Result` `.get()` returning `(val, ok)`.
- C99 flat-struct enum layout + inline constructors.
- `Unit B1a`: C99 enum `match` dispatches through `val.tag`.
- `Unit B1b`: C99 flat enum payload constructors populate variant fields; `match` arms bind tuple and struct payload fields.
- `Unit T-min`: tuple return values cannot be silently narrowed into scalar declarations or assignments; explicit destructuring is required.
- `Unit T-fix`: `Option`/`Result.get_or()` accept zero arguments using `T.default()` while retaining explicit fallback support; guarded collection accesses use `get_or()`, and unguarded accesses preserve `Error` propagation.
- `Unit M1`: function-local labels, dispatcher-based `goto`/`continue`, bounded counters, implicit leave, and `error`/`leave` handles in C++ and C99. C99 bounded-label overflow propagates a `labelLimitError` payload through the per-function `setjmp`/`longjmp` wrapper; handler gotos re-enter the dispatcher.
- `Unit M2`: removed the `machine` keyword/declaration and its parser, semantic, interpreter, and backend support; migrated Suite 09 to function-local labels; C99 label comparisons use `Expr::Label` and the pure-C99 `__fl_str_eq` helper.
- `Unit A1`: unified built-in attribute validation/lowering before semantic analysis and codegen; normalized inline/instance/deprecated/must-use/extend/override/sealed/abstract metadata; flattened `#[extend(Base)]` fields base-first and inherited impl methods; rejected cycles, non-struct bases, field collisions, missing overrides, sealed overrides, and unimplemented inherited abstract methods; rewrote `Base::method(this)` super calls to flattened base helpers.
- `Unit A2`: completed `init`-by-convention construction (`Type(...)` and `new Type(...)`, including overloads) across interpreter, C++, and C99; kept free `init` ordinary; migrated standard-library errors and examples to `struct`/`#[extend]`; added 20-second compiler and 30-second executable fixture guards with Windows process-tree termination. Serialized examples-only test compilation to avoid parallel C++ compiler resource contention.
- `Unit R1`: added dependency-aware C99 and C++ runtime helper registries; emit `build/lib/runtime.h` / `runtime.hpp` only when required and include them from generated translation units; registered C++ interpolation/spread and `fmt.h` runtime needs; verified C99 `std::fmt` + `std::error` multi-TU linking; bounded test-output reader waits, terminated Windows compiler process trees, and made the web fixture opt-in via `FASTLANG_RUN_WEB_TESTS`.
- `Unit B2`: monomorphized C99 `Option<T>` / `Result<T, E>` tagged unions and methods across concrete types; added homogeneous and heterogeneous variadics, array/string spread, and per-element generic reflection to C++ and C99. Current verification: C99 `32/32`, examples `7/7`, FS `118 passed / 1 failed` (local SQLite linker dependency unavailable; web fixture skipped), Clippy `289`.
- `Unit C99-Core`: real modular C99 library emission — every `build`/`run` writes complete `build/lib/<module>.{h,c}` for all reachable modules with guarded monomorphized type defs (`__fl_*`) shared across translation units; generalized generic `struct`/`enum`/blueprint monomorphization (concrete-type substitution, `impl`/`handle` methods, variadic `...T`, default type args, dependency-ordered type-def emission, cross-module instantiation); Windows/MinGW `.dll` direct linking for `clib`/`packages` libraries with DLL copy beside the output executable.
- `Unit Arch-Clean`: generic `struct`/`enum`/`blueprint`/`impl`/`handle` monomorphization and compile-time `T.default()`/`T.defaultable()`/`()` resolution moved into `src/middle_end/monomorphize.rs`, run once per program on C99-specific AST clones (C++ keeps native templates — by-value generic cycles cannot be ordered for inline C++ class emission); dead C99 backend mono machinery removed. C99 `#include`s are demand-driven per translation unit via a `BTreeSet<C99StdHeader>` scanner (a minimal `fn main` emits `<stdint.h>` only). `print`/`println` lowered through real `std::fmt` module compilation: `build/lib/std_fmt.{h,c}` owns the variadic instances and calls `@sys::write`, which the C99 backend lowers to typed `__fl_print_*` helpers in `runtime.h` (which now carries `<stdio.h>`); user `main.c` has no `printf`/`<stdio.h>`. Speculative method reachability (`PropertyAccess`/operator-handle scans) emits bodies only for methods actually resolved during codegen.
- `Unit C99-Stdlib`: `src/std/*` routes through explicit `extern @c "clib/*.h"` bindings on both backends — `@sys` expansion deferred to the post-macro optimizer release. `std::fmt` lowers `print`/`println`/`eprint`/`input` via `@compile::backend()` dispatch to typed `clib/fmt.c` `fast_print_*` functions on C99 (the `visit_sys_write`/`__fl_print_*` shortcut and `runtime.h` print helpers are gone); `clib` objects rebuild when stale. C99 module headers emit ordered type defs (blueprint typedefs, payload-before-union ordering) with per-module demand-driven `#include`s computed from the call graph; `static` prototypes are reachability-filtered so `-Werror=unused-function` never fires. `extern @c` protos emit only for reachable functions; `auto`/`unknown` lowers to `void*` for opaque C handles. Comptime leaks closed: `T.defaultable()` folds in `fold.rs`/`eval.rs`; `evaluate_decl` covers `Blueprint`/`Enum`/`Label`/`ImplDecl.static_block`; `load_from_program` registers them; `evaluate_ast` handles `Stmt::Splice`. New C99 runtime machinery: length-headered dynamic arrays (`__fl_array_alloc`/`__fl_array_create`/concat/`str` concat), dynamic enum-variant dispatch `Enum[disc](args)`, `->` arrow-assign on local decls, `Type::method`/`ns::fn` qualified + `$`-alias resolution with param-type overload narrowing, namespace-aware body collection (`io::close` vs `net::close`), `str.len`/`char[]` NUL semantics, same-arity method overload binding, and `match` scalar label lowering. Fixture `tests/c99/48_std_coverage.fast` exercises callable APIs across all 19 `src/std` modules under `--backend c99`.
- `Unit C99-Polish-1`: reachability-based C99 emission hygiene — `compute_needed_fns` rebuilt as silent call-graph build + BFS from `main` + reachable-only speculative fixpoint; dead-speculative prototypes stripped from every TU (prototype-line matcher only, so call sites like `*p = init(...)` survive); empty module TUs dropped; per-TU `__fl_*` mono type filtering (`compute_module_type_refs`/`kept_mono_type_names`); duplicate forward typedefs eliminated. Human-readable mono mangling (`__fl_Option__int32`-style via `sanitize_mono_spelling` + deterministic collision suffixes, FNV hash only past 240 chars) for structs/enums/variadics/tuples; `header.contains(name)` substring bug fixed to `name(` boundary matching.
- `Unit C99-Polish-2`: `del`/heap/handle port to C99 — `__fl_malloc`/`__fl_free` runtime helpers, `types_with_drop` collection, `Stmt::DelStmt` (array/heap/stack drop paths), `Expr::New` heap allocation with resolved `init` ctor for generic and non-generic types, `Expr::HandleCall` + `[]`/`[]=` operator-handle dispatch via `op_to_handle`/`find_handle_c_name`, and reachability recording for every synthesized call. Generic inference: `Box(5)`/`new Box(7)` resolve omitted impl generics from the declared LHS type on both backends (C++ `is_smart_or_raw` now compares base type names). `std::collections` executes on C99: `list<T>` rewritten `index_access` (`Option<mutRef<T>>` via `node::value_mut()`), `HashMap`/`HashSet` `init` field defaults fixed, wrapper (`mutRef`/`pointer`/`unique`/`ref`) normalization in `c_type`/`expr_type`/dep-ordering, rvalue-receiver materialization for method `this` args, `.ptr`/`.counter` collapsed-pointer field lowering, `T.default()` compound-literal defaults for wrapper params. `std::math` runs on C99: concrete `float64` transcendentals over `clib/math.c` plus per-type `square`/`abs` overloads (`abs(int32)` deliberately omitted — exact-tie with global `::abs(int)`); C99 free-function calls now resolve overloads by argument types (`resolve_fn_sig_typed`/`resolve_qualified_fn_sig_typed`, `param_arg_match_score`, `resolve_fn_c_name` type disambiguation) with conservative all-candidates reachability scanning. Comptime gaps closed: `evaluate_ast` folds `Throw`/`Yield`/`Goto`/`AddProperty`/`Del` inner exprs, `evaluate_decl` recurses `Block`/`ExternBlock`/`Object`/`Define` decls, `load_from_program` recurses nested `NamespaceDecl`s via `register_namespaced_decls`. Fixture `48_std_coverage.fast` now executes `list<int32>`, `HashMap<str,int32>`, `std::math`, `std::string`, and omitted-generic `Box(5)`/`new Box(7)` end-to-end.
- `Unit C99-Polish-3`: compile-time generic _function_ monomorphization in the middle-end — `monomorphize_generic_fns` scans main + module ASTs to a fixpoint, specializing `fn f<T>`/`fn f<...T>` decls into `__fl_fn_<name>__<Targs>` instantiations for explicit (`id<int32>(5)`) and inferred (`id(5)`) calls, including nested generic calls inside generic bodies and namespace-scoped generic fns; unused templates emit zero C99 code and `__fl_fn_*` decls survive reachability pruning. Typed default parameters: `b: int64 = 10` parses and validates against the declared type on both backends alongside legacy `b := 10` / `b := 10 as int64`; defaulted `init` params work on C++ (all-defaulted `init` suppresses the implicit `= default` ctor, fixing `Counter()` ambiguity); `T.default()` is allowed inside generic default exprs via temporary generic binding during validation. Default generic type args (`struct Boxed<T, Tag = int32>`, `enum Choice<T, F = int32>`, `fn make<T = int32>`) resolve through `resolve_generic_args`/`type_generic_defaults`/`fn_generic_defaults`; property access on generic types now substitutes concrete generics (plus defaults) into field/method types — `Boxed<int32>.val` types as `int32`, not `T`. Rvalue `.get_or()`: all method `this` args (incl. `as_str`) materialize rvalues via `receiver_this_code` compound literals; param `default_value` exprs are now scanned by `compute_needed_fns` (new `collect_fn_bodies_full` carries them through both phases) so synthesized `Type::default()` callees like `__fl_enum_Option_int32__default` get prototypes+bodies; enum payload constructors propagate field types via `visit_expr_with_expected_type`, fixing nested `Some(Some(9))`. New fixtures: `49_generic_fn_monomorphization`, `50_typed_default_params_and_generic_defaults`, `51_rvalue_get_or_chains`.
- `Unit C99-Final-4`: closed the last suite gaps — C99 fn-pointer typedef repair (`FN_PTR_TYPEDEF_REGISTRY` + `repair_fn_ptr_typedefs` injects missing `__fl_fnptr_*` typedefs per TU, fixing parity fixtures `03_functions_and_overloading` and `12_lambdas_and_closures`); free-function overload bodies are now all scanned for speculative callees (`collect_decl_bodies` binds every same-arity `FnDecl`, not just the first `resolve_fn_sig_ns` match), fixing `tests/c99/48_std_coverage.fast`'s missing `HtmlDocument__to_document` body; Windows C99 link line gained `-lws2_32` for `std::net`; C++ backend module codegen now seeds `fn_return_types`/`fn_param_types`/`forward_declared_fns` from the accumulated cross-module tables so `html(content).to_htmx()` resolves the `HtmlNode` method instead of the free `to_htmx(HtmlDocument)` UFCS fallback (fixes `examples/htmx_counter_server.fast`). Verified: examples `7/7`, C99 `38/38`, parity `118/118`, FS `118/118`, Clippy `280`.
- `Unit Macro-Attr-Polish & S1 Release Readiness`: completed all three user-defined `attribute` definition forms — standalone `attribute name <pattern> for item : [targets]` (with `_` discard binding), `#[attribute(item : fn)]` / `#[attribute(_ : fn)]` on `macro` decls, and `#[attribute(item : fn)]` on compile-time `fn` decls (`void` mutates `item` via `impl type<T>`; `TokenStream`/`return in {}` replaces the target). Positional emission semantics (`in {}` before = emit-before, `return in {}` = replace, `in {}` after = emit-after) implemented via body partitioning in `user_attributes.rs`; attribute emissions get `$var` hygiene (`hygienize_macro_template` + `register_expansion`) before parameter substitution; user attribute names colliding with built-ins are rejected. Macro matcher fixed: candidates record post-match position (no rewind-after-match infinite loop), patterns are ranked by specificity (literal/exact > typed capture > wildcard), distinct non-sealed ties report ambiguity, `#[sealed]`/`#[override]` enforced, and patterns colliding with core `if`/`for`/`return`/`define` syntax are rejected at declaration. Comptime evaluation generalized: `TokenStream`/`Token`/`TokenKind` (typed payloads) and `Token[]` arrays dispatch methods without requiring `in_compile_block` (comptime values are inherently compile-time); `arr.len`/`is_empty` fold for comptime token arrays; anonymous `@compile :: { }` decls register unprefixed in `type_decls` so `typeof`/`impl type<T>` reflection resolves them. New fixtures: `tests/fixtures/unit_macro_attr_forms.fast`, `unit_comptime_tokenkind.fast`, `unit_type_reflection.fast`, `unit_macro_specificity.fast`, plus `tests/fail_72_user_attr_builtin_collision.fast`, `fail_73_unknown_token_outside_stream.fast`, `fail_74_macro_ambiguous_match.fast`. Verified: FS `121/121`, C99 parity `121/121`, C99 `38/38`, Examples `7/7`, Clippy `279`.

## Decided, Not Started

- Optional `#[bit_pack]` / `#[uint64_key]` attribute for short string enum keys.
- Shared `extern` exception `jmp_buf` stack across C99 translation units.

- `Diagnostic` error codes/notes + span coverage across AST; incremental build fingerprint (`fast run`); `#[test]` + `[scripts]` in manifest.

## Known Bugs / Gaps

- `Backend::Interpreter` still needs the remaining language surface (full
  pattern matching, method/handle dispatch, closures as callables, complete
  destructuring, try/catch binding, and all stdlib modules) before it can be
  called production-complete.
- The requested physical `vm/` module split and complete removal of legacy
  AST-valued evaluator paths are not finished; the current tree still uses
  the existing interpreter evaluator organization for some compile-time work.
- Interpreter closure calls and the full stdlib/FFI end-to-end fixture remain
  dependent on that VM work; no incomplete fixture was left in the automatic
  suite.
- C99: `del` covers droppable/heap values but borrowed `ref`/`mutRef` lifetimes are not tracked. Zero-parameter methods on non-generic `struct` impls can lose their `this` parameter in generated C (pre-existing). `@sys` expansion is deferred to the post-macro optimizer release (both backends route `src/std/*` through `extern @c "clib/*.h"`).
- Cranelift suite failures (`io.rs:42`); macro scoping across imports untested.


## Parked Ideas

- Structural aliases (`Dog == Cat`); `#[generic(void*)]`; SROA optimizer pass; `std` directory reorganization; research paper.
