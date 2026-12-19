// Native code that exhausts its stack (ADR 0232). As on Linux, the SIGSEGV
// handler runs on the alternate signal stack with the fault's address and
// context and may leave with siglongjmp, again and again; without a handler
// the process ends by SIGSEGV.
//
// usage: stack_overflow_test <case> (see `main`)
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <ucontext.h>
#include <unistd.h>

#define CHECK(c)                                        \
  do {                                                  \
    if (!(c)) {                                         \
      printf("FAIL line %d: %s\n", __LINE__, #c);       \
      fflush(stdout);                                   \
      _exit(1);                                         \
    }                                                   \
  } while (0)

#define ALT_SIZE (64 * 1024)

static __thread sigjmp_buf back;
static __thread char* alt;
static __thread char *stack_lo, *stack_hi;
static __thread volatile int hits;
static __thread volatile uintptr_t fault_addr, fault_sp, fault_pc, handler_sp;
static __thread volatile int fault_code;

static uintptr_t uc_sp(ucontext_t* uc) {
#if defined(__x86_64__)
  return uc->uc_mcontext.gregs[REG_RSP];
#else
  return uc->uc_mcontext.sp;
#endif
}

static uintptr_t uc_pc(ucontext_t* uc) {
#if defined(__x86_64__)
  return uc->uc_mcontext.gregs[REG_RIP];
#else
  return uc->uc_mcontext.pc;
#endif
}

static void record(siginfo_t* info, void* ctx) {
  char local;
  ucontext_t* uc = ctx;
  hits++;
  fault_addr = (uintptr_t)info->si_addr;
  fault_code = info->si_code;
  fault_sp = uc_sp(uc);
  fault_pc = uc_pc(uc);
  handler_sp = (uintptr_t)&local;
}

static void jump_handler(int sig, siginfo_t* info, void* ctx) {
  (void)sig;
  record(info, ctx);
  siglongjmp(back, 1);
}

// Leaves by returning, with the context changed to `resumed`.
static void resumed(void) { siglongjmp(back, 2); }

static void return_handler(int sig, siginfo_t* info, void* ctx) {
  (void)sig;
  record(info, ctx);
  ucontext_t* uc = ctx;
  uintptr_t sp = ((uintptr_t)stack_hi - 64 * 1024) & ~(uintptr_t)15;
#if defined(__x86_64__)
  uc->uc_mcontext.gregs[REG_RSP] = sp - 8;
  uc->uc_mcontext.gregs[REG_RIP] = (uintptr_t)resumed;
#else
  uc->uc_mcontext.sp = sp;
  uc->uc_mcontext.pc = (uintptr_t)resumed;
#endif
}

static void set_handler(void (*f)(int, siginfo_t*, void*), int flags) {
  struct sigaction sa;
  memset(&sa, 0, sizeof sa);
  sa.sa_sigaction = f;
  sa.sa_flags = SA_SIGINFO | flags;
  CHECK(sigaction(SIGSEGV, &sa, NULL) == 0);
}

static void set_alt(void) {
  alt = mmap(NULL, ALT_SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  CHECK(alt != MAP_FAILED);
  stack_t ss = {.ss_sp = alt, .ss_size = ALT_SIZE};
  CHECK(sigaltstack(&ss, NULL) == 0);
}

static void find_stack(size_t* guard) {
  pthread_attr_t a;
  void* lo;
  size_t size;
  CHECK(pthread_getattr_np(pthread_self(), &a) == 0);
  CHECK(pthread_attr_getstack(&a, &lo, &size) == 0);
  CHECK(pthread_attr_getguardsize(&a, guard) == 0);
  pthread_attr_destroy(&a);
  stack_lo = lo;
  stack_hi = stack_lo + size;
}

__attribute__((noinline)) static long recurse(long n) {
  volatile char pad[96];
  pad[n % 96] = (char)n;
  return recurse(n + 1) + pad[(n + 1) % 96];
}

// Frames of 6 KiB, whose first access can lie deep in the guard.
__attribute__((noinline)) static long recurse_big(long n) {
  volatile char pad[6 * 1024];
  pad[0] = (char)n;
  return recurse_big(n + 1) + pad[1];
}

// The permissions and extent of the mapping that holds `addr`.
static int mapping(uintptr_t addr, uintptr_t* lo, uintptr_t* hi, char perms[5]) {
  FILE* f = fopen("/proc/self/maps", "re");
  CHECK(f != NULL);
  char line[512];
  int found = 0;
  while (fgets(line, sizeof line, f)) {
    unsigned long a, b;
    char p[5];
    if (sscanf(line, "%lx-%lx %4s", &a, &b, p) == 3 && addr >= a && addr < b) {
      *lo = a;
      *hi = b;
      strcpy(perms, p);
      found = 1;
    }
  }
  fclose(f);
  return found;
}

static void overflow_once(long (*f)(long), int by_jump) {
  hits = 0;
  int r = sigsetjmp(back, 1);
  if (r == 0) {
    f(0);
    CHECK(!"the recursion returned");
  }
  CHECK(r == (by_jump ? 1 : 2));
  CHECK(hits == 1);
  CHECK(fault_code == SEGV_ACCERR || fault_code == SEGV_MAPERR);
  // The access was below the stack the thread has, in its guard.
  CHECK(fault_addr < (uintptr_t)stack_lo + 4096 * 5);
  CHECK(fault_addr > (uintptr_t)stack_lo - 64 * 1024);
  CHECK(fault_sp > fault_addr - 8 * 1024 && fault_sp < fault_addr + 16 * 1024);
  CHECK(fault_pc >= (uintptr_t)f && fault_pc < (uintptr_t)f + 512);
  CHECK(handler_sp > (uintptr_t)alt && handler_sp < (uintptr_t)alt + ALT_SIZE);
  // Back on the thread's stack, which can take the next signal there.
  stack_t now;
  CHECK(sigaltstack(NULL, &now) == 0 && !(now.ss_flags & SS_ONSTACK));
  sigset_t m;
  CHECK(sigprocmask(SIG_SETMASK, NULL, &m) == 0 && !sigismember(&m, SIGSEGV));
}

static void overflow_again_and_again(void) {
  size_t guard, guard2;
  find_stack(&guard);
  set_alt();
  uintptr_t lo = 0, hi = 0, lo2 = 0, hi2 = 0;
  char perms[5] = "", perms2[5] = "";
  int have = mapping((uintptr_t)stack_lo - 1, &lo, &hi, perms);
  for (int i = 0; i < 20; i++) {
    set_handler(jump_handler, SA_ONSTACK);
    overflow_once(recurse, 1);
    overflow_once(recurse_big, 1);
    set_handler(return_handler, SA_ONSTACK);
    overflow_once(recurse, 0);
  }
  // The guest's own view of its stack and guard did not change.
  char *lo_before = stack_lo, *hi_before = stack_hi;
  find_stack(&guard2);
  CHECK(guard2 == guard && stack_lo == lo_before && stack_hi == hi_before);
  CHECK(mapping((uintptr_t)stack_lo - 1, &lo2, &hi2, perms2) == have);
  CHECK(lo == lo2 && hi == hi2 && strcmp(perms, perms2) == 0);
}

static void* overflow_thread(void* arg) {
  overflow_again_and_again();
  return arg;
}

static void* overflow_unhandled(void* arg) {
  recurse(0);
  return arg;
}

// Reads and writes of another thread's guard are ordinary faults, and leave
// it a guard.
static void* probe_thread(void* arg) {
  set_alt();
  set_handler(jump_handler, SA_ONSTACK);
  for (int i = 0; i < 3; i++) {
    volatile char* p = (char*)arg - 1 - i * 64;
    if (sigsetjmp(back, 1) == 0) {
      *p = 1;
      CHECK(!"the guard took a write");
    }
    CHECK(fault_addr == (uintptr_t)p && fault_code == SEGV_ACCERR);
    if (sigsetjmp(back, 1) == 0) {
      (void)*p;
      CHECK(!"the guard took a read");
    }
    CHECK(fault_addr == (uintptr_t)p);
  }
  return NULL;
}

static void* guard_thread(void* arg) {
  size_t guard;
  find_stack(&guard);
  CHECK(guard > 0);
  // bionic counts the guard of a stack it allocates as a part of the stack.
  char* edge = stack_lo + guard;
  uintptr_t lo, hi;
  char perms[5];
  CHECK(mapping((uintptr_t)edge - 1, &lo, &hi, perms) && hi == (uintptr_t)edge);
  CHECK(!strcmp(perms, "---p"));
  pthread_t t;
  CHECK(pthread_create(&t, NULL, probe_thread, edge) == 0);
  CHECK(pthread_join(t, NULL) == 0);
  // The thread's own access, with plenty of stack left.
  set_alt();
  set_handler(jump_handler, SA_ONSTACK);
  for (int i = 0; i < 3; i++) {
    if (sigsetjmp(back, 1) == 0) {
      *(volatile char*)(edge - 1) = 1;
      CHECK(!"the guard took a write");
    }
    CHECK(fault_addr == (uintptr_t)edge - 1 && fault_code == SEGV_ACCERR);
  }
  overflow_once(recurse, 1);
  // The guest opens its guard itself, uses it, and closes it.
  char* page = edge - 4096;
  CHECK(mprotect(page, 4096, PROT_READ | PROT_WRITE) == 0);
  memset(page, 0x5a, 4096);
  CHECK(mprotect(page, 4096, PROT_NONE) == 0);
  overflow_once(recurse, 1);
  return arg;
}

static void in_thread(void* (*f)(void*), pthread_attr_t* a) {
  pthread_t t;
  CHECK(pthread_create(&t, a, f, NULL) == 0);
  CHECK(pthread_join(t, NULL) == 0);
}

// Calls f() with the stack pointer at `top`, as a coroutine library does.
__attribute__((noinline)) static void call_on(char* top, void (*f)(void)) {
#if defined(__x86_64__)
  __asm__ volatile(
      "movq %%rsp, %%rbx\n"
      "movq %0, %%rsp\n"
      "callq *%1\n"
      "movq %%rbx, %%rsp\n"
      :
      : "r"(top), "r"(f)
      : "rbx", "rax", "rcx", "rdx", "rsi", "rdi", "r8", "r9", "r10", "r11", "memory", "cc");
#else
  __asm__ volatile(
      "mov x19, sp\n"
      "mov sp, %0\n"
      "blr %1\n"
      "mov sp, x19\n"
      :
      : "r"(top), "r"(f)
      : "x19", "x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7", "x8", "x9", "x10", "x11", "x12",
        "x13", "x14", "x15", "x16", "x17", "x30", "memory", "cc");
#endif
}

static volatile int coroutine_runs;
static char* bad_page;

static void coroutine(void) {
  char buf[8192];
  memset(buf, 2, sizeof buf);
  sigjmp_buf outer;
  memcpy(&outer, &back, sizeof outer);
  if (sigsetjmp(back, 1) == 0) {
    *(volatile char*)bad_page = 1;
    CHECK(!"the page took a write");
  }
  CHECK(fault_addr == (uintptr_t)bad_page);
  CHECK(fault_sp < (uintptr_t)buf + sizeof buf && fault_sp > (uintptr_t)buf - 4096);
  memcpy(&back, &outer, sizeof outer);
  coroutine_runs++;
}

// Code that changes stacks by itself: faults there and overflows of the
// thread's own stack, one after the other.
static void* switching_thread(void* arg) {
  size_t guard;
  enum { SIZE = 64 * 1024 };
  find_stack(&guard);
  set_alt();
  set_handler(jump_handler, SA_ONSTACK);
  char* m = mmap(NULL, SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  bad_page = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  CHECK(m != MAP_FAILED && bad_page != MAP_FAILED);
  for (int i = 0; i < 10; i++) {
    call_on(m + SIZE, coroutine);
    CHECK(coroutine_runs == i + 1);
    overflow_once(recurse, 1);
  }
  return arg;
}

static void* small_thread(void* arg) {
  char buf[4096];
  memset(buf, 1, sizeof buf);
  return buf[17] ? arg : NULL;
}

// A stack the program allocates itself, with a guard page of its own.
static void own_stack(void* (*f)(void*)) {
  enum { SIZE = 256 * 1024, GUARD = 16 * 1024 };
  char* m = mmap(NULL, SIZE + GUARD, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  CHECK(m != MAP_FAILED);
  CHECK(mprotect(m, GUARD, PROT_NONE) == 0);
  pthread_attr_t a;
  pthread_attr_init(&a);
  CHECK(pthread_attr_setstack(&a, m + GUARD, SIZE) == 0);
  in_thread(f, &a);
  // The memory is the program's again, all of it.
  CHECK(mprotect(m, GUARD, PROT_READ | PROT_WRITE) == 0);
  memset(m, 1, SIZE + GUARD);
  in_thread(small_thread, &a);
  CHECK(munmap(m, SIZE + GUARD) == 0);
}

int main(int argc, char** argv) {
  const char* c = argc > 1 ? argv[1] : "";
  if (!strcmp(c, "main")) {
    overflow_again_and_again();
  } else if (!strcmp(c, "thread")) {
    for (int i = 0; i < 4; i++) in_thread(overflow_thread, NULL);
  } else if (!strcmp(c, "own")) {
    own_stack(overflow_thread);
  } else if (!strcmp(c, "switch")) {
    in_thread(switching_thread, NULL);
  } else if (!strcmp(c, "guard")) {
    in_thread(guard_thread, NULL);
  } else if (!strcmp(c, "unhandled-main")) {
    signal(SIGSEGV, SIG_DFL);
    recurse(0);
  } else if (!strcmp(c, "unhandled-thread")) {
    signal(SIGSEGV, SIG_DFL);
    in_thread(overflow_unhandled, NULL);
  } else if (!strcmp(c, "no-altstack")) {
    // A handler without SA_ONSTACK has no stack to run on: Linux ends the
    // process by SIGSEGV.
    set_handler(jump_handler, 0);
    recurse(0);
  } else {
    printf("unknown case\n");
    return 2;
  }
  printf("stack_overflow_test %s passed\n", c);
  return 0;
}
