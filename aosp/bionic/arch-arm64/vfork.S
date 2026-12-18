// vfork() for the Andruna guest bionic (arm64).
//
// Replaces bionic's arch-arm64/bionic/vfork.S, which executes the clone
// system call with CLONE_VM | CLONE_VFORK. A Windows process cannot fork,
// so the host emulates vfork followed by exec or _exit (ADR 0225):
// __andruna_vfork returns 0 and the caller runs as the child on this
// thread and stack, until the child's execve starts the program as a new
// process or the child calls _exit; then the host returns from
// __andruna_vfork a second time, as the parent, with the child's pid (or
// -errno when the vfork failed).
//
// The return address of vfork is passed in x2, which the host gives back
// unchanged on both returns, and the cached pid word of the thread
// (pthread_internal_t::cached_pid_, with the vforked_ bit) in x1, which the
// host marks for the child and restores for the parent. bionic's version
// also turns SME's ZA state off; the host does not use SME, so the state
// a child leaves is the parent's. See aosp/bionic/README.md.

#include <platform/bionic/tls_defines.h>
#include <private/bionic_asm.h>

ENTRY(vfork)
__BIONIC_WEAK_ASM_FOR_NATIVE_BRIDGE(vfork)
    mrs     x1, tpidr_el0
    ldr     x1, [x1, #(TLS_SLOT_THREAD_ID * 8)]
    add     x1, x1, #20
    mov     x2, x30
    bl      __andruna_vfork
    mov     x30, x2
    cmn     x0, #(MAX_ERRNO + 1)
    cneg    x0, x0, hi
    b.hi    __set_errno_internal
    ret
END(vfork)

NOTE_GNU_PROPERTY()
