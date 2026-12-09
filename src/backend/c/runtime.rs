//! C99 runtime header generation.
//!
//! This module provides the C99 runtime header as a string, similar to how
//! the C++ backend generates its runtime header. The header is embedded in
//! the generated C code rather than copied from an external file.

/// Generates the C99 FastLang runtime header.
///
/// This header provides:
/// - Standard C includes (stdint, stdbool, stddef, stdio, stdlib, string, setjmp)
/// - Memory helpers (fast_alloc, fast_free)
/// - Exception runtime (setjmp/longjmp based try/catch/throw)
/// - Uncaught exception handler matching C++ backend behavior
pub fn generate_c_runtime_header() -> String {
    r#"#ifndef FAST_RUNTIME_C_H
#define FAST_RUNTIME_C_H

/* FastLang C99 runtime: minimal C standard includes plus FastLang helpers.
 * User code should include this instead of <stdlib.h>/<string.h> directly. */

#include <stdint.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <setjmp.h>

/* ------------------------------------------------------------------ */
/* Memory helpers                                                      */
/* ------------------------------------------------------------------ */

static inline void* fast_alloc(size_t size) {
    void* ptr = malloc(size);
    if (ptr) {
        memset(ptr, 0, size);
    }
    return ptr;
}

static inline void fast_free(void* ptr) {
    if (ptr) {
        free(ptr);
    }
}

/* ------------------------------------------------------------------ */
/* Exception runtime (setjmp/longjmp based try/catch/throw)            */
/* ------------------------------------------------------------------ */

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

#endif /* FAST_RUNTIME_C_H */
"#
    .to_string()
}
