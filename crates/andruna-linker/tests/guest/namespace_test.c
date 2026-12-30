// LINK: -lltdep -ldl -ldl_android
// Linker namespaces as libnativeloader uses them (tests/guest.rs prepares
// the directories): namespace_test <dirA> <dirB> <archive> <ltdep path>
//
//   dirA     libnsdup.so (libnsone.so), libnsdep.so and libnsuser.so
//   dirB     libnsdup.so (libnstwo.so) and libnsdep.so
//   archive  a zip with lib/libnsdup.so (libnsone.so) and lib/libnsdep.so,
//            stored and page aligned
//   ltdep    the path of libltdep.so in the default library path
#include <android/dlext.h>
#include <dlfcn.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

// bionic's libdl_android.so (nativeloader/dlext_namespaces.h).
struct android_namespace_t;
enum {
  ANDROID_NAMESPACE_TYPE_ISOLATED = 1,
};
extern struct android_namespace_t* android_create_namespace(
    const char* name, const char* ld_library_path, const char* default_library_path, uint64_t type,
    const char* permitted_when_isolated_path, struct android_namespace_t* parent);
extern bool android_link_namespaces(struct android_namespace_t* from,
                                    struct android_namespace_t* to, const char* shared_libs);

static int failures = 0;

#define CHECK(c)                                         \
  do {                                                   \
    if (!(c)) {                                          \
      printf("FAIL %s:%d %s\n", __FILE__, __LINE__, #c); \
      failures++;                                        \
    }                                                    \
  } while (0)

// The libraries the test libraries need from the default namespace (the
// test build links libc++ into every object).
static const char* kPublic = "libc.so:libm.so:libdl.so:libc++.so.1";

static void* open_in(struct android_namespace_t* ns, const char* name) {
  android_dlextinfo info;
  memset(&info, 0, sizeof(info));
  info.flags = ANDROID_DLEXT_USE_NAMESPACE;
  info.library_namespace = ns;
  void* h = android_dlopen_ext(name, RTLD_NOW, &info);
  if (h == NULL) printf("note: %s: %s\n", name, dlerror());
  return h;
}

static int call(void* h, const char* sym) {
  int (*f)(void) = (int (*)(void))dlsym(h, sym);
  CHECK(f != NULL);
  return f ? f() : -1;
}

static struct android_namespace_t* make(const char* name, const char* path) {
  struct android_namespace_t* ns =
      android_create_namespace(name, path, NULL, ANDROID_NAMESPACE_TYPE_ISOLATED, "", NULL);
  CHECK(ns != NULL);
  CHECK(android_link_namespaces(ns, NULL, kPublic));
  return ns;
}

int main(int argc, char** argv) {
  if (argc < 5) {
    printf("usage: namespace_test dirA dirB archive ltdep\n");
    return 2;
  }
  const char *dir_a = argv[1], *dir_b = argv[2], *zip = argv[3], *ltdep = argv[4];

  // The same name in two namespaces: two libraries, each with its own
  // dependency from its own directory.
  struct android_namespace_t* a = make("ns-a", dir_a);
  struct android_namespace_t* b = make("ns-b", dir_b);
  void* ha = open_in(a, "libnsdup.so");
  void* hb = open_in(b, "libnsdup.so");
  CHECK(ha != NULL && hb != NULL && ha != hb);
  if (ha && hb) {
    CHECK(call(ha, "ns_id") == 1);
    CHECK(call(hb, "ns_id") == 2);
    CHECK(call(ha, "ns_dep") == 77);
    CHECK(call(hb, "ns_dep") == 78);
    // The namespace's global group is the executable only: libnsone.so
    // binds ltdep_pick to its own dependency, not to libltdep.so, which
    // the executable needs.
    CHECK(call(ha, "ns_pick") == 99);
    Dl_info info;
    CHECK(dladdr(dlsym(ha, "ns_dep_value"), &info) != 0);
    CHECK(info.dli_fname != NULL && strstr(info.dli_fname, dir_a) == info.dli_fname);
    // Opening it again in the same namespace gives the same library.
    CHECK(open_in(a, "libnsdup.so") == ha);
    // dlopen called by a library of the namespace loads in its namespace.
    void* (*ns_open)(const char*) = (void* (*)(const char*))dlsym(ha, "ns_open");
    CHECK(ns_open != NULL);
    if (ns_open) {
      CHECK(ns_open("libnsdep.so") == open_in(a, "libnsdep.so"));
      CHECK(ns_open("libnsdep.so") != open_in(b, "libnsdep.so"));
      CHECK(ns_open("libltdep.so") == NULL);
    }
  }
  // The executable still binds ltdep_pick to libltdep.so.
  void* self = dlopen("libltdep.so", RTLD_NOW | RTLD_NOLOAD);
  CHECK(self != NULL);

  // A library of the default namespace that is not shared is not found;
  // its path is not accessible.
  CHECK(open_in(a, "libltdep.so") == NULL);
  CHECK(open_in(a, ltdep) == NULL);
  // Shared through a link, it is the default namespace's library.
  CHECK(android_link_namespaces(a, NULL, "libltdep.so"));
  CHECK(open_in(a, "libltdep.so") == self);
  CHECK(open_in(a, ltdep) == self);
  // A library loaded across a namespace boundary has a local group of its
  // own: libnspub.so binds ns_dep_value to its own definition, not to the
  // one of libnsdep.so, which precedes it in the group of the application's
  // library that loads it. That library binds to libnsdep.so.
  CHECK(android_link_namespaces(a, NULL, "libnspub.so"));
  void* hu = open_in(a, "libnsuser.so");
  CHECK(hu != NULL);
  if (hu) {
    CHECK(call(hu, "ns_user_dep") == 77);
    CHECK(call(hu, "ns_user_pub") == 55);
  }
  // An empty list is refused.
  CHECK(!android_link_namespaces(a, NULL, ""));

  // A namespace whose library path is inside an archive.
  char zpath[1024];
  snprintf(zpath, sizeof(zpath), "%s!/lib", zip);
  struct android_namespace_t* z = make("ns-zip", zpath);
  void* hz = open_in(z, "libnsdup.so");
  CHECK(hz != NULL);
  if (hz) {
    CHECK(hz != ha);
    CHECK(call(hz, "ns_id") == 1);
    CHECK(call(hz, "ns_dep") == 77);
    Dl_info info;
    CHECK(dladdr(dlsym(hz, "ns_id"), &info) != 0);
    CHECK(info.dli_fname != NULL && strstr(info.dli_fname, "!/lib/libnsdup.so") != NULL);
  }
  // A missing entry is not found.
  CHECK(open_in(z, "libnone.so") == NULL);

  if (failures == 0) printf("namespace_test passed\n");
  return failures == 0 ? 0 : 1;
}
