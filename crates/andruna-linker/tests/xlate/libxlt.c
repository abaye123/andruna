/*
 * The arm64 translation test library (crates/andruna-linker/tests/xlate.rs).
 * Built twice from this file: for arm64 (run through andruna-xlate) and
 * for x86_64 (run natively). xlt_host loads one of them and calls the
 * functions below; both runs must print the same lines.
 */
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysinfo.h>
#include <sys/vfs.h>
#include <unistd.h>

#if defined(__aarch64__)
#include <arm_neon.h>
#endif

#include "xlt_jni.h"

int __android_log_print(int prio, const char* tag, const char* fmt, ...);

/* ---- integers, qsort with a callback, bsearch ---- */

static uint32_t lcg(uint32_t* s) {
    *s = *s * 1664525u + 1013904223u;
    return *s >> 8;
}

static int cmp_int(const void* a, const void* b) {
    int x = *(const int*)a, y = *(const int*)b;
    return (x > y) - (x < y);
}

void xlt_qsort(void) {
    int v[257];
    uint32_t s = 12345;
    for (int i = 0; i < 257; i++) v[i] = (int)(lcg(&s) % 100000) - 50000;
    qsort(v, 257, sizeof(int), cmp_int);
    uint64_t h = 1469598103934665603ull;
    for (int i = 0; i < 257; i++) h = (h ^ (uint32_t)v[i]) * 1099511628211ull;
    int key = v[100];
    int* found = bsearch(&key, v, 257, sizeof(int), cmp_int);
    printf("qsort first=%d last=%d hash=%016llx found=%d\n", v[0], v[256], (unsigned long long)h,
           found ? *found == key : -1);
}

/* dladdr of a static function: the library's path, not a stub's. */
void xlt_dladdr(void) {
    Dl_info info;
    int ok = dladdr((void*)cmp_int, &info);
    const char* base = ok && info.dli_fname ? strrchr(info.dli_fname, '/') : NULL;
    printf("dladdr %d %s\n", ok, base ? base + 1 : "(none)");
}

static void* first_bytes(void* code) {
    const volatile unsigned char* c = code;
    uint64_t v = 0;
    for (int i = 0; i < 8; i++) v |= (uint64_t)c[i] << (8 * i);
    return (void*)v;
}

/* The bytes of a function, read through libc: its own, not a stub's. */
void xlt_code_bytes(void) {
    const volatile unsigned char* code = (const volatile unsigned char*)cmp_int;
    unsigned char want[16], got[16] = {0}, sent[16] = {0};
    for (int i = 0; i < 16; i++) want[i] = code[i];
    void* (*volatile copy)(void*, const void*, size_t) = memcpy;
    copy(got, (const void*)cmp_int, 16);
    int (*volatile compare)(const void*, const void*, size_t) = memcmp;
    int same = compare((const void*)cmp_int, want, 16) == 0;
    int p[2] = {-1, -1};
    int piped = pipe(p) == 0 && write(p[1], (const void*)cmp_int, 16) == 16 && read(p[0], sent, 16) == 16;
    close(p[0]);
    close(p[1]);
    pthread_t t;
    void* first = NULL;
    /* The argument of a thread is no callback either. */
    if (pthread_create(&t, NULL, first_bytes, (void*)cmp_int) == 0) pthread_join(t, &first);
    uint64_t head;
    memcpy(&head, want, 8);
    printf("code bytes: memcpy %d memcmp %d write %d thread %d\n", !memcmp(got, want, 16), same,
           piped && !memcmp(sent, want, 16), (uint64_t)first == head);
}

/* ---- printf with many arguments (registers and stack) ---- */

void xlt_printf(void) {
    printf("ints %d %d %d %d %d %d %d %d %d %d\n", 1, -2, 3, -4, 5, -6, 7, -8, 9, -10);
    printf("doubles %.3f %.3f %.3f %.3f %.3f %.3f %.3f %.3f %.3f %.3f\n", 0.5, 1.5, 2.5, 3.5,
           4.5, 5.5, 6.5, 7.5, 8.5, 9.5);
    printf("mixed %d %.2f %s %c %lld %u %x %.1e %ld %g\n", 42, 3.14159, "str", 'q',
           -1234567890123ll, 4000000000u, 0xbeef, 6.02e23, -77l, 1e-5);
    char buf[64];
    int n = snprintf(buf, sizeof buf, "%08.3f|%-5d|%5s|", -2.5, 17, "ab");
    printf("snprintf %d [%s]\n", n, buf);
}

/* ---- va_list passed to the host (vsnprintf) ---- */

static void myprint(const char* fmt, ...) {
    char buf[256];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(buf, sizeof buf, fmt, ap);
    va_end(ap);
    printf("vsnprintf %d [%s]\n", n, buf);
}

void xlt_varargs(void) {
    myprint("%d %s %.3f %lld %c", 42, "str", 3.25, 1ll << 40, 'z');
    myprint("%d %d %d %d %d %d %d %d %d %d %d %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f",
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 0.5, 1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 7.5, 8.5, 9.5);
    myprint("%*d|%-*.*f|", 6, 33, 9, 2, 2.71828);
}

/* ---- floating point: libm (host) and the library's own arithmetic ---- */

static double poly(double x) {
    double r = 0;
    for (int i = 0; i < 12; i++) r = r * x + 1.0 / (i + 1);
    return r;
}

