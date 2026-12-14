//! C99 demand-driven runtime helper registry.

use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum C99RuntimeHelper {
    StrEq,
    AsStr,
    Exception,
    Array,
    StrConcat,
    Heap,
    Ustr,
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
            Self::Array => {
                r#"/* Dynamic array runtime: length stored in a header word
 * immediately before the element data (same layout as the C++ backend's
 * fastlang_array_alloc), so `T*` values can report `.len` and be freed. */
static void* __fl_array_alloc(size_t elem_size, size_t count) {
    size_t total = sizeof(size_t) + (count + 1) * elem_size;
    size_t* raw = (size_t*)calloc(1, total);
    if (raw == NULL) return NULL;
    raw[0] = count;
    return raw + 1;
}
static size_t __fl_array_len(const void* arr) {
    if (arr == NULL) return 0;
    return ((const size_t*)arr)[-1];
}
static void __fl_array_free(void* arr) {
    if (arr != NULL) free(((size_t*)arr) - 1);
}
/* Array literals lower to `__fl_array_create(n, sizeof(T), &((T){e0}), ...)`:
 * each element is passed as a pointer to a compound literal and memcpy'd into
 * the length-headered allocation. */
static void* __fl_array_create(size_t count, size_t elem_size, ...) {
    void* data = __fl_array_alloc(elem_size, count);
    if (data == NULL) return NULL;
    va_list ap;
    va_start(ap, elem_size);
    char* base = (char*)data;
    for (size_t i = 0; i < count; ++i) {
        const void* src = va_arg(ap, const void*);
        memcpy(base + i * elem_size, src, elem_size);
    }
    va_end(ap);
    return data;
}
/* `arr + [elems]` concatenation: both operands are length-headered `T*`. */
static void* __fl_array_concat(const void* a, const void* b, size_t elem_size) {
    size_t na = (a != NULL) ? ((const size_t*)a)[-1] : 0;
    size_t nb = (b != NULL) ? ((const size_t*)b)[-1] : 0;
    void* out = __fl_array_alloc(elem_size, na + nb);
    if (out == NULL) return NULL;
    if (na != 0) memcpy(out, a, na * elem_size);
    if (nb != 0) memcpy((char*)out + na * elem_size, b, nb * elem_size);
    return out;
}
"#
            }
            Self::StrConcat => {
                r#"/* `str + str` / `str + char` concatenation. Results are
 * malloc'd NUL-terminated strings; callers own them (leak-tolerant). */
static char* __fl_str_cat(const char* a, const char* b) {
    if (a == NULL) a = "";
    if (b == NULL) b = "";
    size_t la = strlen(a);
    size_t lb = strlen(b);
    char* out = (char*)malloc(la + lb + 1);
    if (out == NULL) abort();
    memcpy(out, a, la);
    memcpy(out + la, b, lb + 1);
    return out;
}
static char* __fl_str_cat_char(const char* a, int c) {
    if (a == NULL) a = "";
    size_t la = strlen(a);
    char* out = (char*)malloc(la + 2);
    if (out == NULL) abort();
    memcpy(out, a, la);
    out[la] = (char)c;
    out[la + 1] = '\0';
    return out;
}
"#
            }
            Self::Heap => {
                r#"/* Heap allocation for `new T(...)` / `del` lowering. Unlike
 * `__fl_array_alloc`, objects allocated here carry no length header, so
 * `__fl_free` is a plain `free`. */
static void* __fl_malloc(size_t size) {
    void* ptr = malloc(size == 0 ? 1 : size);
    if (ptr == NULL) abort();
    memset(ptr, 0, size == 0 ? 1 : size);
    return ptr;
}
static void __fl_free(void* ptr) {
    free(ptr);
}
"#
            }
            Self::Ustr => {
                r#"/* Unicode string runtime: `ustr` is a length-headered
 * `uint32_t` array of UTF-32 code points (same layout as
 * `array<uchar>`), and `uchar` is a single `uint32_t` code point.
 * Conversion helpers bridge UTF-8 `str` values. */
static uint32_t __fl_utf8_decode(const unsigned char** pp) {
    const unsigned char* p = *pp;
    uint32_t cp;
    if (p[0] < 0x80) {
        cp = p[0];
        p += 1;
    } else if ((p[0] & 0xE0) == 0xC0) {
        cp = ((uint32_t)(p[0] & 0x1F) << 6) | (uint32_t)(p[1] & 0x3F);
        p += 2;
    } else if ((p[0] & 0xF0) == 0xE0) {
        cp = ((uint32_t)(p[0] & 0x0F) << 12)
           | ((uint32_t)(p[1] & 0x3F) << 6)
           | (uint32_t)(p[2] & 0x3F);
        p += 3;
    } else {
        cp = ((uint32_t)(p[0] & 0x07) << 18)
           | ((uint32_t)(p[1] & 0x3F) << 12)
           | ((uint32_t)(p[2] & 0x3F) << 6)
           | (uint32_t)(p[3] & 0x3F);
        p += 4;
    }
    *pp = p;
    return cp;
}
static size_t __fl_utf8_encode(uint32_t cp, char* out) {
    if (cp < 0x80) {
        out[0] = (char)cp;
        return 1;
    }
    if (cp < 0x800) {
        out[0] = (char)(0xC0 | (cp >> 6));
        out[1] = (char)(0x80 | (cp & 0x3F));
        return 2;
    }
    if (cp < 0x10000) {
        out[0] = (char)(0xE0 | (cp >> 12));
        out[1] = (char)(0x80 | ((cp >> 6) & 0x3F));
        out[2] = (char)(0x80 | (cp & 0x3F));
        return 3;
    }
    out[0] = (char)(0xF0 | (cp >> 18));
    out[1] = (char)(0x80 | ((cp >> 12) & 0x3F));
    out[2] = (char)(0x80 | ((cp >> 6) & 0x3F));
    out[3] = (char)(0x80 | (cp & 0x3F));
    return 4;
}
/* Decode a NUL-terminated UTF-8 string into a length-headered
 * `uint32_t` array with a trailing NUL code point. */
static uint32_t* __fl_ustr_create(const char* utf8) {
    if (utf8 == NULL) utf8 = "";
    const unsigned char* p = (const unsigned char*)utf8;
    size_t count = 0;
    while (*p != 0) {
        (void)__fl_utf8_decode(&p);
        count++;
    }
    /* `__fl_array_alloc` reserves one spare zeroed element past `count`,
     * which doubles as the NUL terminator without inflating `.len`. */
    uint32_t* data = (uint32_t*)__fl_array_alloc(sizeof(uint32_t), count);
    if (data == NULL) abort();
    p = (const unsigned char*)utf8;
    for (size_t i = 0; i < count; ++i) data[i] = __fl_utf8_decode(&p);
    data[count] = 0;
    return data;
}
/* Encode a length-headered `uint32_t` code-point array as a malloc'd
 * NUL-terminated UTF-8 string. */
static char* __fl_ustr_to_utf8(const uint32_t* u) {
    if (u == NULL) {
        char* empty = (char*)malloc(1);
        if (empty == NULL) abort();
        empty[0] = '\0';
        return empty;
    }
    size_t len = __fl_array_len(u);
    size_t bytes = 0;
    for (size_t i = 0; i < len; ++i) {
        uint32_t cp = u[i];
        bytes += (cp < 0x80) ? 1 : (cp < 0x800) ? 2 : (cp < 0x10000) ? 3 : 4;
    }
    char* out = (char*)malloc(bytes + 1);
    if (out == NULL) abort();
    size_t pos = 0;
    for (size_t i = 0; i < len; ++i) pos += __fl_utf8_encode(u[i], out + pos);
    out[pos] = '\0';
    return out;
}
static char* __fl_codepoint_str(uint32_t cp) {
    char* out = (char*)malloc(5);
    if (out == NULL) abort();
    size_t n = __fl_utf8_encode(cp, out);
    out[n] = '\0';
    return out;
}
/* `array<char> x = "..."` / `str` literals stored in a char buffer need a
 * length header so `.len`/indexing/concat see a real array. Copies the
 * NUL-terminated input; the spare zeroed element keeps it terminated. */
static char* __fl_charbuf_create(const char* s) {
    if (s == NULL) s = "";
    /* `__fl_array_alloc` zero-fills one spare element past `count`, so the
     * buffer stays NUL-terminated while `.len` reports `strlen(s)`. */
    size_t len = strlen(s);
    char* data = (char*)__fl_array_alloc(sizeof(char), len);
    if (data == NULL) abort();
    memcpy(data, s, len);
    return data;
}
/* Convert a headered `char*` buffer to a `ustr` (`uint32_t*`); the
 * trailing NUL is a terminator, not an element. */
static uint32_t* __fl_charbuf_to_ustr(const char* s) {
    if (s == NULL) return __fl_ustr_create("");
    size_t len = __fl_array_len(s);
    size_t n = 0;
    while (n < len && s[n] != '\0') n++;
    uint32_t* data = (uint32_t*)__fl_array_alloc(sizeof(uint32_t), n);
    if (data == NULL) abort();
    for (size_t i = 0; i < n; ++i) data[i] = (uint32_t)(unsigned char)s[i];
    data[n] = 0;
    return data;
}
/* Single-code-point `ustr` (`ustr u = 'x'`). */
static uint32_t* __fl_ustr_from_codepoint(uint32_t cp) {
    uint32_t* data = (uint32_t*)__fl_array_alloc(sizeof(uint32_t), 1);
    if (data == NULL) abort();
    data[0] = cp;
    data[1] = 0;
    return data;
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
/* Thrown aggregate values must outlive the throwing frame (longjmp
 * unwinds it), so they are boxed on the heap before being stored. */
static void* __fl_exc_box(const void* src, size_t n) {
    void* p = malloc(n != 0 ? n : 1);
    if (p != NULL && src != NULL) memcpy(p, src, n);
    return p;
}
"#
            }
        }
    }

    pub fn dependencies(self) -> &'static [Self] {
        match self {
            Self::StrEq
            | Self::AsStr
            | Self::Array
            | Self::StrConcat
            | Self::Heap => &[],
            Self::Ustr => &[Self::Array],
            Self::Exception => &[],
        }
    }

    fn includes(self) -> &'static [&'static str] {
        match self {
            Self::StrEq => &["<stddef.h>"],
            Self::AsStr => &["<stddef.h>", "<stdio.h>", "<stdlib.h>"],
            Self::Array => &["<stddef.h>", "<stdlib.h>", "<stdarg.h>", "<string.h>"],
            Self::StrConcat => &["<stddef.h>", "<stdlib.h>", "<string.h>"],
            Self::Heap => &["<stddef.h>", "<stdlib.h>", "<string.h>"],
            Self::Ustr => &["<stddef.h>", "<stdint.h>", "<stdlib.h>", "<string.h>"],
            Self::Exception => &[
                "<stdint.h>",
                "<stdio.h>",
                "<stdlib.h>",
                "<string.h>",
                "<setjmp.h>",
            ],
        }
    }
}

