# 0052 - Framework services: implemented methods, the unsupported path, counters

**Status:** accepted by the maintainer, 2026-12-01 (proposed 2026-11-28)

## Context
The services an app reaches through servicemanager have large AIDL
interfaces (IActivityManager has 276 methods at android-17.0.0_r1,
IPackageManager several hundred). The system server implements a small
part of each. The components spec requires that every service documents
which methods it implements, that an unimplemented method gives Android's
own "unsupported" behavior, and that it is counted. Java requires a
concrete class to implement every interface method, and the generated
`Stub` of interfaces with `@EnforcePermission` methods needs a
PermissionEnforcer, whose default constructor needs the process's system
context.

## Decision
- **Generated bases.** For each implemented interface,
  `java/services/tools/gen_unsupported.py` writes
  `org.andruna.server.gen.Unsupported<I>` from the `Default` class the AIDL
  compiler generates (so it matches the framework being built), read from
  the compiled `framework-classes.jar` with javap: those are the classes
  framework.jar holds, with the framework build's repairs, and the guest
  farm's `framework-java` stage ships them (not the generated sources).
  Every method throws `UnsupportedOperationException`. A service extends it and
  overrides what it implements; the constructor takes Andruna's
  PermissionEnforcer when the Stub has one.
- **The unsupported path** is Binder's own: `Coverage` lists the
  transaction codes of the methods the service class declares; for any
  other call transaction, `onTransact` counts the call and returns false.
  The caller gets `UNKNOWN_TRANSACTION`, its proxy returns the type's
  default (null, 0, false, empty), exactly as when an app calls a method a
  service of another release does not have. The generated bodies are only
  reached by calls inside the system server.
- **Counters.** Each unimplemented call is counted as
  `<service>.<method>` for the calling uid's package and sent to sysd once a
  second (`@andruna missing <package> <name> <calls>`), which adds it to
  that package's missing-function counters. Calls from uids sysd did not
  announce are counted for `android`.
- **Permissions.** Uids below 10000 hold every permission; an app holds the
  permissions andruna-pkg recorded as granted for its package. The
  enforcer of `@EnforcePermission` methods uses the same rule.
- **`input_method` belongs to andruna_inputd** (ADR 0054) when sysd runs
  it: the system server registers its own `input_method` (no input method
  installed, the same answers) only when servicemanager has none, so a
  system without the input services still answers the app's
  InputMethodManager.
- **Implemented methods** are listed in each service's class comment and in
  docs/plan/phase2/headless-activity.md. `Coverage.implemented()` lists
  them at run time.

## Consequences
- Adding a method to a service is overriding it; it is counted as
  implemented from then on.
- A method whose Android behavior is to throw (for example
  SecurityException for a missing permission) is not reproduced by the
  unsupported path; such methods must be implemented when apps reach them.
- A method that answers through a callback, or whose answer is never null
  on Android, is not covered by the unsupported path either: the app waits
  for its timeout or gets an exception inside the framework. Such a method
  is implemented with the answer Android gives a device without the feature
  (no address from `Geocoder`, no measurement in a health snapshot, one
  system route for `MediaRouter2`); `tests/services-app`'s `AnsweredCalls`
  checks them.
- Return values for void and one-way methods are what the caller expects
  anyway; for queries the default (null, 0) is what an app sees when a
  service has nothing, which the services' callers handle on Android.

## Amendment, 2026-12-23
For some queries the default is not "nothing" but a wrong fact, and the
caller has no way to tell. `StorageManager.getAllocatableBytes` said that
the disk is full, `getPackageUid` that every package (one that is not
installed too) runs as uid 0, `getTargetSdkVersion` that it targets
nothing, `isDefaultNetworkActive` that the network sleeps,
`UserManager.isUserForeground` and `isAdminUser` that the user is neither;
`WifiManager.getMaxSignalLevel` was 0, which apps divide by, and
`canPackageQuery(String, String)` read the first element of an empty
array.

- A public method whose default is such a fact is implemented, or listed in
  docs/plan/quality-debt.md, also before an app's log shows it.
- `crates/andruna-sysd/tests/answers_app.rs` asks these questions as an app
  does and compares every answer with Android's.