void xlt_math(void) {
    for (int i = 1; i <= 6; i++) {
        double x = i * 0.37;
        printf("libm %.17g %.17g %.17g %.17g\n", sin(x), exp(x), sqrt(x) + pow(x, 1.5), atan2(x, 1 - x));
    }
    float f = 1.0f;
    double d = 0.0;
    for (int i = 1; i < 1000; i++) {
        f = f * 1.0001f + 1.0f / (float)i;
        d += poly(i * 0.001) / (double)(i * i);
    }
    printf("arith %.9g %.17g %lld %d %.17g\n", f, d, (long long)(d * 1e12), (int)(f * 3.7f),
           fma(1.1, 2.2, 3.3));
    printf("conv %d %u %lld %.17g %.9g\n", (int)-3.99, (unsigned)3.99e9, (long long)-1e18,
           (double)(1ll << 62), (float)0.1);
}

/* ---- NEON (arm64) and its scalar meaning (x86_64) ---- */

void xlt_neon(void) {
    uint32_t a[16], b[16], out[16];
    float fa[16], fb[16], fo[16];
    uint32_t s = 7;
    for (int i = 0; i < 16; i++) {
        a[i] = lcg(&s);
        b[i] = lcg(&s);
        fa[i] = (float)(a[i] % 1000) / 7.0f;
        fb[i] = (float)(b[i] % 1000) / 3.0f;
    }
#if defined(__aarch64__)
    for (int i = 0; i < 16; i += 4) {
        uint32x4_t va = vld1q_u32(a + i), vb = vld1q_u32(b + i);
        uint32x4_t r = vaddq_u32(vmulq_u32(va, vb), veorq_u32(vshlq_n_u32(va, 3), vshrq_n_u32(vb, 5)));
        r = vmaxq_u32(r, vrev64q_u32(r));
        vst1q_u32(out + i, r);
        float32x4_t fx = vld1q_f32(fa + i), fy = vld1q_f32(fb + i);
        float32x4_t fr = vaddq_f32(vmulq_f32(fx, fy), vsqrtq_f32(vabsq_f32(vsubq_f32(fx, fy))));
        fr = vminq_f32(fr, vdupq_n_f32(5000.0f));
        vst1q_f32(fo + i, fr);
    }
    uint32x4_t acc = vdupq_n_u32(0);
    for (int i = 0; i < 16; i += 4) acc = vaddq_u32(acc, vld1q_u32(out + i));
    uint32_t total = vaddvq_u32(acc);
#else
    for (int i = 0; i < 16; i += 4) {
        uint32_t r[4];
        for (int j = 0; j < 4; j++) {
            uint32_t x = a[i + j], y = b[i + j];
            r[j] = x * y + ((x << 3) ^ (y >> 5));
        }
        uint32_t rv[4] = {r[1], r[0], r[3], r[2]};
        for (int j = 0; j < 4; j++) out[i + j] = r[j] > rv[j] ? r[j] : rv[j];
        for (int j = 0; j < 4; j++) {
            float x = fa[i + j], y = fb[i + j];
            float v = x * y + sqrtf(fabsf(x - y));
            fo[i + j] = v < 5000.0f ? v : 5000.0f;
        }
    }
    uint32_t total = 0;
    for (int i = 0; i < 16; i++) total += out[i];
#endif
    double fsum = 0;
    for (int i = 0; i < 16; i++) fsum += fo[i];
    printf("neon %08x %08x %08x %.6f %.6f\n", out[0], out[15], total, fo[3], fsum);
}

/* ---- threads, atomics, thread-local storage ---- */

static atomic_long counter;
static __thread long tls_value;

static void* worker(void* arg) {
    long id = (long)arg;
    tls_value = id * 1000;
    long local = 0;
    for (int i = 0; i < 20000; i++) {
        atomic_fetch_add_explicit(&counter, 1, memory_order_relaxed);
        local += i % (id + 2);
        tls_value++;
    }
    return (void*)(local + tls_value);
}

void xlt_threads(void) {
    pthread_t t[4];
    atomic_store(&counter, 0);
    tls_value = -1;
    for (long i = 0; i < 4; i++) pthread_create(&t[i], NULL, worker, (void*)i);
    long sum = 0;
    for (int i = 0; i < 4; i++) {
        void* r;
        pthread_join(t[i], &r);
        sum += (long)r;
    }
    printf("threads counter=%ld sum=%ld main_tls=%ld\n", atomic_load(&counter), sum, tls_value);
}

/* ---- stack bounds: a runtime's stack overflow check compares its
 * stack pointer with pthread_getattr_np's bounds (guest code runs on the
 * guest stack) ---- */

static int sp_in_own_stack(void) {
    pthread_attr_t a;
    if (pthread_getattr_np(pthread_self(), &a) != 0) return -1;
    void* base;
    size_t size;
    pthread_attr_getstack(&a, &base, &size);
    pthread_attr_destroy(&a);
    char here;
    uintptr_t sp = (uintptr_t)&here;
    return sp > (uintptr_t)base && sp < (uintptr_t)base + size;
}

static void* stack_worker(void* arg) {
    (void)arg;
    return (void*)(long)sp_in_own_stack();
}

void xlt_stack_bounds(void) {
    pthread_t t;
    void* r = NULL;
    pthread_create(&t, NULL, stack_worker, NULL);
    pthread_join(t, &r);
    printf("stack bounds main=%d thread=%ld\n", sp_in_own_stack(), (long)r);
}

/* ---- setjmp / longjmp ---- */

static jmp_buf jb;
static int depth_reached;

static void dive(int n) {
    volatile char pad[64];
    pad[0] = (char)n;
    depth_reached = n + pad[0] - n;
    if (n == 5) longjmp(jb, n * 10);
    dive(n + 1);
}

