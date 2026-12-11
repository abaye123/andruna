// LINK: -ldl
// The options of android_dlopen_ext (tests/guest.rs prepares the files):
// dlext_test <library> <archive> <offset> <relro file>
//
//   library     the path of libdlext.so; libnsdep.so is next to it
//   archive     a zip that holds libdlext.so, stored and page aligned
//   offset      where it starts in the archive
//   relro file  a path to create
#define _GNU_SOURCE
#include <android/dlext.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <link.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

static int failures = 0;

#define CHECK(c)                                         \
  do {                                                   \
    if (!(c)) {                                          \
      printf("FAIL %s:%d %s\n", __FILE__, __LINE__, #c); \
      failures++;                                        \
    }                                                    \
  } while (0)

static void* open_ext(const char* name, int flags, const android_dlextinfo* info) {
  void* h = android_dlopen_ext(name, flags, info);
  if (h == NULL) printf("note: %s: %s\n", name, dlerror());
  return h;
}

static int call(void* h, const char* sym) {
  int (*f)(void) = (int (*)(void))dlsym(h, sym);
  CHECK(f != NULL);
  return f ? f() : -1;
}

static void check_library(void* h) {
  CHECK(h != NULL);
  if (h == NULL) return;
  CHECK(call(h, "dlext_id") == 5);
  CHECK(call(h, "dlext_dep") == 77);
  CHECK(call(h, "dlext_sum_ok") == 1);
}

// Whether opening fails with a message that contains `why`.
static int fails(const char* name, const android_dlextinfo* info, const char* why) {
  void* h = android_dlopen_ext(name, RTLD_NOW, info);
  if (h != NULL) {
    dlclose(h);
    return 0;
  }
  const char* e = dlerror();
  if (e != NULL && strstr(e, why) != NULL) return 1;
  printf("note: expected \"%s\", got: %s\n", why, e ? e : "(null)");
  return 0;
}

struct find {
  uintptr_t addr;
  int count;
};

static int at_address(struct dl_phdr_info* info, size_t size, void* arg) {
  (void)size;
  struct find* f = (struct find*)arg;
  if (info->dlpi_addr == f->addr) f->count++;
  return 0;
}

static int loaded_at(const void* addr) {
  struct find f = {(uintptr_t)addr, 0};
  dl_iterate_phdr(at_address, &f);
  return f.count;
}

// The number of pages that /proc/self/maps shows from the file `path`
// between `start` and `start + size`.
static size_t pages_of(const char* path, uintptr_t start, size_t size) {
  FILE* f = fopen("/proc/self/maps", "r");
  CHECK(f != NULL);
  if (f == NULL) return 0;
  char line[1024];
  size_t n = 0;
  while (fgets(line, sizeof(line), f)) {
    unsigned long long a, b;
    if (sscanf(line, "%llx-%llx", &a, &b) != 2) continue;
    if (a >= start && b <= start + size && strstr(line, path) != NULL) n += (b - a) / 4096;
  }
  fclose(f);
  return n;
}

static void test_flags(const char* lib) {
  android_dlextinfo info;
  memset(&info, 0, sizeof(info));
  info.flags = 0x80;
  CHECK(fails(lib, &info, "invalid extended flags to android_dlopen_ext: 0x80"));
  info.flags = ANDROID_DLEXT_USE_LIBRARY_FD_OFFSET;
  CHECK(fails(lib, &info, "invalid extended flag combination"));
  info.flags = 0;
  void* h = open_ext(lib, RTLD_NOW, &info);
  check_library(h);
  if (h) dlclose(h);
}

static void test_library_fd(const char* lib, const char* zip, off64_t offset) {
  // Straight out of an archive, by descriptor and offset.
  int fd = open(zip, O_RDONLY | O_CLOEXEC);
  CHECK(fd >= 0);
  android_dlextinfo info;
  memset(&info, 0, sizeof(info));
  info.flags = ANDROID_DLEXT_USE_LIBRARY_FD | ANDROID_DLEXT_USE_LIBRARY_FD_OFFSET;
  info.library_fd = fd;
  info.library_fd_offset = offset;
  void* dep = dlopen("libnsdep.so", RTLD_NOW);
  void* h = open_ext("libany_name.so", RTLD_NOW, &info);
  check_library(h);
  // The descriptor stays the caller's, and the same bytes are the same
  // library, whatever the name.
  CHECK(fcntl(fd, F_GETFD) >= 0);
  void* again = open_ext("/another/name.so", RTLD_NOW, &info);
  CHECK(again == h);
  if (again) dlclose(again);
  // Unless the caller asks to load it again.
  info.flags |= ANDROID_DLEXT_FORCE_LOAD;
  void* forced = open_ext("/another/name.so", RTLD_NOW, &info);
  CHECK(forced != NULL && forced != h);
  check_library(forced);
  if (forced) dlclose(forced);
  // A path opened without the descriptor is another file.
  void* file = dlopen(lib, RTLD_NOW);
  CHECK(file != NULL && file != h);
  if (file) dlclose(file);
  if (h) dlclose(h);

  info.library_fd_offset = offset + 1;
  CHECK(fails("libx.so", &info, "is not page-aligned"));
  info.library_fd_offset = -4096;
  CHECK(fails("libx.so", &info, "is negative"));
  info.library_fd_offset = (off64_t)1 << 40;
  CHECK(fails("libx.so", &info, ">= file size"));
  close(fd);

  // Out of memory: a memfd with the library's bytes.
  int in = open(lib, O_RDONLY | O_CLOEXEC);
  int mem = memfd_create("dlext", MFD_CLOEXEC);
  CHECK(in >= 0 && mem >= 0);
  char buf[16384];
  ssize_t n;
  while ((n = read(in, buf, sizeof(buf))) > 0) CHECK(write(mem, buf, n) == n);
  close(in);
  memset(&info, 0, sizeof(info));
  info.flags = ANDROID_DLEXT_USE_LIBRARY_FD;
  info.library_fd = mem;
  h = open_ext("libfrom_memory.so", RTLD_NOW, &info);
  check_library(h);
  if (h) dlclose(h);
  close(mem);
  if (dep) dlclose(dep);
}

static void test_reserved(const char* lib) {
  const size_t size = 16 << 20;
  char* area = mmap(NULL, size, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  CHECK(area != MAP_FAILED);
  android_dlextinfo info;
  memset(&info, 0, sizeof(info));
  info.flags = ANDROID_DLEXT_RESERVED_ADDRESS;
  // Any page will do, whatever Windows' own alignment is.
  info.reserved_addr = area + 0x3000;
  info.reserved_size = size - 0x3000;
  void* h = open_ext(lib, RTLD_NOW, &info);
  check_library(h);
  CHECK(loaded_at(area + 0x3000) == 1);
  if (h) {
    Dl_info d;
    CHECK(dladdr(dlsym(h, "dlext_id"), &d) != 0 && d.dli_fbase == area + 0x3000);
    // The dependency is not in the reservation.
    CHECK(dladdr(dlsym(h, "ns_dep_value"), &d) != 0);
    CHECK((char*)d.dli_fbase < area || (char*)d.dli_fbase >= area + size);
    // Opened again without options, it is the library loaded there.
    void* again = dlopen(lib, RTLD_NOW);
    CHECK(again == h);
    if (again) dlclose(again);
    dlclose(h);
  }
  CHECK(loaded_at(area + 0x3000) == 0);
  // The pages are the caller's again: still reserved, and usable.
  CHECK(mmap(area + 0x3000, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1,
             0) == MAP_FAILED);
  h = open_ext(lib, RTLD_NOW, &info);
  check_library(h);
  CHECK(loaded_at(area + 0x3000) == 1);
  if (h) dlclose(h);

  // The dependencies too.
  info.flags = ANDROID_DLEXT_RESERVED_ADDRESS | ANDROID_DLEXT_RESERVED_ADDRESS_RECURSIVE;
  h = open_ext(lib, RTLD_NOW, &info);
  check_library(h);
  if (h) {
    Dl_info d;
    CHECK(dladdr(dlsym(h, "ns_dep_value"), &d) != 0);
    CHECK((char*)d.dli_fbase > area && (char*)d.dli_fbase < area + size);
    dlclose(h);
  }

  // Too small: an error, or for a hint another address.
  info.flags = ANDROID_DLEXT_RESERVED_ADDRESS;
  info.reserved_size = 4096;
  CHECK(fails(lib, &info, "reserved address space 4096 smaller than"));
  info.flags = ANDROID_DLEXT_RESERVED_ADDRESS_HINT;
  h = open_ext(lib, RTLD_NOW, &info);
  check_library(h);
  CHECK(loaded_at(area + 0x3000) == 0);
  if (h) dlclose(h);
  munmap(area, size);
}

static void test_relro(const char* lib, const char* relro) {
  const size_t size = 16 << 20;
  char* area = mmap(NULL, size, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  CHECK(area != MAP_FAILED);
  // The dependency stays loaded, so that its addresses do too.
  char dep_path[1024];
  snprintf(dep_path, sizeof(dep_path), "%s", lib);
  strcpy(strrchr(dep_path, '/') + 1, "libnsdep.so");
  void* dep = dlopen(dep_path, RTLD_NOW);
  CHECK(dep != NULL);

  android_dlextinfo info;
  memset(&info, 0, sizeof(info));
  info.reserved_addr = area;
  info.reserved_size = size;
  info.flags = ANDROID_DLEXT_RESERVED_ADDRESS | ANDROID_DLEXT_WRITE_RELRO;
  info.relro_fd = open(relro, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
  CHECK(info.relro_fd >= 0);
  void* h = open_ext(lib, RTLD_NOW, &info);
  check_library(h);
  struct stat st;
  CHECK(fstat(info.relro_fd, &st) == 0 && st.st_size >= 2048 * 8 && st.st_size % 4096 == 0);
  CHECK(pages_of(relro, (uintptr_t)area, size) >= 3);
  close(info.relro_fd);
  if (h) dlclose(h);
  CHECK(pages_of(relro, (uintptr_t)area, size) == 0);

  // At the same address the pages are the same: they come from the file.
  info.flags = ANDROID_DLEXT_RESERVED_ADDRESS | ANDROID_DLEXT_USE_RELRO;
  info.relro_fd = open(relro, O_RDONLY | O_CLOEXEC);
  CHECK(info.relro_fd >= 0);
  h = open_ext(lib, RTLD_NOW, &info);
  check_library(h);
  CHECK(pages_of(relro, (uintptr_t)area, size) >= 3);
  if (h) dlclose(h);

  // At another address they differ: the library keeps its own.
  info.reserved_addr = area + (4 << 20);
  info.reserved_size = size - (4 << 20);
  h = open_ext(lib, RTLD_NOW, &info);
  check_library(h);
  CHECK(pages_of(relro, (uintptr_t)area, size) == 0);
  if (h) dlclose(h);
  close(info.relro_fd);
  if (dep) dlclose(dep);
  munmap(area, size);
}

int main(int argc, char** argv) {
  if (argc < 5) {
    printf("usage: dlext_test library archive offset relro\n");
    return 2;
  }
  test_flags(argv[1]);
  test_library_fd(argv[1], argv[2], (off64_t)strtoll(argv[3], NULL, 10));
  test_reserved(argv[1]);
  test_relro(argv[1], argv[4]);
  if (failures == 0) printf("dlext_test passed\n");
  fflush(stdout);
  return failures != 0;
}
