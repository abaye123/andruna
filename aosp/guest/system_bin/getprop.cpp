// getprop: the guest's /system/bin/getprop (ADR 0225), written for Andruna.
//
// Prints system properties as Android's getprop does: with no argument,
// every property as "[name]: [value]", sorted by name; with a name, its
// value (or DEFAULT, or an empty line when it is not set). The values are
// the property area bionic maps (/dev/__properties__, ADR 0019), read
// through bionic's own interface, so they are what the app reads itself.
// The -T and -Z options (property types and SELinux contexts) are not
// supported: there are no property contexts to report.

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/system_properties.h>

namespace {

struct Prop {
  char* name;
  char* value;
};

struct List {
  Prop* items = nullptr;
  size_t count = 0;
  size_t capacity = 0;
};

void add(void* cookie, const char* name, const char* value, uint32_t) {
  List* l = static_cast<List*>(cookie);
  if (l->count == l->capacity) {
    size_t cap = l->capacity ? l->capacity * 2 : 256;
    Prop* p = static_cast<Prop*>(realloc(l->items, cap * sizeof(Prop)));
    if (p == nullptr) return;
    l->items = p;
    l->capacity = cap;
  }
  l->items[l->count].name = strdup(name);
  l->items[l->count].value = strdup(value);
  if (l->items[l->count].name != nullptr && l->items[l->count].value != nullptr) {
    l->count++;
  }
}

void read_one(const prop_info* pi, void* cookie) {
  __system_property_read_callback(pi, add, cookie);
}

int by_name(const void* a, const void* b) {
  return strcmp(static_cast<const Prop*>(a)->name, static_cast<const Prop*>(b)->name);
}

void copy_value(void* cookie, const char*, const char* value, uint32_t) {
  char** out = static_cast<char**>(cookie);
  *out = strdup(value);
}

int usage() {
  fprintf(stderr, "usage: getprop [NAME [DEFAULT]]\n");
  return 1;
}

}  // namespace

int main(int argc, char** argv) {
  if (argc > 3) return usage();
  if (argc > 1 && argv[1][0] == '-') {
    fprintf(stderr, "getprop: option %s is not supported\n", argv[1]);
    return usage();
  }
  if (argc == 1) {
    List all;
    if (__system_property_foreach(read_one, &all) != 0) {
      fprintf(stderr, "getprop: cannot read the properties\n");
      return 1;
    }
    qsort(all.items, all.count, sizeof(Prop), by_name);
    for (size_t i = 0; i < all.count; i++) {
      printf("[%s]: [%s]\n", all.items[i].name, all.items[i].value);
    }
    return 0;
  }
  char* value = nullptr;
  const prop_info* pi = __system_property_find(argv[1]);
  if (pi != nullptr) __system_property_read_callback(pi, copy_value, &value);
  const char* shown = value != nullptr && value[0] != '\0' ? value : (argc == 3 ? argv[2] : "");
  printf("%s\n", shown);
  return 0;
}
