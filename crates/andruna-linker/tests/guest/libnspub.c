// A library of the default namespace that namespace_test shares with its
// first namespace. It exports ns_dep_value, as libnsdep.so of that
// namespace does, and calls it through its PLT.

// Read at run time, so that no compiler puts the value into the caller.
static volatile int value = 55;

__attribute__((noinline)) int ns_dep_value(void) { return value; }

int nspub_value(void) { return ns_dep_value(); }
