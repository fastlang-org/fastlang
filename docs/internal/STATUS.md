# FastLang Status Ledger (Update at the End of Every Unit)

## Baseline

- Green Suites: FS `104/104`, C99 `18/18`, Examples `7/7`, Golden `1/1`, CLI `1/1`, Clippy `298`

## Done

- `Span` / `SyntaxContext` plumbing; legacy `set`/`method`/`flag`/`Label`/`Statement`/`ToString` removed.
- `name :: { }` module blocks; declaration-level rule; attribute pass in interpreter (aliases moved out of parser).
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

## Decided, Not Started

- `#[extend(Base)]` semantics: field flattening (base first), name collision = error, `#[override]` required on redefined methods, `#[sealed]` forbids override, `Base::method(this)` super calls.
- `init` inside `impl Type` as constructor by convention (no reserved keyword/block; free `fn init` is ordinary).
- Optional `#[bit_pack]` / `#[uint64_key]` attribute for short string enum keys.
- Shared `extern` exception `jmp_buf` stack across C99 translation units.

- User-defined attributes (`attribute name(params) for item : [targets] -> { }`), real `TokenStream` + `##{ }##`, macro determinism `R1-R7`, hygiene via `SyntaxContext`.
- `Diagnostic` error codes/notes + span coverage across AST; incremental build fingerprint (`fast run`); `#[test]` + `[scripts]` in manifest; `#[must_use]` & `#[deprecated]` warnings.

## Known Bugs / Gaps

- `evaluate_decl` does not recurse into `Blueprint`/`Label` decls; `evaluate_ast` lacks `Splice` arm.
- C99: `Option`/`Result` generic monomorphization and std-module linking remain incomplete; default generic type arguments need broader backend validation.
- Cranelift suite failures (`io.rs:42`); flaky `test_project_system_cli`; macro scoping across imports untested.

## Parked Ideas

- Removal of `class`/`extends`/`abstract`/`virtual` after `struct` OOP lands; structural aliases (`Dog == Cat`); `#[generic(void*)]`; SROA optimizer pass; `std` directory reorganization; research paper.