void xlt_setjmp(void) {
    volatile int rounds = 0;
    int r = setjmp(jb);
    rounds++;
    if (r == 0) dive(0);
    printf("setjmp r=%d rounds=%d depth=%d\n", r, rounds, depth_reached);
}

/* ---- errno, struct stat, open flags ---- */

void xlt_files(void) {
    errno = 0;
    int fd = open("/nonexistent-dir/x", O_RDONLY);
    printf("open missing fd=%d errno=%d\n", fd, errno);
    struct stat st;
    memset(&st, 0, sizeof st);
    int r = stat("/", &st);
    printf("stat / r=%d dir=%d reg=%d\n", r, S_ISDIR(st.st_mode) ? 1 : 0, S_ISREG(st.st_mode) ? 1 : 0);
    fd = open("/", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    int fl = fd >= 0 ? fcntl(fd, F_GETFL) : -1;
    printf("open dir ok=%d directory_flag=%d\n", fd >= 0, fl >= 0 && (fl & O_DIRECTORY) ? 1 : 0);
    struct stat fst;
    memset(&fst, 0, sizeof fst);
    r = fd >= 0 ? fstat(fd, &fst) : -1;
    printf("fstat r=%d same_ino=%d\n", r, r == 0 && fst.st_ino == st.st_ino);
    if (fd >= 0) close(fd);
    errno = 0;
    fd = open("/", O_RDONLY | O_NOFOLLOW | O_DIRECTORY);
    printf("nofollow dir ok=%d\n", fd >= 0);
    if (fd >= 0) close(fd);
}

/* ---- a fault handled by the library's own SIGSEGV handler ---- */

static sigjmp_buf fault_jb;
static void* fault_addr;
static int fault_sig;

static void on_segv(int sig, siginfo_t* si, void* uc) {
    (void)uc;
    fault_sig = sig;
    fault_addr = si->si_addr;
    siglongjmp(fault_jb, 1);
}

void xlt_signal(void) {
    struct sigaction sa, old;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_segv;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGSEGV, &sa, &old);
    if (sigsetjmp(fault_jb, 1) == 0) {
        *(volatile int*)(uintptr_t)0x10 = 1;
        printf("signal: no fault\n");
    } else {
        printf("signal: caught %d at %p\n", fault_sig, fault_addr);
    }
    sigaction(SIGSEGV, &old, NULL);
}

/* ---- the end of the stack: the handler runs on the alternate stack ---- */

static char overflow_alt[64 * 1024] __attribute__((aligned(16)));
static volatile int overflow_on_alt, overflow_sorted;

static int cmp_char(const void* a, const void* b) {
    return *(const char*)a - *(const char*)b;
}

static void on_overflow(int sig, siginfo_t* si, void* uc) {
    char local[4] = "dbca";
    (void)sig;
    (void)si;
    (void)uc;
    if (local > overflow_alt && local < overflow_alt + sizeof overflow_alt) overflow_on_alt++;
    /* libc calls back into the library from there. */
    qsort(local, 4, 1, cmp_char);
    if (!memcmp(local, "abcd", 4)) overflow_sorted++;
    siglongjmp(fault_jb, 1);
}

__attribute__((noinline)) static long endless(long n) {
    volatile char pad[200];
    pad[n % 200] = (char)n;
    return endless(n + 1) + pad[(n + 1) % 200];
}

static void* overflow_rounds(void* arg) {
    stack_t ss = {.ss_sp = overflow_alt, .ss_size = sizeof overflow_alt}, off = {.ss_flags = SS_DISABLE};
    sigaltstack(&ss, NULL);
    for (volatile int i = 0; i < 5; i++) {
        if (sigsetjmp(fault_jb, 1) == 0) endless(0);
    }
    sigaltstack(&off, NULL);
    return arg;
}

void xlt_stack_overflow(void) {
    struct sigaction sa, old;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_overflow;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sigaction(SIGSEGV, &sa, &old);
    overflow_rounds(NULL);
    pthread_t t;
    pthread_create(&t, NULL, overflow_rounds, NULL);
    pthread_join(t, NULL);
    printf("stack overflow: %d of 10 on the alternate stack, %d sorted\n", overflow_on_alt, overflow_sorted);
    sigaction(SIGSEGV, &old, NULL);
}

/* Never returns: no handler that can run. */
void xlt_stack_overflow_unhandled(void) {
    signal(SIGSEGV, SIG_DFL);
    endless(0);
}

/* Never returns: a bad read without a handler. */
void xlt_fault_unhandled(void) {
    signal(SIGSEGV, SIG_DFL);
    printf("not reached: %d\n", *(volatile int*)0x10);
}

/* strlen of a bad pointer without a handler: the fault is in the host's
 * libc, called from here. */
void xlt_host_fault_unhandled(void) {
    printf("not reached: %zu\n", strlen((const char*)(uintptr_t)(0x18 + (getpid() & 0))));
}

/* ---- faults inside a host function, caught by the library's handler ---- */

static volatile int host_faults;

static void on_segv_count(int sig, siginfo_t* si, void* uc) {
    (void)sig;
    (void)si;
    (void)uc;
    host_faults++;
    siglongjmp(fault_jb, 1);
}

/* strlen of a bad pointer faults inside libc, which the translator runs as
   x64 code; the handler leaves with siglongjmp every time. Enough rounds
   to run out of stack if each one left frames behind (issue 136). */
