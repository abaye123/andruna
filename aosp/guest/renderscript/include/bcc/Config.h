// The one setting libRSCpuRef takes from the script compiler's
// configuration (frameworks/compile/libbcc, not built; ADR 0222): the
// target triple it would pass to bcc and the linker. Andruna builds no
// script compiler, so no script reaches that code (patches/frameworks/rs);
// the value only names this build's target.

#ifndef ANDRUNA_RS_BCC_CONFIG_H
#define ANDRUNA_RS_BCC_CONFIG_H

#if defined(__aarch64__)
#define DEFAULT_TARGET_TRIPLE_STRING "aarch64-none-linux-android"
#elif defined(__x86_64__)
#define DEFAULT_TARGET_TRIPLE_STRING "x86_64-unknown-linux-android"
#else
#error "Andruna builds RenderScript for arm64 and x86_64 only"
#endif

#endif  // ANDRUNA_RS_BCC_CONFIG_H