/// Standard C99 headers the generated code may require. `BTreeSet` ordering
/// keeps `#include` emission deterministic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum C99StdHeader {
    Stdint,
    Stdbool,
    Stddef,
    Stdio,
    Stdlib,
    String,
}

impl C99StdHeader {
    fn spelling(self) -> &'static str {
        match self {
            Self::Stdint => "<stdint.h>",
            Self::Stdbool => "<stdbool.h>",
            Self::Stddef => "<stddef.h>",
            Self::Stdio => "<stdio.h>",
            Self::Stdlib => "<stdlib.h>",
            Self::String => "<string.h>",
        }
    }

    /// Type/variable names that require this header wherever they appear.
    fn type_names(self) -> &'static [&'static str] {
        match self {
            Self::Stdint => &[
                "int8_t",
                "int16_t",
                "int32_t",
                "int64_t",
                "uint8_t",
                "uint16_t",
                "uint32_t",
                "uint64_t",
                "intptr_t",
                "uintptr_t",
                "intmax_t",
                "uintmax_t",
            ],
            Self::Stdbool => &["bool", "true", "false"],
            Self::Stddef => &["size_t", "ptrdiff_t", "NULL", "offsetof"],
            Self::Stdio => &["FILE", "stdin", "stdout", "stderr"],
            Self::Stdlib | Self::String => &[],
        }
    }

    /// Function names that require this header only when called (`name(`).
    fn fn_names(self) -> &'static [&'static str] {
        match self {
            Self::Stdio => &[
                "printf",
                "fprintf",
                "sprintf",
                "snprintf",
                "vprintf",
                "vfprintf",
                "vsprintf",
                "vsnprintf",
                "puts",
                "putchar",
                "fputs",
                "fputc",
                "fwrite",
                "fflush",
                "fopen",
                "fclose",
                "fread",
                "fseek",
                "ftell",
            ],
            Self::Stdlib => &[
                "malloc", "calloc", "realloc", "free", "abort", "exit", "atoi", "atol", "atof",
                "strtol", "strtoul", "strtod", "rand", "srand", "qsort", "bsearch", "system",
                "getenv",
            ],
            Self::String => &[
                "memcpy",
                "memmove",
                "memset",
                "memcmp",
                "memchr",
                "strcmp",
                "strncmp",
                "strcasecmp",
                "strcpy",
                "strncpy",
                "strcat",
                "strncat",
                "strlen",
                "strchr",
                "strrchr",
                "strstr",
                "strtok",
                "strdup",
                "strerror",
            ],
            Self::Stdint | Self::Stdbool | Self::Stddef => &[],
        }
    }
}