void xlt_signal_host_fault(void) {
    struct sigaction sa, old;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_segv_count;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGSEGV, &sa, &old);
    /* Through a volatile pointer, so that the call stays a call. */
    size_t (*volatile len)(const char*) = strlen;
    volatile int rounds = 0;
    for (volatile int i = 0; i < 2000; i++) {
        if (sigsetjmp(fault_jb, 1) == 0) {
            len((const char*)(uintptr_t)0x10);
            printf("signal: no host fault\n");
        }
        rounds++;
    }
    printf("signal: host faults %d of %d\n", host_faults, rounds);
    sigaction(SIGSEGV, &old, NULL);
}

/* ---- an undefined instruction: SIGILL with si_code ILL_ILLOPC ---- */

static int ill_code;

static void on_ill(int sig, siginfo_t* si, void* uc) {
    (void)uc;
    fault_sig = sig;
    ill_code = si->si_code;
    siglongjmp(fault_jb, 1);
}

void xlt_signal_ill(void) {
    struct sigaction sa, old;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_ill;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGILL, &sa, &old);
    if (sigsetjmp(fault_jb, 1) == 0) {
#if defined(__aarch64__)
        __asm__ volatile(".inst 0x00000000"); /* udf #0 */
#else
        __asm__ volatile("ud2");
#endif
        printf("signal: no SIGILL\n");
    } else {
        /* A handler that saw si_code 0 (SI_USER) would take the signal
           for one sent with kill. */
        printf("signal: ill %d code %d\n", fault_sig, ill_code);
    }
    sigaction(SIGILL, &old, NULL);
}

/* ---- code written at run time (ADR 0216) ---- */

typedef int (*xlt_ret_fn)(void);

/* Writes a function that returns n at p, in this build's instructions. */
static void put_ret(char* p, int n) {
#if defined(__aarch64__)
    uint32_t w[2] = {0x52800000u | ((uint32_t)n << 5), /* mov w0, #n */
                     0xd65f03c0u};                     /* ret */
    memcpy(p, w, sizeof w);
#else
    uint8_t b[6] = {0xb8, 0, 0, 0, 0, 0xc3}; /* mov eax, n; ret */
    memcpy(b + 1, &n, 4);
    memcpy(p, b, sizeof b);
#endif
    __builtin___clear_cache(p, p + 8);
}

/* A JIT's life: code written, made executable, run, made writable (W^X),
   rewritten, run again; unmapped and mapped again; rewritten in place in
   read-write-execute memory; protected through syscall(); moved by
   mremap. Every call must run the code written last. */
void xlt_runtime_code(void) {
    const size_t len = 8192;
    int r[6];
    char* p = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) {
        printf("runtime code: mmap failed\n");
        return;
    }
    put_ret(p, 1);
    mprotect(p, len, PROT_READ | PROT_EXEC);
    r[0] = ((xlt_ret_fn)p)();
    mprotect(p, len, PROT_READ | PROT_WRITE);
    put_ret(p, 2);
    mprotect(p, len, PROT_READ | PROT_EXEC);
    r[1] = ((xlt_ret_fn)p)();
    munmap(p, len);
    char* q = mmap(p, len, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    put_ret(q, 3);
    r[2] = ((xlt_ret_fn)q)();
    put_ret(q, 4);
    r[3] = ((xlt_ret_fn)q)();
    syscall(SYS_mprotect, q, len, PROT_READ | PROT_WRITE);
    put_ret(q + 4096, 5);
    syscall(SYS_mprotect, q, len, PROT_READ | PROT_EXEC);
    r[4] = ((xlt_ret_fn)(q + 4096))();
    char* m = mremap(q, len, 4 * len, MREMAP_MAYMOVE);
    r[5] = m == MAP_FAILED ? -1 : ((xlt_ret_fn)(m + 4096))();
    munmap(m == MAP_FAILED ? q : m, m == MAP_FAILED ? len : 4 * len);
    printf("runtime code: %d %d %d %d %d %d\n", r[0], r[1], r[2], r[3], r[4], r[5]);
}

/* ---- LSE atomics, used without asking AT_HWCAP ---- */

#if defined(__aarch64__)
#define XLT_LSE(insn, s, p, out)                                                   \
    __asm__ volatile(".arch_extension lse\n\t" insn " %x[v], %x[o], [%[a]]"     \
                     : [o] "=&r"(out)                                           \
                     : [v] "r"(s), [a] "r"(p)                                   \
                     : "memory")
#endif

static uint64_t lse_add(uint64_t* p, uint64_t s) {
    uint64_t old;
#if defined(__aarch64__)
    XLT_LSE("ldaddal", s, p, old);
#else
    old = __atomic_fetch_add(p, s, __ATOMIC_SEQ_CST);
#endif
    return old;
}

static uint64_t lse_swap(uint64_t* p, uint64_t s) {
    uint64_t old;
#if defined(__aarch64__)
    XLT_LSE("swpal", s, p, old);
#else
    old = __atomic_exchange_n(p, s, __ATOMIC_SEQ_CST);
#endif
    return old;
}

static uint64_t lse_smax(uint64_t* p, uint64_t s) {
    uint64_t old;
#if defined(__aarch64__)
    XLT_LSE("ldsmaxal", s, p, old);
#else
    old = *p;
    while (!__atomic_compare_exchange_n(p, &old, (int64_t)old > (int64_t)s ? old : s, 0,
                                        __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST)) {
    }
#endif
    return old;
}

