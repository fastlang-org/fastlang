# C99 Backend — Phase 0 Analysis

## Quality Bar

Production-quality code, not hacks to make tests pass. Where C99 cannot express
a FastLang construct directly, we either (a) implement a faithful lowering with
explicit runtime support, or (b) emit a clean diagnostic:
`not supported by the C99 backend yet: <feature>`.

We do **not** silently skip code, emit `0` placeholders, or fake semantics.

---

## Constructs Currently "Faked" in the C99 Backend

The following behaviors were introduced to make std modules compile. They are
**not** production-quality and must be replaced.

### 1. `in_std_module` flag — std bodies skipped entirely

**Current:** `C99Generator.in_std_module` is set when emitting bodies of modules
named `std` or `std/*`. When true, `emit_fn_definition` emits only
`(void)param;` lines and a default `return 0;` / `return (Type){0};`, skipping
all real statements.

**Problem:** This is a silent no-op. Std functions like `std::fmt::println`,
`std::error::Error::__throw`, `std::types::Option::get` are never actually
lowered. Any user code that calls them (other than the intercepted `println`)
would link against a stub that returns garbage.

**C++ semantics:** The C++ backend compiles std modules fully. `println` calls
`fastlang_println` runtime functions; `Error::__throw` constructs a real
`Error` object; `Option::get` returns the payload or throws.

**C99 feasibility:**
- `println`/`print`: **Feasible.** Already intercepted in `visit_call` and
  lowered to `printf`. No std module body needed.
- `Error::__throw`, `Option::get`, etc.: **Not feasible without full std
  support.** These use generics, blueprints, `share`, `type` fields, and
  complex control flow that C99 cannot express without significant runtime
  work.

**Proposal:**
- **Remove `in_std_module` entirely.** Do not emit std module bodies.
- **Do not collect std module declarations** for prototypes either. Std
  functions are not callable from C99 user code (except intercepted
  `println`/`print`).
- **Keep the `println`/`print` interception** in `visit_call` — this is a
  legitimate lowering, not a hack. It maps to `printf` with format-string
  safety.
- If user code calls a non-intercepted std function, the C compiler will
  report an undefined reference — a clean, honest error.

**Alternative (if std support is required later):** Implement a minimal C99
runtime for `println`, `print`, and basic types. This is a separate project.

---

### 2. Placeholders returning `"0"` for unsupported expressions

**Current:** In `visit_expr`, the catch-all `_ =>` arm returns `Ok("0")` when
`in_std_module` is true. Similarly, `PropertyAccess` and string concatenation
return `"0"` for std modules.

**Problem:** `0` is not a valid value for all types. For `const char*` it is
NULL (ok), for `int` it is 0 (ok), but for struct types it is meaningless. The
C compiler may accept it in some contexts (void* casts) but the semantics are
wrong.

**C++ semantics:** Every expression has a real C++ lowering. There are no
placeholders.

**C99 feasibility:** C99 can express most expressions. The unsupported ones
(ArrayLiteral, ObjectLiteral, Spread, MacroCall, etc.) need either proper
lowering or clean errors.

**Proposal:**
- **Remove all `"0"` placeholders.** Return `Err(unsupported(...))` for any
  expression that cannot be lowered.
- For std modules: since we no longer emit std bodies, this code path is
  unreachable. Remove the `in_std_module` checks entirely.
- For user code: unsupported expressions already return `Err`. Keep this.

---

### 3. `PropertyAccess` returning `"0"` for std modules

**Current:** `this.field` and `obj.field` return `"0"` when `in_std_module`.

**Problem:** Same as above — silent wrong value.

**Proposal:** Remove the `in_std_module` check. `PropertyAccess` already has
correct lowering for `this->field` and `obj.field`. For opaque types (no struct
definition), the C compiler will error — which is correct behavior.

---

### 4. String concatenation with `+` returning `"0"`

**Current:** `BinaryOp` with `+` on string types returns `"0"` for std modules.

**Problem:** String concatenation is a real FastLang feature. C++ lowers it to
`fastlang_string_concat` or `operator+` on `fastlang_string`.