const ALL_STD_HEADERS: &[C99StdHeader] = &[
    C99StdHeader::Stdint,
    C99StdHeader::Stdbool,
    C99StdHeader::Stddef,
    C99StdHeader::Stdio,
    C99StdHeader::Stdlib,
    C99StdHeader::String,
];

/// Returns the standard headers required by a chunk of generated C source.
/// String/char literals and comments are blanked before scanning so literal
/// contents cannot trigger spurious includes.
pub fn c99_std_headers_for(source: &str) -> BTreeSet<C99StdHeader> {
    let cleaned = blank_literals_and_comments(source);
    let bytes = cleaned.as_bytes();
    let mut needed = BTreeSet::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if !(c == b'_' || c.is_ascii_alphabetic()) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && (bytes[i] == b'_' || bytes[i].is_ascii_alphanumeric()) {
            i += 1;
        }
        let ident = &cleaned[start..i];
        // Lookahead: is this identifier followed by `(` (a call)?
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let is_call = j < bytes.len() && bytes[j] == b'(';
        for header in ALL_STD_HEADERS {
            if header.type_names().contains(&ident)
                || (is_call && header.fn_names().contains(&ident))
            {
                needed.insert(*header);
            }
        }
    }
    needed
}

/// Renders `#include <...>` lines for `headers` in deterministic order.
pub fn c99_std_include_block(headers: &BTreeSet<C99StdHeader>) -> String {
    let mut out = String::new();
    for header in headers {
        out.push_str("#include ");
        out.push_str(header.spelling());
        out.push('\n');
    }
    out
}

