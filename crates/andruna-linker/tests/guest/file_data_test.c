// File data through bionic: space for a file (posix_fallocate), data moved
// from one descriptor to another (sendfile, copy_file_range, splice), many
// buffers at an offset (preadv, pwritev), pipes with a name (mkfifo) and
// the hints. Databases, media and network libraries of apps call these;
// each is a system call of its own that the loader passes to lx.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

static int failures = 0;

#define CHECK(c)                                                             \
  do {                                                                       \
    errno = 0;                                                               \
    if (!(c)) {                                                              \
      printf("FAIL line %d: %s (errno %d)\n", __LINE__, #c, errno);          \
      failures++;                                                            \
    }                                                                        \
  } while (0)

static off_t size_of(int fd) {
  struct stat st;
  return fstat(fd, &st) == 0 ? st.st_size : -1;
}

int main(void) {
  char dir[] = "file_data_XXXXXX";
  if (!mkdtemp(dir) || chdir(dir) != 0) {
    printf("no directory: errno %d\n", errno);
    return 1;
  }
  int a = open("a", O_RDWR | O_CREAT | O_CLOEXEC, 0600);
  int b = open("b", O_RDWR | O_CREAT | O_CLOEXEC, 0600);
  CHECK(a >= 0 && b >= 0);

  // Two buffers at offset 2, then read back.
  char x[] = "abc", y[] = "defgh";
  struct iovec out[] = {{x, 3}, {y, 5}};
  CHECK(pwritev(a, out, 2, 2) == 8);
  char p[4] = {0}, q[8] = {0};
  struct iovec in[] = {{p, 3}, {q, 7}};
  CHECK(preadv(a, in, 2, 1) == 9);
  CHECK(memcmp(p, "\0ab", 3) == 0 && memcmp(q, "cdefgh", 6) == 0);
  CHECK(lseek(a, 0, SEEK_CUR) == 0);

  // A database's file gets its space.
  CHECK(posix_fallocate(b, 0, 1 << 20) == 0);
  CHECK(size_of(b) == 1 << 20);
  CHECK(posix_fallocate(b, 0, 0) == EINVAL);
  CHECK(ftruncate(b, 0) == 0);

  // From file to file, at a place and at the file's offset.
  off_t at = 2;
  CHECK(sendfile(b, a, &at, 100) == 8);
  CHECK(at == 10 && size_of(b) == 8);
  CHECK(sendfile(b, a, NULL, 100) == 10);
  CHECK(sendfile(b, a, NULL, 100) == 0);
  off64_t from = 2, to = 0;
  CHECK(copy_file_range(a, &from, b, &to, 3, 0) == 3);
  CHECK(from == 5 && to == 3);

  // Through a pipe.
  int fd[2];
  CHECK(pipe(fd) == 0);
  from = 5;
  CHECK(splice(a, &from, fd[1], NULL, 100, SPLICE_F_MOVE | SPLICE_F_MORE) == 5);
  CHECK(splice(fd[0], NULL, b, NULL, 100, SPLICE_F_MOVE) == 5);
  CHECK(splice(fd[0], NULL, b, NULL, 1, SPLICE_F_NONBLOCK) == -1 && errno == EAGAIN);
  close(fd[1]);
  CHECK(splice(fd[0], NULL, b, NULL, 1, 0) == 0);
  close(fd[0]);
  char all[32] = {0};
  CHECK(pread(b, all, sizeof all, 0) == 23);
  CHECK(memcmp(all, "abcdefgh\0\0abcdefghdefgh", 23) == 0);

  // A pipe with a name: how a database wakes its other instances.
  struct stat st;
  CHECK(mkfifo("note", 0600) == 0);
  CHECK(mkfifo("note", 0600) == -1 && errno == EEXIST);
  CHECK(stat("note", &st) == 0 && S_ISFIFO(st.st_mode));
  int n1 = open("note", O_RDWR | O_CLOEXEC);
  int n2 = open("note", O_RDWR | O_NONBLOCK | O_CLOEXEC);
  CHECK(n1 >= 0 && n2 >= 0);
  CHECK(write(n1, "x", 1) == 1);
  CHECK(read(n2, all, sizeof all) == 1 && all[0] == 'x');
  CHECK(read(n2, all, sizeof all) == -1 && errno == EAGAIN);
  close(n1);
  close(n2);
  unlink("note");
  CHECK(mknod("null", S_IFCHR | 0600, 0) == -1 && errno == EPERM);

  CHECK(posix_fadvise(b, 0, 0, POSIX_FADV_SEQUENTIAL) == 0);
  CHECK(posix_fadvise(b, 0, 0, 99) == EINVAL);
  CHECK(readahead(b, 0, 100) == 0);
  CHECK(sync_file_range(b, 0, 0, SYNC_FILE_RANGE_WRITE) == 0);
  CHECK(syncfs(b) == 0);

  close(a);
  close(b);
  unlink("a");
  unlink("b");
  chdir("..");
  rmdir(dir);
  if (failures) {
    return 1;
  }
  printf("file_data_test passed\n");
  return 0;
}
