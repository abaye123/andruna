// vfork() for the Andruna guest bionic (x86_64).
//
// Replaces bionic's arch-x86_64/bionic/vfork.S, which executes the vfork
// system call. A Windows process cannot fork, so the host emulates vfork
// followed by exec or _exit (ADR 0225): __andruna_vfork returns 0 and the
// caller runs as the child on this thread and stack, until the child's
// execve starts the program as a new process or the child calls _exit;
// then the host returns from __andruna_vfork a second time, as the parent,
// with the child's pid (or -errno when the vfork failed).
//
// As in bionic's own vfork.S, the return address is kept in %rdi (the
// child reuses its stack slot), and the cached pid word of the thread
// (pthread_internal_t::cached_pid_, with the vforked_ bit) is passed to
// the host, which marks it for the child and restores it for the parent.
// See aosp/bionic/README.md.

#include <platform/bionic/tls_defines.h>
#include <private/bionic_asm.h>

ENTRY(vfork)
__BIONIC_WEAK_ASM_FOR_NATIVE_BRIDGE(vfork)
    popq    %rdi
    .cfi_adjust_cfa_offset -8
    .cfi_register %rip, %rdi
    mov     %fs:0, %rsi
    mov     (TLS_SLOT_THREAD_ID * 8)(%rsi), %rsi
    add     $20, %rsi
    call    __andruna_vfork@PLT
    pushq   %rdi
    .cfi_adjust_cfa_offset 8
    .cfi_rel_offset %rip, 0
    cmpq    $-MAX_ERRNO, %rax
    jb      1f
    negl    %eax
    movl    %eax, %edi
    call    __set_errno_internal
1:
    ret
END(vfork)
