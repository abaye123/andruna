// Child processes from a native program (ADR 0225), run by
// tests/child_process.rs: posix_spawn of /system/bin/getprop with its
// output on a pipe, vfork and execve of a missing program and of a file
// the app wrote, fork's honest failure, and wait's errors. Each result is
// one line on standard output.

#include <errno.h>
#include <fcntl.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/system_properties.h>
#include <sys/wait.h>
#include <unistd.h>

extern char** environ;

static int read_all(int fd, char* buf, size_t cap) {
  size_t n = 0;
  while (n < cap) {
    ssize_t k = read(fd, buf + n, cap - n);
    if (k < 0 && errno == EINTR) continue;
    if (k <= 0) break;
    n += (size_t)k;
  }
  while (n > 0 && (buf[n - 1] == '\n' || buf[n - 1] == '\r')) n--;
  buf[n] = '\0';
  return (int)n;
}

static const char* status_text(pid_t got, pid_t want, int st, char* buf, size_t cap) {
  if (got != want) {
    snprintf(buf, cap, "wait-%d-errno-%d", (int)got, errno);
  } else if (WIFEXITED(st)) {
    snprintf(buf, cap, "exit-%d", WEXITSTATUS(st));
  } else if (WIFSIGNALED(st)) {
    snprintf(buf, cap, "signal-%d", WTERMSIG(st));
  } else {
    snprintf(buf, cap, "status-%#x", st);
  }
  return buf;
}

int main(void) {
  char text[64];

  // fork cannot copy a Windows process: an honest ENOSYS.
  errno = 0;
  pid_t f = fork();
  if (f == 0) _exit(0);
  printf("fork %s\n", f == -1 && errno == ENOSYS ? "ENOSYS" : "unexpected");

  // posix_spawn with the program's output on a pipe.
  int p[2];
  if (pipe2(p, O_CLOEXEC) != 0) {
    printf("pipe failed %d\n", errno);
    return 1;
  }
  posix_spawn_file_actions_t fa;
  posix_spawn_file_actions_init(&fa);
  posix_spawn_file_actions_adddup2(&fa, p[1], 1);
  char* argv[] = {(char*)"getprop", (char*)"ro.build.version.sdk", NULL};
  pid_t pid = -1;
  int rc = posix_spawn(&pid, "/system/bin/getprop", &fa, NULL, argv, environ);
  posix_spawn_file_actions_destroy(&fa);
  close(p[1]);
  if (rc != 0) {
    printf("posix_spawn failed %d\n", rc);
    return 1;
  }
  char out[256];
  read_all(p[0], out, sizeof(out) - 1);
  close(p[0]);
  int st = 0;
  pid_t w = waitpid(pid, &st, 0);
  char mine[PROP_VALUE_MAX] = "";
  __system_property_get("ro.build.version.sdk", mine);
  printf("spawn [%s] %s\n", out, status_text(w, pid, st, text, sizeof(text)));
  printf("parent [%s]\n", mine);

  // vfork and execve of a program that does not exist: the child exits.
  pid_t v = vfork();
  if (v == 0) {
    char* a[] = {(char*)"missing", NULL};
    execve("/system/bin/no-such-program", a, environ);
    _exit(errno == ENOENT ? 127 : 126);
  }
  w = waitpid(v, &st, 0);
  printf("missing %s\n", status_text(w, v, st, text, sizeof(text)));

  // A file the app wrote may not be executed (target SDK 29 and later).
  const char* tool = "/data/local/tmp/spawn-tool";
  int fd = open(tool, O_WRONLY | O_CREAT | O_TRUNC, 0755);
  if (fd >= 0) {
    write(fd, "#!/system/bin/getprop\n", 22);
    close(fd);
    chmod(tool, 0755);
  }
  v = vfork();
  if (v == 0) {
    char* a[] = {(char*)"spawn-tool", NULL};
    execve(tool, a, environ);
    _exit(errno == EACCES ? 13 : 1);
  }
  w = waitpid(v, &st, 0);
  printf("app-file %s\n", status_text(w, v, st, text, sizeof(text)));

  // No children are left.
  errno = 0;
  w = waitpid(-1, &st, WNOHANG);
  printf("none %s\n", w == -1 && errno == ECHILD ? "ECHILD" : "unexpected");
  return 0;
}
