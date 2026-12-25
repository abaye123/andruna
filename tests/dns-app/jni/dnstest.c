// The NDK's raw DNS queries (android/multinetwork.h) for
// crates/andruna-sysd/tests/dns_queries.rs. The names need no network:
// Windows knows localhost, and an address written as a name is itself.

#include <android/multinetwork.h>
#include <errno.h>
#include <jni.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define NETWORK(id) (((net_handle_t)(id) << 32) | 0xcafed00d)

static int readable(int fd) {
  struct pollfd p = {fd, POLLIN, 0};
  return poll(&p, 1, 60000) == 1 && (p.revents & POLLIN) != 0;
}

static int closed(int fd) {
  char b;
  return read(fd, &b, 1) == -1 && errno == EBADF;
}

// The answer of `fd` as text; its id only when it is `id`, else 0.
static void result(int fd, int id, size_t size, char* out, size_t n) {
  uint8_t answer[8192];
  int rcode = -1;
  if (fd < 0) {
    snprintf(out, n, "query %d", -fd);
    return;
  }
  const int ready = readable(fd);
  const int len = android_res_nresult(fd, &rcode, answer, size);
  if (len < 4) {
    snprintf(out, n, "ready %d error %d closed %d", ready, -len, closed(fd));
    return;
  }
  const uint8_t* a = answer + len - 4;
  snprintf(out, n, "ready %d rcode %d length %d id %d end %d.%d.%d.%d closed %d", ready, rcode,
           len, (answer[0] << 8 | answer[1]) == id ? id : 0, a[0], a[1], a[2], a[3], closed(fd));
}

JNIEXPORT jstring JNICALL Java_org_andruna_dns_MainActivity_queries(JNIEnv* env, jclass cls) {
  (void)cls;
  // localhost, class IN, type A, id 0x0102.
  static const uint8_t kQuery[] = {1, 2, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 9, 'l', 'o', 'c',
                                   'a', 'l', 'h', 'o', 's', 't', 0, 0, 1, 0, 1};
  char sent[128], small[128], first[128], second[128], broken[128], out[1024];
  result(android_res_nsend(NETWORK_UNSPECIFIED, kQuery, sizeof(kQuery), 0), 258, 8192, sent,
         sizeof(sent));
  result(android_res_nsend(NETWORK_UNSPECIFIED, kQuery, sizeof(kQuery), 0), 258, 20, small,
         sizeof(small));
  result(android_res_nsend(NETWORK_UNSPECIFIED, kQuery, sizeof(kQuery) - 1, 0), 258, 8192, broken,
         sizeof(broken));
  // Two at once; read in the other order. Their ids are random.
  const int a = android_res_nquery(NETWORK_UNSPECIFIED, "192.0.2.7", 1, 1, 0);
  const int b = android_res_nquery(NETWORK_UNSPECIFIED, "192.0.2.8", 1, 1,
                                   ANDROID_RESOLV_NO_CACHE_LOOKUP);
  result(b, -1, 8192, second, sizeof(second));
  result(a, -1, 8192, first, sizeof(first));
  const int c = android_res_nquery(NETWORK_UNSPECIFIED, "nobody-has-this-name", 1, 1, 0);
  android_res_cancel(c);
  snprintf(out, sizeof(out),
           "ndk sent %s\nndk small %s\nndk broken %s\nndk first %s\nndk second %s\n"
           "ndk canceled %d closed %d\nndk absent %d handle %d name %d",
           sent, small, broken, first, second, c >= 0, closed(c),
           android_res_nquery(NETWORK(9999), "localhost", 1, 1, 0) == -ENONET,
           android_res_nsend(1234, kQuery, sizeof(kQuery), 0) == -ENONET,
           android_res_nquery(NETWORK_UNSPECIFIED, "a..b", 1, 1, 0) == -EINVAL);
  return (*env)->NewStringUTF(env, out);
}
