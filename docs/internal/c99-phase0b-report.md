# C99 Backend — Phase 0b Report

Report only, no code changes. Answers to the six questions with file:line references.

---

## a) Generated .c line count vs C++ output

| Test | C99 lines | C++ lines | Ratio |
|------|-----------|-----------|-------|
| 01_hello | 371 | 17 | 21.8x |
| 02_arithmetic | 386 | 32 | 12.1x |
| 03_control_flow | 390 | 36 | 10.8x |
| 04_functions_and_namespaces | 393 | 40 | 9.8x |
| 05_struct_and_impl | 393 | 28 | 14.0x |
| 06_struct_operator_overloading | 421 | 78 | 5.4x |
| 07_try_catch | 408 | 54 | 7.6x |

**Why C99 is 5-22x larger:** The C99 backend emits **all** std module declarations
and function prototypes (with stub bodies), while the C++ backend only emits
reachability-pruned code. The C99 output is dominated by ~350 lines of std
module prototypes and stub bodies that are never called.

**Root cause:** `main.rs:1495` passes `program.modules` (all modules) and
`program.main_ast` (full AST) to `C99Generator::generate()`, while the C++
backend uses `pruned_main_ast` (`main.rs:1758`) which is reachability-pruned.

---

## b) How C++ generator emits/embeds its runtime

**File:** `src/backend/cpp/runtime.rs` — `generate_runtime_header()` (line 1)

**Function:** Returns a 627-line C++ header string as a raw string literal.
The header includes:
- `<cstdint>`, `<cstdio>`, `<cstring>`, `<cstdlib>`, `<new>`, `<utility>`,
  `<initializer_list>`, `<type_traits>`
- `fastlang_fn_ptr` template (function pointers with type erasure)
- `fastlang_string`, `fastlang_array`, `fastlang_ustring` types
- `fastlang_eq`, `fastlang_ne`, `fastlang_copy`, `fastlang_as_str` helpers
- `fastlang_println`, `fastlang_print` runtime functions
- Exception types (`fast_std::Error`)

**Emission:** `main.rs:1296-1302` writes the header to `build/clib/fast_runtime.h`.
The generated `.cpp` file includes it via `#include <clib/fast_runtime.h>`
(`main.rs:1761`).

**C99 equivalent:** `src/std/clib/fast_runtime_c.h` (51 lines) — much smaller,
only has `fast_alloc`, `fast_free`, and exception runtime arrays. Written to
`build/clib/fast_runtime_c.h` by `main.rs:1508-1520`.

---

## c) Does C backend consume the same pruned AST as C++?

**No.** The C backend uses the **full, unpruned AST**.

**C++ backend** (`main.rs:1748-1758`):
```rust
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
```

**C99 backend** (`main.rs:1495-1496`):
```rust
let c99_modules: Vec<&crate::loader::LoadedModule> = program.modules.iter().collect();
let c_source = match cgen.generate(&c99_modules, &program.main_ast) { ... }
```

**Why:** The C99 backend was implemented before reachability pruning was
integrated. It passes `program.modules` (all loaded modules including std) and
`program.main_ast` (full AST) directly. This is why the C99 output is 5-22x
larger — it includes every std module declaration and prototype.

**Fix needed for Phase 1:** Pass the same `pruned_main_ast` and pruned modules
to `C99Generator::generate()`. This requires either:
1. Pruning modules the same way as the main AST, or
2. Having the loader provide pre-pruned module ASTs.

---

## d) Which compile-time-only functions are translated by the C backend?

**None.** The C backend does not translate `@compile :: { }` functions.

**How they work:**
- `@compile :: { }` blocks are parsed as `Decl::CompileDecl` (`ast.rs:2156`)
- The C backend's `collect_decl` skips them: `decl.rs:172` (`_ => {}`)
- Compile-time intrinsics (`rand`, `rand_range`, `typeof`, `sizeof`, `cast`,
  `throw`, `backend`, `extract`, etc.) are defined in
  `middle_end/interpreter/intrinsics.rs:18-114`
