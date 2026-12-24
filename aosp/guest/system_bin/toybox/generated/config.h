// toybox's configuration for Andruna (ADR 0268): Android's own
// (android/device/generated/config.h of external/toybox), found through the
// include path after this one, with what follows changed.
//
// - No fork (ADR 0225). toybox has a configuration for such systems: vfork
//   and execve, and a command that needs a copy of itself starts itself
//   again.
// - No SELinux (android.os.SELinux says so too): the commands that load,
//   read and set its policy and labels are left out.
// - toybox's own hashes instead of libcrypto, which every command would load
//   at its start.
#pragma once
#include_next "generated/config.h"

#undef CFG_TOYBOX_FORK
#define CFG_TOYBOX_FORK 0
#undef USE_TOYBOX_FORK
#define USE_TOYBOX_FORK(...)
#undef SKIP_TOYBOX_FORK
#define SKIP_TOYBOX_FORK(...) __VA_ARGS__

#undef CFG_TOYBOX_SELINUX
#define CFG_TOYBOX_SELINUX 0
#undef USE_TOYBOX_SELINUX
#define USE_TOYBOX_SELINUX(...)
#undef SKIP_TOYBOX_SELINUX
#define SKIP_TOYBOX_SELINUX(...) __VA_ARGS__
#undef CFG_CHCON
#define CFG_CHCON 0
#undef USE_CHCON
#define USE_CHCON(...)
#undef CFG_GETENFORCE
#define CFG_GETENFORCE 0
#undef USE_GETENFORCE
#define USE_GETENFORCE(...)
#undef CFG_LOAD_POLICY
#define CFG_LOAD_POLICY 0
#undef USE_LOAD_POLICY
#define USE_LOAD_POLICY(...)
#undef CFG_RESTORECON
#define CFG_RESTORECON 0
#undef USE_RESTORECON
#define USE_RESTORECON(...)
#undef CFG_RUNCON
#define CFG_RUNCON 0
#undef USE_RUNCON
#define USE_RUNCON(...)
#undef CFG_SETENFORCE
#define CFG_SETENFORCE 0
#undef USE_SETENFORCE
#define USE_SETENFORCE(...)

#undef CFG_TOYBOX_LIBCRYPTO
#define CFG_TOYBOX_LIBCRYPTO 0
#undef USE_TOYBOX_LIBCRYPTO
#define USE_TOYBOX_LIBCRYPTO(...)
#undef SKIP_TOYBOX_LIBCRYPTO
#define SKIP_TOYBOX_LIBCRYPTO(...) __VA_ARGS__
