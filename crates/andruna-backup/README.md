# andruna-backup

One app's data in an encrypted file, and its restore
([ADR 0263](../../docs/decisions/0263-backup-of-an-apps-data.md)). The crate
works on files only; sysd (`crates/andruna-sysd/src/backup.rs`) decides
whether it may be done, and ends the app first.

| Module | What |
| --- | --- |
| `stream` | the encrypted file: header, Argon2id, AES-256-GCM in chunks |
| `archive` | what is in it: the description of the app, then the entries |
| `names` | which names an entry may have |
| `walk` | reads the app's data without following a link |
| `backup` | writes the file beside the target and renames it |
| `restore` | checks the whole file and builds the new data directory |
| `swap` | puts it in place, with a journal; settles what was cut off |
| `win` | the Windows calls; all `unsafe` code |

```
cargo test -p andruna-backup
ANDRUNA_FUZZ_ITERATIONS=200000 cargo test --release -p andruna-backup fuzz
ANDRUNA_BLESS=1 cargo test -p andruna-backup a_file_of_the_first_version_opens
```

The last one rewrites `tests/golden/v1.andbackup`. Do not: a file of version
1 must open for good. A change of the format is a new version.