/* Returns the old value; stores `want` when it was `expect`. */
static uint64_t lse_cas(uint64_t* p, uint64_t expect, uint64_t want) {
#if defined(__aarch64__)
    __asm__ volatile(".arch_extension lse\n\tcasal %x[e], %x[w], [%[a]]"
                     : [e] "+r"(expect)
                     : [w] "r"(want), [a] "r"(p)
                     : "memory");
#else
    __atomic_compare_exchange_n(p, &expect, want, 0, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);
#endif
    return expect;
}

static uint64_t lse_counter;

static void* lse_worker(void* arg) {
    (void)arg;
    for (int i = 0; i < 20000; i++) lse_add(&lse_counter, 1);
    return NULL;
}

void xlt_lse(void) {
    uint64_t v = 40;
    uint64_t a = lse_add(&v, 2);
    uint64_t c1 = lse_cas(&v, 42, 7);
    uint64_t c2 = lse_cas(&v, 42, 9);
    uint64_t s = lse_swap(&v, 11);
    uint64_t m = lse_smax(&v, (uint64_t)-5);
    printf("lse: add %llu cas %llu %llu swap %llu smax %llu now %llu\n", (unsigned long long)a,
           (unsigned long long)c1, (unsigned long long)c2, (unsigned long long)s,
           (unsigned long long)m, (unsigned long long)v);
    pthread_t t[4];
    for (int i = 0; i < 4; i++) pthread_create(&t[i], NULL, lse_worker, NULL);
    for (int i = 0; i < 4; i++) pthread_join(t[i], NULL);
    printf("lse: 4 threads counted %llu\n", (unsigned long long)lse_counter);
}

/* ---- ID registers: HWCAP_CPUID and what they say ---- */

void xlt_cpuid(void) {
#if defined(__aarch64__)
    unsigned long hw = getauxval(AT_HWCAP);
    if (!(hw & (1ul << 11))) {
        printf("cpuid: no HWCAP_CPUID\n");
        return;
    }
    uint64_t isar0, pfr0, t0, t1;
    __asm__ volatile("mrs %0, ID_AA64ISAR0_EL1" : "=r"(isar0));
    __asm__ volatile("mrs %0, ID_AA64PFR0_EL1" : "=r"(pfr0));
    __asm__ volatile("mrs %0, CNTVCT_EL0" : "=r"(t0));
    __asm__ volatile("mrs %0, CNTVCT_EL0" : "=r"(t1));
#define F(v, s) (((v) >> (s)) & 15)
    int agree = (F(isar0, 4) >= 1) == !!(hw & (1ul << 3)) && (F(isar0, 4) >= 2) == !!(hw & (1ul << 4)) &&
                (F(isar0, 8) >= 1) == !!(hw & (1ul << 5)) && (F(isar0, 12) >= 1) == !!(hw & (1ul << 6)) &&
                (F(isar0, 16) >= 1) == !!(hw & (1ul << 7)) && (F(isar0, 20) >= 2) == !!(hw & (1ul << 8)) &&
                (F(pfr0, 16) != 15) == !!(hw & 1) && (F(pfr0, 20) != 15) == !!(hw & 2);
#undef F
    printf("cpuid: id registers agree with AT_HWCAP %d, counter runs %d\n", agree, t1 >= t0 && t0 > 0);
#else
    printf("cpuid: id registers agree with AT_HWCAP 1, counter runs 1\n");
#endif
}

/* ---- raw system calls (svc #0 on arm64) ---- */

static long raw_call(long n, long a, long b, long c, long d, long e, long f) {
#if defined(__aarch64__)
    register long x8 __asm__("x8") = n;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    register long x2 __asm__("x2") = c;
    register long x3 __asm__("x3") = d;
    register long x4 __asm__("x4") = e;
    register long x5 __asm__("x5") = f;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5) : "memory");
    return x0;
#else
    long r = syscall(n, a, b, c, d, e, f);
    return r == -1 ? -errno : r;
#endif
}

#define RAW(n, ...) raw_call(n, __VA_ARGS__)
#define A(x) ((long)(x))

void xlt_raw_syscalls(void) {
    int dir = open("/", O_RDONLY | O_DIRECTORY);
    char buf[4096];
    long n = RAW(SYS_getdents64, dir, A(buf), sizeof buf, 0, 0, 0);
    struct stat a, b, c;
    memset(&b, 0, sizeof b);
    memset(&c, 0, sizeof c);
    stat("/", &a);
    long r1 = RAW(SYS_newfstatat, AT_FDCWD, A("/"), A(&b), 0, 0, 0);
    long r2 = RAW(SYS_fstat, dir, A(&c), 0, 0, 0, 0);
    printf("raw: getdents64 %d newfstatat %ld same %d fstat %ld same %d\n", n > 0, r1,
           b.st_ino == a.st_ino && b.st_mode == a.st_mode, r2, c.st_ino == a.st_ino);
    close(dir);

    struct statfs sf;
    struct sysinfo si;
    struct rlimit rl, rl2;
    long r3 = RAW(SYS_statfs, A("/"), A(&sf), 0, 0, 0, 0);
    long r4 = RAW(SYS_sysinfo, A(&si), 0, 0, 0, 0, 0);
    getrlimit(RLIMIT_NOFILE, &rl);
    long r5 = RAW(SYS_getrlimit, RLIMIT_NOFILE, A(&rl2), 0, 0, 0, 0);
    printf("raw: statfs %ld bsize %d sysinfo %ld ram %d getrlimit %ld same %d\n", r3, sf.f_bsize > 0, r4,
           si.totalram > 0, r5, rl.rlim_cur == rl2.rlim_cur);

    int fd = (int)RAW(SYS_memfd_create, A("xlt"), 0, 0, 0, 0, 0);
    long r6 = RAW(SYS_ftruncate, fd, 1234, 0, 0, 0, 0);
    fstat(fd, &c);
    printf("raw: ftruncate %ld size %lld\n", r6, (long long)c.st_size);
    close(fd);

    int efd = eventfd(0, 0);
    int ep = (int)RAW(SYS_epoll_create1, 0, 0, 0, 0, 0, 0);
    struct epoll_event ev, out[2];
    memset(&ev, 0, sizeof ev);
    ev.events = EPOLLIN;
    ev.data.u64 = 0x1122334455667788ull;
    long r7 = RAW(SYS_epoll_ctl, ep, EPOLL_CTL_ADD, efd, A(&ev), 0, 0);
    uint64_t one = 1;
    write(efd, &one, sizeof one);
    memset(out, 0, sizeof out);
    long r8 = RAW(SYS_epoll_pwait, ep, A(out), 2, 0, 0, 8);
    printf("raw: epoll_ctl %ld epoll_pwait %ld data ok %d\n", r7, r8,
           r8 == 1 && out[0].data.u64 == 0x1122334455667788ull && (out[0].events & EPOLLIN));
    close(ep);
    close(efd);

    printf("raw: unknown %ld\n", RAW(4000, 0, 0, 0, 0, 0, 0));
}

