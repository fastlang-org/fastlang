//! C99 demand-driven runtime helper registry.

use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum C99RuntimeHelper {
    StrEq,
    AsStr,
    Exception,
}

impl C99RuntimeHelper {
    pub fn code(self) -> &'static str {
        match self {
            Self::StrEq => {
                r#"static int __fl_str_eq(const char *a, const char *b) {
    if (a == b) return 1;
    if (a == NULL || b == NULL) return 0;
    while (*a && *b) { if (*a++ != *b++) return 0; }
    return *a == *b;
}
"#
            }
            Self::AsStr => {
                r#"typedef union {
    long long signed_value;
    unsigned long long unsigned_value;
    double float_value;
    char char_value;
} __fl_as_str_value;
static char* __fl_as_str_primitive(__fl_as_str_value value, int kind) {
    int length;
    if (kind == 0) length = snprintf(NULL, 0, "%lld", value.signed_value);
    else if (kind == 1) length = snprintf(NULL, 0, "%llu", value.unsigned_value);
    else if (kind == 2) length = snprintf(NULL, 0, "%.17g", value.float_value);
    else length = snprintf(NULL, 0, "%c", (int)value.char_value);
    if (length < 0) abort();
    char* result = (char*)malloc((size_t)length + 1);
    if (result == NULL) abort();
    if (kind == 0) (void)snprintf(result, (size_t)length + 1, "%lld", value.signed_value);
    else if (kind == 1) (void)snprintf(result, (size_t)length + 1, "%llu", value.unsigned_value);
    else if (kind == 2) (void)snprintf(result, (size_t)length + 1, "%.17g", value.float_value);
    else (void)snprintf(result, (size_t)length + 1, "%c", (int)value.char_value);
    return result;
}
"#
            }
            Self::Exception => {
                r#"/* Exception runtime (setjmp/longjmp based try/catch/throw) */
#define FAST_EXC_MAX_DEPTH 32
static jmp_buf __fast_exc_bufs[FAST_EXC_MAX_DEPTH];
static int __fast_exc_depth = 0;
static void* __fast_exc_vals[FAST_EXC_MAX_DEPTH];
static const char* __fast_exc_types[FAST_EXC_MAX_DEPTH];
typedef struct {
    const char* labelname;
    int32_t limit;
    int32_t count;
} __fast_label_limit_error;
static __fast_label_limit_error __fast_label_limit_errors[FAST_EXC_MAX_DEPTH];

static int __fast_exc_push(void) {
    (void)__fast_label_limit_errors;
    if (__fast_exc_depth >= FAST_EXC_MAX_DEPTH) return -1;
    return __fast_exc_depth++;
}
static void __fast_exc_pop(void) {
    if (__fast_exc_depth > 0) __fast_exc_depth--;
}
static void __fast_exc_uncaught(const char* type_name, void* val) {
    (void)type_name;
    (void)val;
    fprintf(stderr, "\n[FastLang Runtime Panic] Uncaught Error\n");
    exit(1);
}
"#
            }
        }
    }

    pub fn dependencies(self) -> &'static [Self] {
        match self {
            Self::StrEq | Self::AsStr | Self::Exception => &[],
        }
    }

    fn includes(self) -> &'static [&'static str] {
        match self {
            Self::StrEq => &["<stddef.h>"],
            Self::AsStr => &["<stddef.h>", "<stdio.h>", "<stdlib.h>"],
            Self::Exception => &["<stdint.h>", "<stdio.h>", "<stdlib.h>", "<setjmp.h>"],
        }
    }
}

/// Includes needed by declarations in generated module headers.
pub fn c99_header_includes() -> &'static str {
    "#include <stdint.h>\n#include <stdbool.h>\n#include <stddef.h>\n"
}

/// Standard includes needed by generated source bodies. Runtime helpers are
/// emitted separately in `runtime.h` when referenced.
pub fn c99_source_includes(_uses_exceptions: bool) -> String {
    "#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n#include <stddef.h>\n"
        .to_string()
}

/// Legacy API retained while generator call sites are migrated.
pub fn c99_label_runtime() -> &'static str {
    C99RuntimeHelper::StrEq.code()
}

/// Legacy API retained while generator call sites are migrated.
pub fn c99_exception_runtime() -> &'static str {
    C99RuntimeHelper::Exception.code()
}

/// Emit only registered helpers and their transitive dependencies.
pub fn emit_runtime_header(used: &BTreeSet<C99RuntimeHelper>) -> String {
    if used.is_empty() {
        return String::new();
    }

    fn visit(
        helper: C99RuntimeHelper,
        visited: &mut BTreeSet<C99RuntimeHelper>,
        includes: &mut BTreeSet<&'static str>,
        body: &mut String,
    ) {
        if !visited.insert(helper) {
            return;
        }
        for dependency in helper.dependencies() {
            visit(*dependency, visited, includes, body);
        }
        includes.extend(helper.includes());
        body.push_str(helper.code());
        body.push('\n');
    }

    let mut visited = BTreeSet::new();
    let mut includes = BTreeSet::new();
    let mut body = String::new();
    for helper in used {
        visit(*helper, &mut visited, &mut includes, &mut body);
    }

    let mut output = String::from("#ifndef FASTLANG_RUNTIME_H\n#define FASTLANG_RUNTIME_H\n\n");
    for include in includes {
        output.push_str("#include ");
        output.push_str(include);
        output.push('\n');
    }
    output.push('\n');
    output.push_str(&body);
    output.push_str("\n#endif\n");
    output
}
