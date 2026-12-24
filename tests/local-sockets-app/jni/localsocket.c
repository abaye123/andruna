// Named AF_UNIX sockets as native code uses them: a server that answers each
// message (serve) and a client (talk). Built as liblocalsocket.so for the
// app and, with PROGRAM, as a program that the app starts.
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static socklen_t address(const char* name, struct sockaddr_un* a) {
  memset(a, 0, sizeof(*a));
  a->sun_family = AF_UNIX;
  size_t n = strlen(name);
  if (n >= sizeof(a->sun_path)) n = sizeof(a->sun_path) - 1;
  memcpy(a->sun_path, name, n);
  if (name[0] == '@') {
    a->sun_path[0] = 0;
    return offsetof(struct sockaddr_un, sun_path) + n;
  }
  return offsetof(struct sockaddr_un, sun_path) + n + 1;
}

struct message {
  char text[200];
  int fd;  // -1 without one
  int pid;  // the sender's, 0 when not told
  struct sockaddr_un from;
  socklen_t from_len;
};

static int receive(int s, struct message* m) {
  struct iovec io = {m->text, sizeof(m->text) - 1};
  _Alignas(struct cmsghdr) char control[256];
  struct msghdr h = {
      .msg_name = &m->from,
      .msg_namelen = sizeof(m->from),
      .msg_iov = &io,
      .msg_iovlen = 1,
      .msg_control = control,
      .msg_controllen = sizeof(control),
  };
  ssize_t n = recvmsg(s, &h, MSG_CMSG_CLOEXEC);
  if (n < 0) return -1;
  m->text[n] = 0;
  m->fd = -1;
  m->pid = 0;
  m->from_len = h.msg_namelen;
  for (struct cmsghdr* c = CMSG_FIRSTHDR(&h); c != NULL; c = CMSG_NXTHDR(&h, c)) {
    if (c->cmsg_level != SOL_SOCKET) continue;
    if (c->cmsg_type == SCM_RIGHTS) {
      memcpy(&m->fd, CMSG_DATA(c), sizeof(int));
    } else if (c->cmsg_type == SCM_CREDENTIALS) {
      struct ucred u;
      memcpy(&u, CMSG_DATA(c), sizeof(u));
      m->pid = u.pid;
    }
  }
  return (int)n;
}

static ssize_t send_with(int s, const char* text, int fd) {
  struct iovec io = {(void*)text, strlen(text)};
  _Alignas(struct cmsghdr) char control[CMSG_SPACE(sizeof(int))];
  struct msghdr h = {.msg_iov = &io, .msg_iovlen = 1};
  if (fd >= 0) {
    h.msg_control = control;
    h.msg_controllen = sizeof(control);
    struct cmsghdr* c = CMSG_FIRSTHDR(&h);
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = SCM_RIGHTS;
    c->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(c), &fd, sizeof(int));
  }
  return sendmsg(s, &h, MSG_NOSIGNAL);
}

#ifndef PROGRAM
#include <jni.h>

// What this process answers to `m`.
static void answer(const struct message* m, int pid, char* out, size_t size) {
  char file[50] = "";
  if (m->fd >= 0) {
    ssize_t n = read(m->fd, file, sizeof(file) - 1);
    file[n > 0 ? n : 0] = 0;
    close(m->fd);
  }
  snprintf(out, size, "heard %s%s%s from %d", m->text, file[0] ? " and read " : "", file, pid);
}

struct server {
  int fd;
  int type;
};

// Waits with epoll, as event loops do.
static void* serve(void* arg) {
  struct server s = *(struct server*)arg;
  free(arg);
  int e = epoll_create1(EPOLL_CLOEXEC);
  struct epoll_event ev = {.events = EPOLLIN, .data.fd = s.fd};
  epoll_ctl(e, EPOLL_CTL_ADD, s.fd, &ev);
  while (1) {
    int n = epoll_wait(e, &ev, 1, -1);
    if (n < 0 && errno != EINTR) return NULL;
    if (n < 1) continue;
    struct message m;
    char out[300];
    if (s.type == SOCK_DGRAM) {
      if (receive(s.fd, &m) < 0) continue;
      answer(&m, m.pid, out, sizeof(out));
      sendto(s.fd, out, strlen(out), MSG_NOSIGNAL, (struct sockaddr*)&m.from, m.from_len);
      continue;
    }
    int c = accept4(s.fd, NULL, NULL, SOCK_CLOEXEC);
    if (c < 0) continue;
    struct ucred u = {0};
    socklen_t l = sizeof(u);
    getsockopt(c, SOL_SOCKET, SO_PEERCRED, &u, &l);
    if (receive(c, &m) >= 0) {
      answer(&m, u.pid, out, sizeof(out));
      send(c, out, strlen(out), MSG_NOSIGNAL);
    }
    close(c);
  }
}

