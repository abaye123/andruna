// LINK: -lnsdep -ldl
// Loaded by dlext_test with the options of android_dlopen_ext. Its table
// of pointers fills whole pages of PT_GNU_RELRO.

int ns_dep_value(void);

static int values[2] = {41, 42};

enum { kPointers = 2048 };
int* const dlext_table[kPointers] = {[0 ... kPointers - 1] = &values[1]};

int dlext_id(void) { return 5; }

int dlext_dep(void) { return ns_dep_value(); }

// Every pointer of the table leads to this copy of the library's data.
int dlext_sum_ok(void) {
  for (int i = 0; i < kPointers; i++) {
    if (dlext_table[i] != &values[1] || *dlext_table[i] != 42) return 0;
  }
  return 1;
}