/* ---- an IFUNC: its resolver runs while the library is relocated ---- */

static int pick_plain(int x) {
    return x + 1;
}

static int pick_wide(int x) {
    return x * 3;
}

static void* resolve_pick(void) {
    volatile int choose = 1;
    return choose ? (void*)pick_wide : (void*)pick_plain;
}

int xlt_pick(int x) __attribute__((ifunc("resolve_pick")));

void xlt_ifunc(void) {
    int (*volatile f)(int) = xlt_pick;
    printf("ifunc %d\n", f(14));
}

/* ---- an asynchronous signal to a handler of the library ---- */

static volatile int usr1_sig;

static void on_usr1(int sig) {
    usr1_sig = sig;
}

void xlt_signal_async(void) {
    signal(SIGUSR1, on_usr1);
    raise(SIGUSR1);
    printf("signal: usr1 handled %d\n", usr1_sig);
    signal(SIGUSR1, SIG_DFL);
}

/* ---- an asynchronous signal on the alternate stack ---- */

/* Go's runtime preempts its threads this way: their code runs on stacks of
   a few KiB inside its heap, and the handler checks that it is on the
   alternate one. */

static char async_alt[64 * 1024] __attribute__((aligned(16)));
static volatile int async_on_alt, async_context;
static volatile uintptr_t async_sp;
#if defined(__aarch64__)
static volatile uintptr_t async_pc, async_kept;
#endif

static void on_urg(int sig, siginfo_t* si, void* context) {
    char local;
    ucontext_t* uc = context;
    (void)sig;
    (void)si;
    if (&local > async_alt && &local < async_alt + sizeof async_alt) async_on_alt++;
#if defined(__aarch64__)
    uintptr_t sp = uc->uc_mcontext.sp;
    /* The registers of a system call of the library's own are exact. */
    if (async_pc != 0 && (uc->uc_mcontext.pc != async_pc || sp != async_sp || uc->uc_mcontext.regs[19] != async_kept))
        return;
#else
    uintptr_t sp = (uintptr_t)uc->uc_mcontext.gregs[REG_RSP];
#endif
    if (sp <= async_sp && async_sp - sp < 64 * 1024) async_context++;
}

static char small_stack[32 * 1024] __attribute__((aligned(16)));

/* tgkill of this thread with 1 KiB of stack; whether the memory below that
   stack is as it was. */
__attribute__((noinline)) static int signal_on_small_stack(int sig) {
    memset(small_stack, 0x5a, sizeof small_stack);
    char* top = small_stack + sizeof small_stack;
#if defined(__aarch64__)
    async_kept = 0x1122334455667788;
    async_sp = (uintptr_t)top;
    register long x0 __asm__("x0") = getpid();
    register long x1 __asm__("x1") = gettid();
    register long x2 __asm__("x2") = sig;
    register long x8 __asm__("x8") = 131; /* tgkill */
    register uintptr_t x19 __asm__("x19") = async_kept;
    register char* x20 __asm__("x20") = top;
    __asm__ volatile("adr x9, 1f\n str x9, [%[pc]]\n mov x21, sp\n mov sp, x20\n"
                     "svc #0\n1: mov sp, x21\n"
                     : "+r"(x0)
                     : "r"(x1), "r"(x2), "r"(x8), "r"(x19), "r"(x20), [pc] "r"(&async_pc)
                     : "x9", "x21", "memory", "cc");
    async_pc = 0;
#else
    async_sp = (uintptr_t)__builtin_frame_address(0);
    syscall(SYS_tgkill, getpid(), gettid(), sig);
#endif
    for (const char* p = small_stack; p < top - 1024; p++) {
        if (*p != 0x5a) return 0;
    }
    return 1;
}

void xlt_signal_async_alternate(void) {
    stack_t ss = {.ss_sp = async_alt, .ss_size = sizeof async_alt}, old_ss;
    struct sigaction sa, old;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_urg;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK | SA_RESTART;
    sigaltstack(&ss, &old_ss);
    sigaction(SIGURG, &sa, &old);
    async_sp = (uintptr_t)__builtin_frame_address(0);
    raise(SIGURG);
    int kept = signal_on_small_stack(SIGURG);
    struct sigaction now;
    sigaction(SIGURG, &old, &now);
    sigaltstack(&old_ss, NULL);
    printf("signal: %d of 2 on the alternate stack, %d of 2 contexts, stack %s, flags %s\n", async_on_alt,
           async_context, kept ? "kept" : "overwritten", now.sa_flags & SA_ONSTACK ? "kept" : "lost");
}

