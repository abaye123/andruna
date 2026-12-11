# 0201 - An app's process keeps the numbers of its standard descriptors

**Status:** proposed, 2026-12-11.

## Context
Zygote opens `/dev/null` as descriptors 0, 1 and 2 before any app code
runs, and they stay open for the life of an app. Code relies on it: 0 often
stands for "no descriptor", and a library that closes a descriptor it never
opened closes 0 without harm on a phone, where nothing else gets the number
in practice.

In issue 81 an app ended with fdsan's abort "fd 0 is owned by SocketImpl",
and another time with "double-close of file descriptor 0". Its session
recorder copies the window with `PixelCopy`. HWUI asks the window for its
last queued buffer and its fence, and closes the fence also when the window
answers an error; Andruna's window answered `EINVAL` and did not write the
fence, so HWUI closed whatever number was on its stack, often 0. The next
socket got that number, and the next copy closed it.

That is fixed where it happened (the window now answers "no buffer, no
fence"), but the same shape can exist in any library. Descriptor 0 was also
not `/dev/null`, but the input of the hidden console Windows gives the
process, where a read waits forever.

## Decision
In the processes sysd starts for apps and for the system server:
- Descriptor 0 is `/dev/null` (the system server keeps sysd's control pipe).
  1 and 2 stay sysd's log.
- `open`, `socket`, `dup`, a descriptor received in a message and every
  other call that picks a number never pick one below 3, also after 0, 1 or
  2 was closed. `dup2` and `dup3` to the number itself work as on Linux.
- A close of a standard descriptor is written to the log with the stack of
  the closer (at most four per process), since no abort follows now that
  would name it.

Command line programs (`andruna-elf`) keep Linux' rule, the lowest free
number: shells and tools depend on it.

## Consequences
- An app that closes descriptor 0 by mistake goes on as on a phone, and its
  next log names the code.
- A program in an app's process that closes 0 and opens a file to get the
  number 0, instead of `dup2`, does not get it. No Android app code is known
  to do so.
- After a close the number is empty (`EBADF`); Andruna does not open
  `/dev/null` there again, so a wrong second close is seen as such.

## Alternatives
- Refuse to close 0 to 2: `close` would claim a success that did not happen,
  or fail where Android does not.
- Refill the number with `/dev/null` after a close: a later close by the same
  code would succeed and hide the mistake, and fdsan's owner tag of the
  closed descriptor would be wrong for the new one.