- These are evaluated by the **interpreter** at compile time, before reaching
  the backend

**If they reach the C backend:** They would be treated as regular function
calls (`Expr::Call` with `Expr::Identifier` or `Expr::NamespaceAccess` callee)
and emitted as C function calls, which would fail at link time.

**Current status:** The interpreter should evaluate all `@compile` functions
before code generation. If any leak through, it's a bug in the interpreter,
not the backend.

---

## e) How `deepCopy<T>` will lower in C

**Definition** (`std/std.fast:130-133`):
```fast
public fn deepCopy<T>(val: T) -> T {
    T temp = val-.copy();
    return temp;
}
```

**C++ lowering:** `val-.copy()` becomes `val.copy()` or `fastlang_copy(&val)`
via the `copy` handle/operator.

**C99 feasibility:** **Not feasible** without generics.

`deepCopy<T>` is a generic function. C99 has no templates or monomorphization.
To support it, we would need:
1. A `Type__copy(Type* this)` function for every type (generated per type)
2. A way to dispatch `deepCopy<T>` to the correct `Type__copy` at compile time

Option 1 is feasible (generate `Type__copy` for each struct/class). Option 2
is not — C99 cannot resolve `T` to a concrete type at compile time.

**Proposal:**
- `deepCopy<T>` is **unsupported** in C99 (generic function).
- For non-generic types, users can call `Type__copy(&val)` directly if the
  type has a `copy` handle.
- Clean error: `not supported by C99 backend yet: generic function deepCopy`

---

## f) How the runtime header will be emitted

**Current approach** (multi-file):
- `main.rs:1508-1520` copies `src/std/clib/fast_runtime_c.h` to
  `build/clib/fast_runtime_c.h`
- Generated `.c` file has `#include <clib/fast_runtime_c.h>`
- Compiler invoked with `-I{build_dir}` so the include resolves

**For single-file output:** Embed the runtime header directly in the generated
`.c` file, similar to how C++ could embed `generate_runtime_header()` output.

**Proposal:**
- Add a `generate_c_runtime_header()` function (like C++'s
  `generate_runtime_header()`) that returns the C99 runtime as a string.
- For single-file output (`--emit-cpp` or no `-o`), prepend the runtime
  header content to the generated `.c` file.
- For multi-file output, keep the current `#include <clib/fast_runtime_c.h>`
  approach.
- Only emit the includes actually needed (e.g., `<setjmp.h>` only if
  try/catch is used, `<stdio.h>` only if println is used).

**Current header** (`fast_runtime_c.h`, 51 lines):
- `<stdint.h>`, `<stdbool.h>`, `<stddef.h>`, `<stdio.h>`, `<stdlib.h>`,
  `<string.h>`, `<setjmp.h>`
- `fast_alloc`, `fast_free`
- Exception runtime: `__fast_exc_bufs`, `__fast_exc_vals`, `__fast_exc_types`,
  `__fast_exc_push`, `__fast_exc_pop`

**Needed for Phase 1:**
- Add `fastlang_str_concat` for string `+` (allocates)
- Add array helpers if for-in over arrays is implemented
- Add `Type__copy` generation for deepCopy support (if feasible)

---

## Summary

| Question | Answer |
|----------|--------|
| a) Line counts | C99 is 5-22x larger due to unpruned std modules |
| b) C++ runtime | `generate_runtime_header()` in `runtime.rs`, 627 lines, written to `build/clib/` |
| c) Pruned AST? | **No** — C99 uses full AST, C++ uses pruned AST |
| d) Compile-time fns | None translated; handled by interpreter before backend |
| e) deepCopy<T> | Not feasible in C99 (no generics); needs `Type__copy` per type |
| f) Runtime header | Currently separate file; can embed for single-file output |

**Critical for Phase 1:** Fix AST pruning (question c) — this is the root cause
of the 5-22x code bloat and the reason std modules "compile" (they're all
included, not just reachable ones).