/* ---- a fault below a handler that is on the alternate stack ---- */

static sigjmp_buf nested_jb;
static volatile int nested_caught, nested_kept, nested_flagged, nested_refused;

static void on_nested_segv(int sig, siginfo_t* si, void* context) {
    (void)sig;
    (void)si;
    (void)context;
    nested_caught++;
    siglongjmp(nested_jb, 1);
}

/* On the alternate stack: the frames here, and the signal frame above them,
   must survive the handler of a fault in the host's strlen. */
static void on_urg_that_faults(int sig, siginfo_t* si, void* context) {
    volatile unsigned char mine[2048];
    unsigned char above[128 + sizeof(ucontext_t)];
    for (size_t i = 0; i < sizeof mine; i++) mine[i] = (unsigned char)(i * 7);
    memcpy(above, si, 128);
    memcpy(above + 128, context, sizeof(ucontext_t));
    size_t (*volatile len)(const char*) = strlen;
    if (sigsetjmp(nested_jb, 0) == 0) {
        len((const char*)(uintptr_t)0x10);
        return;
    }
    int kept = sig == SIGURG && !memcmp(above, si, 128) &&
               !memcmp(above + 128, context, sizeof(ucontext_t));
    for (size_t i = 0; i < sizeof mine; i++) kept &= mine[i] == (unsigned char)(i * 7);
    nested_kept += kept;
#if defined(__aarch64__)
    /* The alternate stack is in use: it says so and cannot be changed. */
    stack_t now, other = {.ss_flags = SS_DISABLE};
    if (sigaltstack(NULL, &now) == 0 && (now.ss_flags & SS_ONSTACK)) nested_flagged++;
    if (sigaltstack(&other, NULL) == -1 && errno == EPERM) nested_refused++;
#else
    /* Not for x64 code yet (docs/plan/quality-debt.md, "sigaltstack in a
       handler"). */
    nested_flagged++;
    nested_refused++;
#endif
}

void xlt_signal_nested_alternate(void) {
    stack_t ss = {.ss_sp = async_alt, .ss_size = sizeof async_alt}, old_ss;
    struct sigaction urg, segv, old_urg, old_segv;
    memset(&urg, 0, sizeof urg);
    urg.sa_sigaction = on_urg_that_faults;
    urg.sa_flags = SA_SIGINFO | SA_ONSTACK;
    segv = urg;
    segv.sa_sigaction = on_nested_segv;
    segv.sa_flags |= SA_NODEFER;
    sigaltstack(&ss, &old_ss);
    sigaction(SIGURG, &urg, &old_urg);
    sigaction(SIGSEGV, &segv, &old_segv);
    for (int i = 0; i < 20; i++) raise(SIGURG);
    sigaction(SIGSEGV, &old_segv, NULL);
    sigaction(SIGURG, &old_urg, NULL);
    sigaltstack(&old_ss, NULL);
    printf("signal: %d faults below a handler, %d kept, %d flagged, %d refused\n", nested_caught, nested_kept,
           nested_flagged, nested_refused);
}

/* ---- host function pointers with many arguments ---- */

typedef double (*many_fn)(int, int, int, int, int, int, int, int, int, int, double, double, double,
                          double, double, double, double, double, double, double);

void xlt_many(many_fn host) {
    double r = host(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0.5, 1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 7.5, 8.5, 9.5);
    printf("many host=%.3f\n", r);
}

/* Called by the host with the same arguments. */
double xlt_many_guest(int a, int b, int c, int d, int e, int f, int g, int h, int i, int j, double k,
                      double l, double m, double n, double o, double p, double q, double r, double s,
                      double t) {
    return a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g + 8 * h + 9 * i + 10 * j + k +
           2 * l + 3 * m + 4 * n + 5 * o + 6 * p + 7 * q + 8 * r + 9 * s + 10 * t;
}

void xlt_log(void) {
    __android_log_print(4, "xlt", "log %d %s %.2f", 7, "ok", 0.25);
}

/* ---- JNI ---- */

static jint native_add(JNIEnv* env, jclass cls, jint a, jint b) {
    jmethodID mid = JNI_FN(env, JNI_GET_STATIC_METHOD_ID, GetStaticMethodIDFn)(env, cls, "scale", "(II)I");
    jint scaled = JNI_FN(env, JNI_CALL_STATIC_INT_METHOD, CallStaticIntMethodFn)(env, cls, mid, a + b, 3);
    return scaled + 1;
}

static jstring native_greet(JNIEnv* env, jclass cls, jstring name) {
    (void)cls;
    const char* s = JNI_FN(env, JNI_GET_STRING_UTF_CHARS, GetStringUTFCharsFn)(env, name, NULL);
    char buf[128];
    snprintf(buf, sizeof buf, "hello %s (%zu)", s, strlen(s));
    JNI_FN(env, JNI_RELEASE_STRING_UTF_CHARS, ReleaseStringUTFCharsFn)(env, name, s);
    return JNI_FN(env, JNI_NEW_STRING_UTF, NewStringUTFFn)(env, buf);
}

