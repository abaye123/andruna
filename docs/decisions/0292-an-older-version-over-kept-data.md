# 0292 - An older version over the data of a newer one

**Status:** accepted, 2026-12-30: the maintainer decided to refuse the
install and to offer deleting the data, with an explanation.

## Context
A user may keep an app's data when removing the app. Installing an older
version afterwards gave it that data, and an app that cannot read a newer
database crashes at every start (issue 218). Android refuses such an install
(`INSTALL_FAILED_VERSION_DOWNGRADE`). Andruna refused an older version only
over an installed one: of kept data it did not know the version.

## Decision
- **The store notes what it keeps**: an uninstall that keeps the data writes
  the version next to the data directory (`data\.kept-<package>`), whole or
  not at all, before the package leaves the database. The note counts only
  while the package is not installed and there is data.
- **An older version is refused** with an error of its own (`KeptDataNewer`;
  an app that installs apps gets Android's downgrade status). The same or a
  newer version gets the data as before.
- **The user may delete the data**, in the same window that asks about the
  install, which says which version the data is of, what goes, that it does
  not come back, and how to keep it. The button says that data is deleted;
  "Cancel" is the one that Enter presses.
- **The answer names the data**: the request carries the version the user was
  shown. Data of another version stays and the install is refused. An app's
  request has an answer of its own for it, so a manager that did not show the
  warning cannot give it.
- **The data goes last**: after the files were verified, unpacked and
  compiled and the last moment to cancel has passed. A damaged file or a
  cancelled install deletes nothing. With the data go the app's keystore keys
  and window sizes, before the new app can start.
- **Andruna's own packages** (microG) are installed whatever was kept, as
  before: apps need them.

## Consequences
- Data kept by an Andruna before this decision has no note, so an older
  version is still installed over it.
- An Andruna from before this decision that is used in between neither
  changes nor removes the note, which may then name another version than the
  data is of.
- An install that fails after the data is deleted (the disk is full while the
  files are moved into place, or another program holds one of its files) leaves neither. The user agreed to delete it.
- Of several apps installed together by an app, none is installed when one is
  older than its kept data (quality-debt.md).
- The signer of kept data is not noted (quality-debt.md).
