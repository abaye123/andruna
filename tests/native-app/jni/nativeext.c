// libnativeext.so: opened by libnativendk.so with android_dlopen_ext. Its
// constant pointers need relocations, so the library has RELRO pages.
static int value(void) { return 7; }

int (*const g_value[512])(void) = {value, value};

int nativeext_value(void) { return g_value[1](); }