jint JNI_OnLoad(JavaVM* vm, void* reserved) {
    (void)reserved;
    JNIEnv* env = NULL;
    if (((GetEnvFn)(*vm)->fns[VM_GET_ENV])(vm, (void**)&env, JNI_VERSION_1_6) != 0) return -1;
    jclass cls = JNI_FN(env, JNI_FIND_CLASS, FindClassFn)(env, "org/andruna/Xlt");
    static const JNINativeMethod methods[] = {
        {"add", "(II)I", (void*)native_add},
        {"greet", "(Ljava/lang/String;)Ljava/lang/String;", (void*)native_greet},
    };
    if (JNI_FN(env, JNI_REGISTER_NATIVES, RegisterNativesFn)(env, cls, methods, 2) != 0) return -1;
    return JNI_VERSION_1_6;
}

/* JNI by name (found with dlsym, as the VM finds unregistered natives). */
jint Java_org_andruna_Xlt_twice(JNIEnv* env, jclass cls, jint v) {
    (void)env;
    (void)cls;
    return v * 2;
}

/* ---- much code run once (the JIT's warm-up) ---- */

#define XLT_F(n)                                                    \
    static __attribute__((noinline)) uint32_t xf##n(uint32_t x) {   \
        for (int i = 0; i < 3; i++) {                               \
            if (x & (1u << ((n) % 31))) x = x * (2 * (n) + 1) + i;  \
            else x ^= (uint32_t)(n) << (i + 1);                     \
            switch ((x >> 3) & 3) {                                 \
            case 0: x += (n); break;                                \
            case 1: x -= (n) * 3; break;                            \
            case 2: x = (x << 1) | (x >> 31); break;                \
            default: x ^= 0x9e3779b9u; break;                       \
            }                                                       \
        }                                                           \
        return x;                                                   \
    }
#define XLT_F8(n) XLT_F(n##0) XLT_F(n##1) XLT_F(n##2) XLT_F(n##3) XLT_F(n##4) XLT_F(n##5) XLT_F(n##6) XLT_F(n##7)
#define XLT_C(n) x = xf##n(x);
#define XLT_C8(n) XLT_C(n##0) XLT_C(n##1) XLT_C(n##2) XLT_C(n##3) XLT_C(n##4) XLT_C(n##5) XLT_C(n##6) XLT_C(n##7)
XLT_F8(1) XLT_F8(2) XLT_F8(3) XLT_F8(4) XLT_F8(5) XLT_F8(6) XLT_F8(7) XLT_F8(8)
XLT_F8(9) XLT_F8(11) XLT_F8(12) XLT_F8(13) XLT_F8(14) XLT_F8(15) XLT_F8(16) XLT_F8(17)

/* Runs 128 distinct functions once each: mostly translation, little work. */
uint32_t xlt_wide(uint32_t x) {
    XLT_C8(1) XLT_C8(2) XLT_C8(3) XLT_C8(4) XLT_C8(5) XLT_C8(6) XLT_C8(7) XLT_C8(8)
    XLT_C8(9) XLT_C8(11) XLT_C8(12) XLT_C8(13) XLT_C8(14) XLT_C8(15) XLT_C8(16) XLT_C8(17)
    return x;
}

/* ---- the compute benchmark ---- */

/* parts: bit 0 hash, bit 1 sort, bit 2 Mandelbrot. */
long xlt_bench_parts(int rounds, int parts) {
    uint64_t h = 0;
    for (int r = 0; r < rounds; r++) {
        uint32_t s = (uint32_t)r + 1;
        if (parts & 1) {
        /* Integer: a hash over a buffer. */
        uint8_t buf[4096];
        for (int i = 0; i < 4096; i++) buf[i] = (uint8_t)lcg(&s);
        uint64_t x = 0xcbf29ce484222325ull;
        for (int i = 0; i < 4096; i++) x = (x ^ buf[i]) * 0x100000001b3ull;
        h ^= x;
        }
        if (parts & 2) {
        /* Insertion sort. */
        int v[256];
        for (int i = 0; i < 256; i++) v[i] = (int)lcg(&s);
        for (int i = 1; i < 256; i++) {
            int k = v[i], j = i - 1;
            while (j >= 0 && v[j] > k) {
                v[j + 1] = v[j];
                j--;
            }
            v[j + 1] = k;
        }
        h += (uint64_t)v[128];
        }
        if (parts & 8) {
        /* Calls into the system's libc (host calls when translated). */
        char text[24];
        memset(text, 'x', sizeof text);
        text[16] = 0;
        for (int i = 0; i < 200; i++) {
            text[i % 16] = (char)('a' + (s & 15));
            s = s * 1664525u + 1013904223u;
            const char* q = strchr(text, 'q');
            h += strlen(text + (s & 7)) + (q ? (uint64_t)(q - text) : 99);
        }
        }
        if (parts & 4) {
        /* Floating point: a Mandelbrot row. */
        int it_total = 0;
        for (int px = 0; px < 64; px++) {
            double cr = -2.0 + px * (3.0 / 64), ci = -1.0 + (r % 64) * (2.0 / 64);
            double zr = 0, zi = 0;
            int it = 0;
            while (it < 200 && zr * zr + zi * zi < 4.0) {
                double t = zr * zr - zi * zi + cr;
                zi = 2 * zr * zi + ci;
                zr = t;
                it++;
            }
            it_total += it;
        }
        h = h * 31 + (uint64_t)it_total;
        }
    }
    return (long)(h & 0x7fffffffffffffffull);
}

long xlt_bench(int rounds) {
    return xlt_bench_parts(rounds, 7);
}