/// Replaces the contents of string/char literals and comments with spaces so
/// identifier scanning only sees real code tokens.
fn blank_literals_and_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let quote = bytes[i];
                out[i] = b' ';
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    if bytes[i] == b'\\' {
                        out[i] = b' ';
                        if i + 1 < bytes.len() {
                            out[i + 1] = b' ';
                        }
                        i += 2;
                    } else {
                        if bytes[i] != b'\n' {
                            out[i] = b' ';
                        }
                        i += 1;
                    }
                }
                if i < bytes.len() {
                    out[i] = b' ';
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    out[i] = b' ';
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                out[i] = b' ';
                out[i + 1] = b' ';
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] != b'\n' {
                        out[i] = b' ';
                    }
                    i += 1;
                }
                if i + 1 < bytes.len() {
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                }
            }
            _ => i += 1,
        }
    }
    // SAFETY-FREE: we only ever wrote ASCII spaces over the original bytes,
    // and every replaced byte position held an ASCII char or was skipped
    // inside a multi-byte UTF-8 sequence boundary we never touched... but a
    // multibyte char could be partially blanked only inside literals, where
    // we replace whole bytes — still valid since replacement is ASCII space
    // and positions are byte-aligned. Rebuild via from_utf8_lossy fallback.
    String::from_utf8_lossy(&out).into_owned()
}

/// Prepends the demand-driven standard includes required by `source`.
pub fn prepend_std_includes(source: String) -> String {
    let headers = c99_std_headers_for(&source);
    if headers.is_empty() {
        return source;
    }
    let mut out = c99_std_include_block(&headers);
    out.push('\n');
    out.push_str(&source);
    out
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
    // Helpers are `static` and shared by every TU that includes this header;
    // a TU may legitimately not use all of them, so silence the resulting
    // unused-function/unused-variable diagnostics under GCC/Clang.
    output.push_str(
        "#if defined(__GNUC__) || defined(__clang__)\n#pragma GCC diagnostic push\n#pragma GCC diagnostic ignored \"-Wunused-function\"\n#pragma GCC diagnostic ignored \"-Wunused-variable\"\n#pragma GCC diagnostic ignored \"-Wunused-const-variable\"\n#endif\n\n",
    );
    output.push_str(&body);
    output.push_str(
        "\n#if defined(__GNUC__) || defined(__clang__)\n#pragma GCC diagnostic pop\n#endif\n\n#endif\n",
    );
    output
}
