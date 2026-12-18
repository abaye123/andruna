// Thread creation and exit for the Andruna guest bionic.
//
// Replaces bionic's per-architecture assembler files that execute system
// calls whose semantics a Windows process cannot give directly (see
// aosp/bionic/README.md):
//
// - __bionic_clone (arch-*/bionic/__bionic_clone.S): `clone` returns twice,
//   once on a new stack. The host creates a Windows thread instead, with the
//   guest thread pointer and stack bionic prepared, and starts it in
//   bionic's own __start_thread(fn, arg). Thread clones
//   (CLONE_VM | CLONE_THREAD ...) go to the host. A process clone that
//   shares memory and suspends the caller (CLONE_VM | CLONE_VFORK, as
//   posix_spawn-like code uses it) is vfork followed by fn in the child,
//   as below; the host fails other clones with ENOSYS.
// - __bionic_clone3: fails with ENOSYS (bionic's pthread_create uses
//   __bionic_clone; clone3(2) callers get the kernel's "not supported").
// - _exit_with_stack_teardown (arch-*/bionic/_exit_with_stack_teardown.S):
//   unmaps the stack the thread is running on and exits. The host switches
//   to its own stack first.
// - vfork (arch-*/bionic/vfork.S) is replaced by aosp/bionic/arch-*/vfork.S,
//   which calls the host's __andruna_vfork (ADR 0225). fork() stays the
//   kernel's clone without CLONE_VM and fails with ENOSYS, an honest error:
//   a Windows process cannot be copied.

#include <errno.h>
#include <sched.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <unistd.h>

#include <linux/sched.h>

#include "private/bionic_defs.h"

extern "C" {

// Host functions (aosp/bionic/host_symbols.txt).
int __andruna_clone_thread(int flags, void* child_stack, pid_t* parent_tid, void* tls,
                           pid_t* child_tid, void (*entry)(int (*fn)(void*), void* arg),
                           int (*fn)(void*), void* arg);
__noreturn void __andruna_exit_with_stack_teardown(void* stack, size_t size);

// bionic (clone.cpp, __set_errno.cpp).
__LIBC_HIDDEN__ void __start_thread(int (*fn)(void*), void* arg);
__LIBC_HIDDEN__ long __set_errno_internal(int n);

__LIBC_HIDDEN__ pid_t __bionic_clone(uint32_t flags, void* child_stack, int* parent_tid, void* tls,
                                     int* child_tid, int (*fn)(void*), void* arg) {
  constexpr uint32_t kVfork = CLONE_VM | CLONE_VFORK;
  if ((flags & kVfork) == kVfork && (flags & CLONE_THREAD) == 0 && fn != nullptr) {
    // The child runs fn on this stack instead of child_stack: the caller
    // is suspended until the child executes a program or exits, so its
    // frames are not in the way (ADR 0225).
    pid_t pid = vfork();
    if (pid == 0) {
      _exit(fn(arg));
    }
    return pid;
  }
  int rc = __andruna_clone_thread(static_cast<int>(flags), child_stack, parent_tid, tls, child_tid,
                                  __start_thread, fn, arg);
  if (rc < 0 && rc >= -4095) {
    return static_cast<pid_t>(__set_errno_internal(rc));
  }
  return rc;
}

__LIBC_HIDDEN__ pid_t __bionic_clone3(clone_args*, size_t, int (*)(void*), void*) {
  errno = ENOSYS;
  return -1;
}

__LIBC_HIDDEN__ __noreturn void _exit_with_stack_teardown(void* stack, size_t size) {
  __andruna_exit_with_stack_teardown(stack, size);
}

}  // extern "C"
