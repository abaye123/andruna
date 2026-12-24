/*
 * The x86_64 host program of the arm64 translation test: loads the test
 * library given on the command line (the arm64 or the x86_64 build) and
 * runs its functions; with "bench <rounds>", times the compute benchmark.
 *
 * The JNI part uses a test double of the VM: a JNIEnv whose functions are
 * implemented here.
 */
#include <dlfcn.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include "xlt_jni.h"

/* ---- the VM test double ---- */

static struct XltJniTable jni_table;
static JNIEnv env_value = &jni_table;
static struct XltVmTable vm_table;
static JavaVM vm_value = &vm_table;
static JNINativeMethod registered[8];
static int registered_count;

static jint t_get_env(JavaVM* vm, void** out, jint version) {
    (void)vm;
    (void)version;
    *out = &env_value;
    return 0;
}

static jclass t_find_class(JNIEnv* env, const char* name) {
    (void)env;
    printf("FindClass %s\n", name);
    return (jclass)0x1234;
}

static jint t_register_natives(JNIEnv* env, jclass cls, const JNINativeMethod* m, jint n) {
    (void)env;
    printf("RegisterNatives cls=%p n=%d\n", cls, n);
    for (int i = 0; i < n && registered_count < 8; i++) {
        registered[registered_count++] = m[i];
        printf("  %s %s\n", m[i].name, m[i].signature);
    }
    return 0;
}

static jmethodID t_get_static_method_id(JNIEnv* env, jclass cls, const char* name, const char* sig) {
    (void)env;
    (void)cls;
    printf("GetStaticMethodID %s %s\n", name, sig);
    return (jmethodID)0x99;
}

/* The "Java" method scale(II)I: a * b. */
static jint t_call_static_int_method(JNIEnv* env, jclass cls, jmethodID mid, ...) {
    (void)env;
    (void)cls;
    va_list ap;
    va_start(ap, mid);
    jint a = va_arg(ap, jint);
    jint b = va_arg(ap, jint);
    va_end(ap);
    return a * b;
}

static jstring t_new_string_utf(JNIEnv* env, const char* s) {
    (void)env;
    return (jstring)strdup(s);
}

static const char* t_get_string_utf_chars(JNIEnv* env, jstring s, void* is_copy) {
    (void)env;
    (void)is_copy;
    return (const char*)s;
}

static void t_release_string_utf_chars(JNIEnv* env, jstring s, const char* c) {
    (void)env;
    (void)s;
    (void)c;
}

static void init_vm(void) {
    vm_table.fns[VM_GET_ENV] = (void*)t_get_env;
    jni_table.fns[JNI_FIND_CLASS] = (void*)t_find_class;
    jni_table.fns[JNI_REGISTER_NATIVES] = (void*)t_register_natives;
    jni_table.fns[JNI_GET_STATIC_METHOD_ID] = (void*)t_get_static_method_id;
    jni_table.fns[JNI_CALL_STATIC_INT_METHOD] = (void*)t_call_static_int_method;
    jni_table.fns[JNI_NEW_STRING_UTF] = (void*)t_new_string_utf;
    jni_table.fns[JNI_GET_STRING_UTF_CHARS] = (void*)t_get_string_utf_chars;
    jni_table.fns[JNI_RELEASE_STRING_UTF_CHARS] = (void*)t_release_string_utf_chars;
}

static void* registered_fn(const char* name) {
    for (int i = 0; i < registered_count; i++)
        if (strcmp(registered[i].name, name) == 0) return registered[i].fnPtr;
    return NULL;
}

/* ---- a host function the library calls with many arguments ---- */

static double host_many(int a, int b, int c, int d, int e, int f, int g, int h, int i, int j, double k,
                        double l, double m, double n, double o, double p, double q, double r, double s,
                        double t) {
    return a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g + 8 * h + 9 * i + 10 * j + k + 2 * l +
           3 * m + 4 * n + 5 * o + 6 * p + 7 * q + 8 * r + 9 * s + 10 * t;
}

typedef double (*many_fn)(int, int, int, int, int, int, int, int, int, int, double, double, double,
                          double, double, double, double, double, double, double);

static void* sym(void* h, const char* name) {
    void* p = dlsym(h, name);
    if (!p) {
        printf("missing %s: %s\n", name, dlerror());
        fflush(stdout);
        exit(2);
    }
    return p;
}

static double now(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec * 1e-9;
}

static double cpu_now(void) {
    struct timespec ts;
    clock_gettime(CLOCK_THREAD_CPUTIME_ID, &ts);
    return ts.tv_sec + ts.tv_nsec * 1e-9;
}

