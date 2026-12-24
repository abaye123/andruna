# Contributing a fix with an agent

For an agent, and the person it works for, that found a bug in Andruna
([diagnose.md](diagnose.md)) and wants to fix it. One maintainer reviews
everything. A correct diagnosis helps more than a plausible patch.

## Before any code

1. **Look at the status line of [CLA.md](../../CLA.md).** While it says that
   no outside contribution is accepted, stop: give the diagnosis in a
   report, and do not open a pull request.
2. **There is a public report** with the diagnosis, and no open pull request
   for the same problem.
3. **You reproduced the problem**, with the steps written down.
4. **The person has read the change and can answer for it.** They accept the
   agreement, not you.

If one of these is missing, the diagnosis is the contribution.

## Read

- [AGENTS.md](../../AGENTS.md): the rules. They are binding.
- [Compatibility policy](../spec/06-compatibility-policy.md): a violation
  blocks the change, however well it works. The usual ones: a special case
  for one app's package name, a result that did not happen, a capability the
  PC does not have, an answer invented to satisfy an app's check.
- The decisions about the part you change: search
  [docs/decisions](../decisions/) for its name.
- [Build, test and CI](../spec/08-build-test-ci.md) and
  [aosp/README.md](../../aosp/README.md) for the setup.

## Work

1. Fetch the current `main`. The problem may be fixed there.
2. **Write the test first and see it fail** for the reason in the diagnosis.
   It runs the production path. No test possible: say why in the pull
   request, with the manual steps and what you saw before and after.
3. Make the smallest change that fixes the cause, for every app. No cleanup,
   renaming or formatting beside it.
4. Look for the same mistake elsewhere and report it. Do not fix it in the
   same change.
5. Run what covers the change:

   ```powershell
   cargo fmt --all --check
   cargo clippy -p <crate> --all-targets --target x86_64-pc-windows-gnullvm -- -D warnings
   cargo test -p <crate> --target x86_64-pc-windows-gnullvm
   ```

   The manager's tests are in `ui/tests` (see [ui/README.md](../../ui/README.md)).
   For Android code read "How to work" in [AGENTS.md](../../AGENTS.md) first.
   Tests of `andruna-sysd` pass without testing anything when the guest is
   missing: say so if it was.
6. Copy no code from projects with another license, and none from the app.
   Do not decompile the app.

A new decision, dependency or behavior that apps can see is the
maintainer's to decide. Describe it in the report and wait for an answer.

## The pull request

One problem, one pull request. One without a report, a reproduction or a
test is closed. Fill in the template truthfully: "not tested" is an acceptable answer, a wrong "tested" is not.
Never include a log you have not read, or files of an app.
The person opens it, after reading all of it.