**C99 feasibility:** C99 has no string type. FastLang `str` is `const char*`.
Concatenation requires allocation (`malloc`/`strcpy`/`strcat`) or a runtime
helper.

**Proposal:**
- **For user code:** Implement string concatenation as a runtime helper:
  `fastlang_str_concat(const char* a, const char* b)` that allocates and
  returns a new string. Add to `fast_runtime_c.h`.
- **For std modules:** Not needed if we don't emit std bodies.
- If allocation is undesirable, document that string `+` is unsupported and
  return a clean error.

---

### 5. Method calls on generic types returning `"0"`

**Current:** `T.default()` and similar return `"0"` for std modules when the
type name cannot be resolved.

**Problem:** Generic method calls need monomorphization or type erasure. C99
has no templates.

**C++ semantics:** C++ uses `template <typename T>` and the compiler
monomorphizes. `T.default()` becomes `T::default()` for the concrete type.

**C99 feasibility:** **Not feasible** without a C++ compiler or significant
runtime work. C99 has no generics.

**Proposal:**
- **Clean error:** `not supported by C99 backend yet: generic method call`
- This applies to user code too. If a user writes `T.default()` where `T` is
  a generic parameter, the C99 backend cannot resolve it.
- For std modules: not applicable if we don't emit std bodies.

---

### 6. `ForInStmt` as no-op for std modules

**Current:** `for x in iterable { ... }` is silently skipped for std modules.

**Problem:** For-in loops are real FastLang syntax. C++ lowers them to
iterator-based loops (`fastlang_get_iter`, `is_done_iter`, etc.).

**C99 feasibility:** C99 can express for-in loops if the iterable type has a
known iteration protocol. For arrays, this is a simple `for` loop. For custom
types, it needs iterator support.

**Proposal:**
- **For arrays:** Lower `for x in arr` to `for (size_t i = 0; i < arr.len; i++)`
  or similar. This requires knowing the array type and length.
- **For custom iterables:** Clean error unless the type has a known C
  iteration protocol.
- **For std modules:** Not applicable if we don't emit std bodies.

---

### 7. `Blueprint` types mapped to `void*` or name heuristics

**Current:** `BaseType::Blueprint` maps to `void*` for generic params
(single uppercase letter) or the stripped name for user types.

