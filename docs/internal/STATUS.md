# FastLang Status Ledger (Update at the End of Every Unit)

## Last Verified

- Unit B2: FS `118 passed / 1 failed` (`31_sqlite_database.fast`: local SQLite link library unavailable; web fixture skipped), C99 `32/32`, Examples `7/7`, Clippy `289`.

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
- `Unit A1`: unified built-in attribute validation/lowering before semantic analysis and codegen; normalized inline/instance/deprecated/must-use/extend/override/sealed/abstract metadata; flattened `#[extend(Base)]` fields base-first and inherited impl methods; rejected cycles, non-struct bases, field collisions, missing overrides, sealed overrides, and unimplemented inherited abstract methods; rewrote `Base::method(this)` super calls to flattened base helpers.
- `Unit A2`: completed `init`-by-convention construction (`Type(...)` and `new Type(...)`, including overloads) across interpreter, C++, and C99; kept free `init` ordinary; migrated standard-library errors and examples to `struct`/`#[extend]`; added 20-second compiler and 30-second executable fixture guards with Windows process-tree termination. Serialized examples-only test compilation to avoid parallel C++ compiler resource contention.
- `Unit R1`: added dependency-aware C99 and C++ runtime helper registries; emit `build/lib/runtime.h` / `runtime.hpp` only when required and include them from generated translation units; registered C++ interpolation/spread and `fmt.h` runtime needs; verified C99 `std::fmt` + `std::error` multi-TU linking; bounded test-output reader waits, terminated Windows compiler process trees, and made the web fixture opt-in via `FASTLANG_RUN_WEB_TESTS`.
- `Unit B2`: monomorphized C99 `Option<T>` / `Result<T, E>` tagged unions and methods across concrete types; added homogeneous and heterogeneous variadics, array/string spread, and per-element generic reflection to C++ and C99. Current verification: C99 `32/32`, examples `7/7`, FS `118 passed / 1 failed` (local SQLite linker dependency unavailable; web fixture skipped), Clippy `289`.

## Decided, Not Started

- Optional `#[bit_pack]` / `#[uint64_key]` attribute for short string enum keys.
- Shared `extern` exception `jmp_buf` stack across C99 translation units.

- User-defined attributes (`attribute name(params) for item : [targets] -> { }`), real `TokenStream` + `##{ }##`, macro determinism `R1-R7`, hygiene via `SyntaxContext`.
- `Diagnostic` error codes/notes + span coverage across AST; incremental build fingerprint (`fast run`); `#[test]` + `[scripts]` in manifest.

## Known Bugs / Gaps

- `evaluate_decl` does not recurse into `Blueprint`/`Label` decls; `evaluate_ast` lacks `Splice` arm.
- C99: std-module linking remains incomplete; default generic type arguments need broader backend validation.
- Cranelift suite failures (`io.rs:42`); flaky `test_project_system_cli`; macro scoping across imports untested.
- `tests/31_sqlite_database.fast`: fails linking on Windows/MinGW when only `sqlite3.dll` (without `libsqlite3.a`) is present; C++ linker needs direct `.dll` linking or import-lib fallback.

## Parked Ideas

- Structural aliases (`Dog == Cat`); `#[generic(void*)]`; SROA optimizer pass; `std` directory reorganization; research paper.
