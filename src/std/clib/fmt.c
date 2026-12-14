#include "fmt.h"

#include <stdio.h>
#include <stdlib.h>
#include <stdbool.h>
#include <string.h>

#ifdef _WIN32
#include <windows.h>
#endif

#ifndef __cplusplus

static void fast_print_to(FILE *out, const char *s) {
    fastlang_enable_utf8_output();
    if (s) {
        fputs(s, out);
    }
}

static void fast_print_i64_to(FILE *out, long long v) {
    fastlang_enable_utf8_output();
    fprintf(out, "%lld", v);
}

static void fast_print_u64_to(FILE *out, unsigned long long v) {
    fastlang_enable_utf8_output();
    fprintf(out, "%llu", v);
}

static void fast_print_f64_to(FILE *out, double v) {
    fastlang_enable_utf8_output();
    fprintf(out, "%g", v);
}

static void fast_print_bool_to(FILE *out, int b) {
    fastlang_enable_utf8_output();
    fputs(b ? "true" : "false", out);
}

static void fast_print_char_to(FILE *out, int c) {
    fastlang_enable_utf8_output();
    fputc(c, out);
}

static void fast_print_ptr_to(FILE *out, const void *p) {
    fastlang_enable_utf8_output();
    if (!p) {
        fputs("None", out);
    } else {
        fprintf(out, "%p", p);
    }
}

void fast_print_str(const char *s) { fast_print_to(stdout, s); }
void fast_print_i64(long long v) { fast_print_i64_to(stdout, v); }
void fast_print_u64(unsigned long long v) { fast_print_u64_to(stdout, v); }
void fast_print_f64(double v) { fast_print_f64_to(stdout, v); }
void fast_print_bool(int b) { fast_print_bool_to(stdout, b); }
void fast_print_char(int c) { fast_print_char_to(stdout, c); }
void fast_print_ptr(const void *p) { fast_print_ptr_to(stdout, p); }
void fast_print_nl(void) {
    fastlang_enable_utf8_output();
    fputc('\n', stdout);
    fflush(stdout);
}

void fast_eprint_str(const char *s) { fast_print_to(stderr, s); }
void fast_eprint_i64(long long v) { fast_print_i64_to(stderr, v); }
void fast_eprint_u64(unsigned long long v) { fast_print_u64_to(stderr, v); }
void fast_eprint_f64(double v) { fast_print_f64_to(stderr, v); }
void fast_eprint_bool(int b) { fast_print_bool_to(stderr, b); }
void fast_eprint_char(int c) { fast_print_char_to(stderr, c); }
void fast_eprint_ptr(const void *p) { fast_print_ptr_to(stderr, p); }
void fast_eprint_nl(void) {
    fastlang_enable_utf8_output();
    fputc('\n', stderr);
    fflush(stderr);
}

char *fast_input(const char *prompt) {
    fastlang_enable_utf8_output();
    if (prompt && *prompt) {
        fputs(prompt, stdout);
        fflush(stdout);
    }
    char buf[4096];
    if (fgets(buf, sizeof(buf), stdin)) {
        size_t len = 0;
        while (buf[len] != '\0') len++;
        if (len > 0 && buf[len - 1] == '\n') {
            buf[len - 1] = '\0';
            len--;
        }
        if (len > 0 && buf[len - 1] == '\r') {
            buf[len - 1] = '\0';
            len--;
        }
        char *res = (char *)malloc(len + 1);
        if (res) {
            for (size_t i = 0; i <= len; i++) {
                res[i] = buf[i];
            }
        }
        return res;
    }
    static char empty[] = "";
    return empty;
}

#endif