**Problem:** This is a heuristic, not a real type system. `T` becomes `void*`,
`Vec2` becomes `Vec2` (if it's a blueprint name). But blueprints are not
structs — they have different semantics (share, type fields, etc.).

**C++ semantics:** Blueprints are `template <typename T> struct Name { ... }`.
They support generics, share directives, and type fields.

**C99 feasibility:** **Not feasible** for generic blueprints. C99 has no
templates. Non-generic blueprints could be lowered as structs, but they may
use `share` and `type` fields which C99 cannot express.

**Proposal:**
- **Clean error:** `not supported by C99 backend yet: blueprint type <name>`
- If a blueprint has no generics, no share directive, and no type fields, it
  could be lowered as a struct. But this requires checking the blueprint
  definition.
- For now, all blueprints are unsupported in C99.

---

### 8. `Enum` types mapped to `void*`

**Current:** `BaseType::Enum` maps to `void*`.

**Problem:** Enums are real FastLang types with variants, payloads, and
discriminants. C++ lowers them to `enum class` or struct-based enums.

**C99 feasibility:** C99 has `enum` but it only supports integer constants, not
payloads or methods. FastLang enums with payloads need struct-based lowering.

**Proposal:**
- **Simple enums (no payload):** Lower to C `enum` or `int` constants.
- **Enums with payload:** Clean error — `not supported by C99 backend yet:
  enum with payload`.
- **Enums with methods:** Clean error — methods require struct-based lowering.

---

### 9. Duplicate method definitions skipped

**Current:** `emitted_c_names` HashSet skips duplicate function definitions.
This was added because generic impl blocks (e.g., `impl array<char>`,
`impl array<uchar>`) all resolve to the same mangled name `array__method`.

**Problem:** This silently drops methods. If two impl blocks have different
method bodies, only the first is emitted.

**C++ semantics:** C++ uses templates and monomorphization. Each instantiation
gets its own function.

**C99 feasibility:** **Not feasible** for generic impls. C99 has no templates.

**Proposal:**
- **Clean error:** `not supported by C99 backend yet: generic impl block`
- If an impl block has no generics, it should work. The issue is specifically
  with `impl Type<T>` blocks.
- For non-generic impls, the current code should work without the
  `emitted_c_names` hack.

---

### 10. `share` / reference counting (`mutRef`, `shared`)

**Current:** Not implemented. `mutRef` and `shared` are blueprints in std
modules. Their bodies are skipped (via `in_std_module`).

**C++ semantics:**
```cpp
template <typename T, typename... _Rest_T>
struct mutRef {
    T* ptr = fastlang_undefined_t{};
    shared* counter = fastlang_undefined_t{};
    type inner = "T";
    fast_std::array<type> expect = {};
    mutRef() = default;
    mutRef(const mutRef& other) : ptr(other.ptr), counter(other.counter) {
        this->inner = other.inner;
        this->expect = other.expect;
        if (fastlang_eq(this->ptr, other.ptr)) {
            if (this->counter) { this->counter->share(); }
        }
    }
    // ... destructor calls counter->release() ...
};
```

The `share` directive generates:
- Copy constructor: copies `ptr`/`counter`, calls `counter->share()`
- Destructor: calls `counter->release()`
- Assignment operator: releases old, shares new

**C99 feasibility:** **Not feasible** without significant runtime work.

C99 has no copy constructors or destructors. To implement `share` semantics,
the C99 backend would need to:
1. Insert `retain()` calls at every copy site (assignment, by-value param,
   return value, struct copy)
2. Insert `release()` calls at every scope exit (end of block, before return,
   before reassignment)
3. Handle exceptions (try/catch) to ensure release on unwind

This is essentially implementing a garbage collector or smart pointer system
in C99. It is possible but very complex and error-prone.

**Proposal:**
- **Clean error:** `not supported by C99 backend yet: reference-counted type
  <name>`
- Any type with a `share` directive (like `mutRef`, `shared`) is unsupported.
- The error should be emitted when the type is declared or used, not when a
  method is called.
- Document that C99 backend does not support reference counting.

---

### 11. `type` fields (compile-time reflection)

**Current:** Not implemented. `type inner = T;` and `type expect[] = [...T];`
are fields of type `BaseType::Type` or `BaseType::Array` of `BaseType::Type`.

**C++ semantics:** `type` is a compile-time string representing the type name.
`type inner = T;` stores `"T"` as a string. `type expect[] = [...T];` stores an
array of type names.

**C99 feasibility:** **Not feasible** as compile-time reflection. C99 has no
type introspection. The `type` fields would need to be runtime strings, but
the values are compile-time constants that depend on generic instantiation.

**Proposal:**
- **Clean error:** `not supported by C99 backend yet: type field <name>`
- Any struct/blueprint with a `type` field is unsupported.
- This is a compile-time feature that C99 cannot express.

---

### 12. Class semantics (inheritance, virtual methods)

**Current:** `class` is lowered as `struct` with fields and methods. No
inheritance, no virtual methods, no access control enforcement.

**C++ semantics:** Classes support inheritance, virtual methods, access
control (public/private/protected), constructors, destructors.

**C99 feasibility:**
- **Fields and methods:** Feasible as struct + functions.
- **Inheritance:** Feasible with struct embedding, but complex.
- **Virtual methods:** **Not feasible** without function pointers and vtables.
- **Access control:** Feasible as naming convention, not enforcement.
- **Constructors/destructors:** **Not feasible** without explicit calls.

**Proposal:**
- **For simple classes (no inheritance, no virtual):** Lower as struct +
  functions. This is what we do now.
- **For classes with inheritance:** Clean error — `not supported by C99
  backend yet: class inheritance`.
- **For classes with virtual methods:** Clean error — `not supported by C99
  backend yet: virtual methods`.
- **For classes with constructors/destructors:** Clean error — `not supported
  by C99 backend yet: class constructors/destructors`.

---

### 13. Operator overloading (`handle` blocks)

**Current:** Implemented. `handle` methods are lowered to `Type__method`
functions. Binary operators are lowered to function calls.

**C++ semantics:** C++ uses `operator+`, `operator==`, etc. FastLang uses
`handle` blocks with named methods (`add`, `partial_equal`, etc.).

**C99 feasibility:** **Feasible.** The current implementation is correct.
Operators are lowered to function calls, which C99 supports.

**Status:** **Keep as-is.** This is production-quality.

---

### 14. Try/catch/throw

**Current:** Implemented using `setjmp`/`longjmp`.

**C++ semantics:** C++ uses exceptions (`throw`, `try`, `catch`).

**C99 feasibility:** **Feasible** with `setjmp`/`longjmp`. The current
implementation is correct for simple cases.

**Limitations:**
- No exception objects (only values stored in arrays)
- No stack unwinding for C++ destructors (not applicable in C99)
- Max depth 32 (configurable)

**Status:** **Keep as-is.** This is production-quality for the MVP.

---

### 15. `println`/`print` interception

**Current:** Intercepted in `visit_call` and lowered to `printf`.

**C++ semantics:** C++ calls `fastlang_println` runtime functions which handle
formatting, colors, etc.

**C99 feasibility:** **Feasible** for basic output. The current implementation
handles strings, integers, floats, bools.

**Limitations:**
- No color support
- No formatting options
- No custom types (structs print as raw bytes or error)

**Status:** **Keep as-is** for MVP. Document limitations.

---

## Summary of Required Changes

### Remove (hacks)
1. `in_std_module` flag and all associated placeholder logic
2. `"0"` placeholders for unsupported expressions
3. `PropertyAccess` returning `"0"` for std modules
4. String concatenation returning `"0"` for std modules
5. Method calls returning `"0"` for unresolvable generics
6. `ForInStmt` as no-op for std modules
7. `emitted_c_names` duplicate skipping (replace with clean error for generic impls)

### Add (clean errors)
1. `not supported by C99 backend yet: blueprint type <name>`
2. `not supported by C99 backend yet: enum with payload`
3. `not supported by C99 backend yet: enum with methods`
4. `not supported by C99 backend yet: generic impl block`
5. `not supported by C99 backend yet: generic method call`
6. `not supported by C99 backend yet: reference-counted type <name>` (share)
7. `not supported by C99 backend yet: type field <name>`
8. `not supported by C99 backend yet: class inheritance`
9. `not supported by C99 backend yet: virtual methods`
10. `not supported by C99 backend yet: class constructors/destructors`
11. `not supported by C99 backend yet: for-in loop` (unless array)
12. `not supported by C99 backend yet: array literal` (unless simple)

### Keep (production-quality)
1. Try/catch/throw via setjmp/longjmp
2. Operator overloading via handle blocks
3. println/print interception
4. Struct lowering
5. Class-as-struct (for simple classes)
6. Type mapping for primitives, pointers, arrays

### Implement (if feasible)
1. String concatenation via runtime helper (optional)
2. For-in loops for arrays (optional)
3. Simple enums without payload (optional)

---

## Phase 0 Conclusion

The C99 backend can support a **subset** of FastLang:
- Primitives, pointers, arrays
- Structs and simple classes (no inheritance/virtual)
- Functions and namespaces
- Operator overloading (handle blocks)
- Try/catch/throw
- println/print
- Control flow (if, while, for, break, continue)

The C99 backend **cannot** support:
- Generics/templates
- Blueprints with share/type fields
- Reference counting (share)
- Compile-time reflection (type fields)
- Class inheritance/virtual methods
- Enums with payloads
- Complex std module features

**Recommendation:** Remove all lenient mode hacks. Emit clean errors for
unsupported constructs. Document the C99 backend's supported subset clearly.
