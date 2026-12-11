# FastLang OOP Model

## Types

- `struct` (inline or block member visibility), `enum`, `impl` blocks, `handle` blocks (operator/behaviour hooks: `display`, `copy`, `throw`, `share`, `default`, ...), `blueprint` (experimental).
- `class`, `extends`, `abstract`, and `virtual` are not FastLang keywords; use `struct`, `#[extend(...)]`, and `#[abstract]` instead.

## Functions in an `impl`

- A `fn` that uses `this` is an instance method (`obj.f()`); a `fn` without `this` is an associated function (`Type::f()`).
- `#[instance]` forces dot-call behaviour for a `fn` that does not use `this`.
- **UFCS (implemented):** A free `fn` whose first parameter has type `T` can be called as `x.f()`; inherent methods take priority; generic first parameters are an error.
- **Constructor by convention:** A `fn init` inside `impl Type` constructs `Type(...)` and `new Type(...)`; `init` remains an ordinary identifier. A free `fn init` is an ordinary function. Factories (`Type::new`) are ordinary associated functions.

## Reuse: `#[extend(Base)]`

- Copies `Base`'s fields (base fields first) and methods into the extending `struct` at compile time.
- **Not subtyping:** No upcasting and no dynamic dispatch/vtables.
- Field-name collision with `Base` is a compile-time error.
- Methods are overridable by default; `#[sealed]` forbids overriding; redefining a `Base` method requires `#[override]` (error without it).
- Calling the base version: `Base::method(this)`.
- `#[abstract]` methods must be implemented by every extending `struct`; a `struct` with unimplemented abstract methods cannot be instantiated.

## Visibility

- `public` / `private` / `protected` (inline modifiers or blocks).
- `private`: visible only inside `impl` / `handle` blocks of that exact `struct`.
- `protected`: visible inside the defining type and a type that `#[extend]`s it.
- `protected`: visible to the defining `struct` and any `struct` that `#[extend]`s it.
- Free / UFCS functions only see `public` members.

## Errors

- Error types are `struct`s (using `#[extend(Error)]`). `catch` dispatches via the `throw` handle rather than class hierarchies.

## Results and Tuples

- `(val, ok)` results must be destructured immediately at the call site; silent narrowing (`float r = divide(...)`) is a semantic error. First-class tuple types are postponed until a concrete need arises.

## Implementation Status

All seven implementation-order items are implemented and validated through Units A1 and A2. `init` remains an ordinary identifier: methods named `init` inside `impl Type` provide constructor-by-convention behavior for `Type(...)` and `new Type(...)`, including overloads; free `fn init` remains an ordinary function.

## Implementation Order (Complete)

1. `[x]` `#[extend]` field & method flattening in Semantic Analysis (+ tests)
2. `[x]` `#[extend]` lowering in C++
3. `[x]` `#[extend]` lowering in C99
4. `[x]` `init` inside `impl Type` as constructor by convention
5. `[x]` `#[override]` / `#[sealed]` / `#[abstract]` enforcement
6. `[x]` Relocate & convert `Error` to `struct` + `#[extend(Error)]`
7. `[x]` Remove `class` / `extends` / `abstract` / `virtual`
