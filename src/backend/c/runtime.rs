//! C99 standard includes and the per-translation-unit exception runtime.
//!
//! There is no shared `fast_runtime.h`: generated headers carry only the
//! standard includes their declarations need, generated sources add the
//! remaining standard includes, and the setjmp/longjmp exception block is
//! emitted only into translation units that actually use try/catch/throw.

/// Standard includes every generated header needs (fixed-width ints, bool,
/// size_t/NULL for declarations).
pub fn c99_header_includes() -> &'static str {
    "#include <stdint.h>\n#include <stdbool.h>\n#include <stddef.h>\n"
}

/// Standard includes for a generated source file. `<setjmp.h>` is included
/// only when the translation unit uses try/catch/throw.
pub fn c99_source_includes(uses_exceptions: bool) -> String {
    let mut out = String::from("#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n");
    out.push_str(c99_label_runtime());
    if uses_exceptions {
        out.push_str("#include <setjmp.h>\n");
    }
    out
}

/// Pure C99 string comparison used by label-name equality without relying on
/// `strcmp` or `<string.h>` for this operation.
pub fn c99_label_runtime() -> &'static str {
    r#"static inline int __fl_str_eq(const char *a, const char *b) {
    if (a == b) return 1;
    if (a == NULL || b == NULL) return 0;
    while (*a && *b) { if (*a++ != *b++) return 0; }
    return *a == *b;
}
"#
}

/// Exception runtime block emitted directly into a translation unit that
/// uses try/catch/throw. Requires the includes from
/// [`c99_source_includes`] with `uses_exceptions == true`.
pub fn c99_exception_runtime() -> &'static str {
    r#"/* Exception runtime (setjmp/longjmp based try/catch/throw) */

#define FAST_EXC_MAX_DEPTH 32

#if defined(__GNUC__) || defined(__clang__)
#define FAST_UNUSED __attribute__((unused))
#else
#define FAST_UNUSED
#endif

static FAST_UNUSED jmp_buf __fast_exc_bufs[FAST_EXC_MAX_DEPTH];
static FAST_UNUSED int __fast_exc_depth = 0;
static FAST_UNUSED void* __fast_exc_vals[FAST_EXC_MAX_DEPTH];
static FAST_UNUSED const char* __fast_exc_types[FAST_EXC_MAX_DEPTH];

typedef struct {
    const char* labelname;
    int32_t limit;
    int32_t count;
} __fast_label_limit_error;
static FAST_UNUSED __fast_label_limit_error __fast_label_limit_errors[FAST_EXC_MAX_DEPTH];

static inline int __fast_exc_push(void) {
    if (__fast_exc_depth >= FAST_EXC_MAX_DEPTH) {
        return -1;
    }
    return __fast_exc_depth++;
}

static inline void __fast_exc_pop(void) {
    if (__fast_exc_depth > 0) {
        __fast_exc_depth--;
    }
}

/* Uncaught exception handler: prints error and exits with code 1.
 * Matches C++ backend behavior: "[FastLang Runtime Panic] Uncaught Error: ..." */
static inline void __fast_exc_uncaught(const char* type_name, void* val) {
    (void)type_name;
    (void)val;
    fprintf(stderr, "\n[FastLang Runtime Panic] Uncaught Error\n");
    exit(1);
}

"#
}