int main(int argc, char** argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc < 2) {
        printf("usage: xlt_host <lib> [bench <rounds>]\n");
        return 2;
    }
    void* h = dlopen(argv[1], RTLD_NOW);
    if (!h) {
        printf("dlopen failed: %s\n", dlerror());
        return 1;
    }
    /* "firstcall <ms>": waits (as an app does other work after loading a
     * library), then times the first call of the benchmark. */
    if (argc >= 4 && strcmp(argv[2], "firstcall") == 0) {
        uint32_t (*wide)(uint32_t) = (uint32_t (*)(uint32_t))sym(h, "xlt_wide");
        struct timespec ts = {atoi(argv[3]) / 1000, (atoi(argv[3]) % 1000) * 1000000L};
        nanosleep(&ts, NULL);
        double c0 = now();
        long r = (long)wide(7);
        double c1 = now();
        printf("firstcall result=%ld seconds=%.6f\n", r, c1 - c0);
        return 0;
    }
    if (argc >= 4 && strcmp(argv[2], "bench") == 0) {
        long (*bench)(int, int) = (long (*)(int, int))sym(h, "xlt_bench_parts");
        int rounds = atoi(argv[3]);
        int parts = argc >= 5 ? atoi(argv[4]) : 7;
        /* The first call includes translating the code it runs. */
        double c0 = now();
        bench(1, parts);
        double c1 = now();
        bench(1, parts);
        double c2 = now();
        printf("warmup first=%.6f second=%.6f\n", c1 - c0, c2 - c1);
        double t0 = now(), u0 = cpu_now();
        long r = bench(rounds, parts);
        double t1 = now(), u1 = cpu_now();
        /* cpu= is the thread's CPU time: steadier on a loaded machine. */
        printf("bench result=%ld cpu=%.6f seconds=%.6f\n", r, u1 - u0, t1 - t0);
        return 0;
    }
    if (argc > 2 && !strcmp(argv[2], "overflow")) {
        ((void (*)(void))sym(h, "xlt_stack_overflow_unhandled"))();
        return 0;
    }
    if (argc > 2 && !strcmp(argv[2], "fault")) {
        ((void (*)(void))sym(h, "xlt_fault_unhandled"))();
        return 0;
    }
    if (argc > 2 && !strcmp(argv[2], "host-fault")) {
        ((void (*)(void))sym(h, "xlt_host_fault_unhandled"))();
        return 0;
    }
    static const char* plain[] = {"xlt_qsort", "xlt_printf", "xlt_varargs", "xlt_math", "xlt_neon",
                                  "xlt_threads", "xlt_stack_bounds", "xlt_setjmp", "xlt_files", "xlt_signal", "xlt_signal_ill",
                                  "xlt_signal_async", "xlt_signal_async_alternate", "xlt_signal_nested_alternate", "xlt_signal_host_fault", "xlt_stack_overflow", "xlt_ifunc", "xlt_dladdr", "xlt_code_bytes", "xlt_log",
                                  "xlt_runtime_code", "xlt_lse", "xlt_cpuid", "xlt_raw_syscalls"};
    for (size_t i = 0; i < sizeof plain / sizeof plain[0]; i++) {
        void (*f)(void) = (void (*)(void))sym(h, plain[i]);
        f();
    }
    ((void (*)(many_fn))sym(h, "xlt_many"))(host_many);
    many_fn g = (many_fn)sym(h, "xlt_many_guest");
    printf("many guest=%.3f\n", g(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0.5, 1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 7.5, 8.5, 9.5));

    init_vm();
    jint (*onload)(JavaVM*, void*) = (jint (*)(JavaVM*, void*))sym(h, "JNI_OnLoad");
    printf("JNI_OnLoad -> %#x\n", onload(&vm_value, NULL));
    jint (*add)(JNIEnv*, jclass, jint, jint) = (jint (*)(JNIEnv*, jclass, jint, jint))registered_fn("add");
    jstring (*greet)(JNIEnv*, jclass, jstring) = (jstring (*)(JNIEnv*, jclass, jstring))registered_fn("greet");
    if (!add || !greet) {
        printf("natives not registered\n");
        return 1;
    }
    printf("add(4,5) -> %d\n", add(&env_value, (jclass)0x1234, 4, 5));
    printf("greet -> %s\n", (const char*)greet(&env_value, (jclass)0x1234, (jstring) "andruna"));
    jint (*twice)(JNIEnv*, jclass, jint) = (jint (*)(JNIEnv*, jclass, jint))sym(h, "Java_org_andruna_Xlt_twice");
    printf("twice(21) -> %d\n", twice(&env_value, (jclass)0x1234, 21));
    printf("done\n");
    return 0;
}
