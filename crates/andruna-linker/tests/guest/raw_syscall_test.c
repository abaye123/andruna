// A program that executes the x86_64 `syscall` instruction itself, as
// packers, anti-tamper libraries and Go code do (ADR 0213): the loader
// traps each one, and the call must reach lx and give Linux's result.
#include <errno.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

#if defined(__x86_64__)

static long raw6(long n, long a, long b, long c, long d, long e, long f) {
  long r;
  register long r10 __asm__("r10") = d;
  register long r8 __asm__("r8") = e;
  register long r9 __asm__("r9") = f;
  __asm__ volatile("syscall"
                   : "=a"(r)
                   : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8), "r"(r9)
                   : "rcx", "r11", "memory");
  return r;
}

#define CHECK(c)                                        \
  do {                                                  \
    if (!(c)) {                                         \
      printf("FAIL line %d: %s\n", __LINE__, #c);       \
      return 1;                                         \
    }                                                   \
  } while (0)

int main(void) {
  CHECK(raw6(SYS_getpid, 0, 0, 0, 0, 0, 0) == getpid());

  // The call of report #69: an anonymous mapping gives an address.
  long p = raw6(SYS_mmap, 0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  CHECK(p > 0 && (p & 4095) == 0);
  memset((void*)p, 0x5a, 4096);
  CHECK(raw6(SYS_munmap, p, 4096, 0, 0, 0, 0) == 0);

  static const char msg[] = "raw write reached lx\n";
  fflush(stdout);
  CHECK(raw6(SYS_write, 1, (long)msg, sizeof msg - 1, 0, 0, 0) == (long)(sizeof msg - 1));

  long fd = raw6(SYS_openat, AT_FDCWD, (long)"/dev/null", O_RDONLY | O_CLOEXEC, 0, 0, 0);
  CHECK(fd >= 0);
  char buf[16];
  CHECK(raw6(SYS_read, fd, (long)buf, sizeof buf, 0, 0, 0) == 0);
  CHECK(raw6(SYS_close, fd, 0, 0, 0, 0, 0) == 0);
  CHECK(raw6(SYS_openat, AT_FDCWD, (long)"/no/such/file", O_RDONLY, 0, 0, 0) == -ENOENT);

  int word = 1;
  CHECK(raw6(SYS_futex, (long)&word, FUTEX_WAIT_PRIVATE, 0, 0, 0, 0) == -EAGAIN);
  CHECK(raw6(SYS_futex, (long)&word, FUTEX_WAKE_PRIVATE, 1, 0, 0, 0) == 0);

  printf("raw_syscall_test passed\n");
  return 0;
}

#else

int main(void) {
  printf("raw_syscall_test passed (x86_64 only)\n");
  return 0;
}

#endif