JNIEXPORT jstring JNICALL Java_org_andruna_sockets_Native_serve(JNIEnv* env, jclass cls,
                                                               jint type, jstring jname) {
  (void)cls;
  const char* name = (*env)->GetStringUTFChars(env, jname, NULL);
  struct sockaddr_un a;
  socklen_t len = address(name, &a);
  (*env)->ReleaseStringUTFChars(env, jname, name);
  struct server* s = malloc(sizeof(*s));
  s->type = type;
  s->fd = socket(AF_UNIX, type | SOCK_CLOEXEC, 0);
  int on = 1;
  setsockopt(s->fd, SOL_SOCKET, SO_PASSCRED, &on, sizeof(on));
  if (s->fd < 0 || bind(s->fd, (struct sockaddr*)&a, len) != 0 ||
      (type != SOCK_DGRAM && listen(s->fd, 8) != 0)) {
    return (*env)->NewStringUTF(env, strerror(errno));
  }
  pthread_t t;
  int e = pthread_create(&t, NULL, serve, s);
  return e == 0 ? NULL : (*env)->NewStringUTF(env, strerror(e));
}
#endif

// Says `text` to the socket `name`, and what came of it.
static void talk(int type, const char* name, const char* text, int fd, char* out, size_t size) {
  struct sockaddr_un a;
  socklen_t len = address(name, &a);
  int s = socket(AF_UNIX, type | SOCK_CLOEXEC, 0);
  int on = 1;
  setsockopt(s, SOL_SOCKET, SO_PASSCRED, &on, sizeof(on));
  if (type == SOCK_DGRAM) {
    // Any name, for the answer.
    sa_family_t family = AF_UNIX;
    if (bind(s, (struct sockaddr*)&family, sizeof(family)) != 0) {
      snprintf(out, size, "autobind: %s", strerror(errno));
      close(s);
      return;
    }
  }
  struct message m;
  struct pollfd p = {.fd = s, .events = POLLIN};
  struct sockaddr_un there;
  socklen_t there_len = sizeof(there);
  int n = -1;
  if (connect(s, (struct sockaddr*)&a, len) != 0) {
    snprintf(out, size, "connect: %s", strerror(errno));
  } else if (getpeername(s, (struct sockaddr*)&there, &there_len) != 0 || there_len != len ||
             memcmp(&there, &a, len) != 0) {
    snprintf(out, size, "getpeername: another name of %d bytes", (int)there_len);
  } else if (send_with(s, text, fd) < 0) {
    snprintf(out, size, "sendmsg: %s", strerror(errno));
  } else if (poll(&p, 1, 20000) != 1) {
    snprintf(out, size, "no answer");
  } else if ((n = receive(s, &m)) < 0) {
    snprintf(out, size, "recvmsg: %s", strerror(errno));
  } else {
    char me[32];
    snprintf(me, sizeof(me), " from %d", getpid());
    char* at = strstr(m.text, me);
    int mine = at != NULL && at[strlen(me)] == 0;
    if (mine) *at = 0;
    snprintf(out, size, "%s; knows me %s, told its pid %s", m.text, mine ? "yes" : "no",
             m.pid > 0 && m.pid != getpid() ? "yes" : "no");
  }
  close(s);
}

#ifdef PROGRAM
int main(int argc, char** argv) {
  if (argc != 3) return 2;
  char out[400];
  talk(atoi(argv[1]), argv[2], "a program", -1, out, sizeof(out));
  puts(out);
  return 0;
}
#else
JNIEXPORT jstring JNICALL Java_org_andruna_sockets_Native_talk(JNIEnv* env, jclass cls, jint type,
                                                              jstring jname, jstring jtext,
                                                              jint fd) {
  (void)cls;
  const char* name = (*env)->GetStringUTFChars(env, jname, NULL);
  const char* text = (*env)->GetStringUTFChars(env, jtext, NULL);
  char out[400];
  talk(type, name, text, fd, out, sizeof(out));
  (*env)->ReleaseStringUTFChars(env, jname, name);
  (*env)->ReleaseStringUTFChars(env, jtext, text);
  return (*env)->NewStringUTF(env, out);
}
#endif
