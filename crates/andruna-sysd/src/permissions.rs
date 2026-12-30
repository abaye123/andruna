//! Runtime permissions (ADR 0134): sysd asks the user and keeps the answer.
//!
//! [`request`] answers an app's `requestPermissions` (the system server
//! forwards it over the broker channel): as Android's permission
//! controller does, a permission the app does not request in its manifest
//! is denied, one it holds is granted without a question, one the user
//! denied twice is denied without a question ("don't ask again"), and the
//! rest are asked for with one dialog per permission group (shown by the
//! manager, ADR 0070). A grant of a group's permission grants the group's
//! other requested permissions without asking. "Only this time" lasts
//! until the app's process ends ([`end_once`]).
//!
//! [`may_use`] is the check of what sysd brokers (the microphone,
//! location): an app targeting API 23 or later must hold the permission;
//! an app below API 23 holds it from install, as on Android, and sysd asks
//! the user once, at its first use, with the same dialog (ADR 0134).
//!
//! Location (ADR 0136): the dialog of the location group carries what
//! Windows can tell about the PC's position ([`Note`]), so the manager can
//! offer to choose a location by hand. Precise location does not follow a
//! grant of approximate location without a question (Android asks to
//! upgrade). The location, the microphone and the camera are for an app in
//! use (ADR 0248); location all the time is a question and a switch of its
//! own, asked only once the user allowed the location for good.
//!
//! The answers are stored in the package database (andruna-pkg's
//! `RuntimeState`); the caller announces the package's new permission
//! list to the system server.

use std::time::Duration;

use andruna_ipc::{
    DialogBody, ErrorCode, PermissionDialog, PermissionSetting, PermissionState, Response,
    WindowsLocation, choice, is_valid_package_name,
};
use andruna_pkg::permissions as rt;
use andruna_pkg::permissions::Rule;

use crate::apps::store::{PackageStore, RuntimeInfo};
use crate::dialogs::{Dialogs, RequestError};
use crate::server::Context;
use crate::supervisor::Failure;
use crate::{info, warn};

/// The microphone's permission (sysd brokers capture, ADR 0134).
pub const RECORD_AUDIO: &str = "android.permission.RECORD_AUDIO";

/// The camera's permission (sysd brokers cameras, ADR 0151).
pub const CAMERA: &str = "android.permission.CAMERA";

/// How long a permission dialog may wait for the user.
pub const DIALOG_TIMEOUT: Duration = Duration::from_secs(600);

/// What the dialog of a permission group says about the PC's position,
/// for (package, group): [`WindowsLocation::Unknown`] for every group but
/// location and, when Windows turns them off, contacts (ADR 0231).
pub type Note<'a> = &'a dyn Fn(&str, &str) -> WindowsLocation;

/// The [`Note`] of a sysd without location: nothing to say.
pub fn no_note(_: &str, _: &str) -> WindowsLocation {
    WindowsLocation::Unknown
}

/// The user's answer to one dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Allow,
    AllowOnce,
    Deny,
    /// Closed without an answer, or no manager could show it: not granted,
    /// and not counted as a denial.
    None,
}

fn ask(
    dialogs: &Dialogs,
    package: &str,
    group: &str,
    permissions: Vec<String>,
    one_time: bool,
    note: Note<'_>,
    timeout: Duration,
) -> Answer {
    let body = DialogBody::Permission(PermissionDialog {
        group: group.to_string(),
        permissions,
        one_time,
        windows_location: note(package, group),
    });
    match dialogs.request(package, body, timeout) {
        Ok(o) => {
            let a = match o.choice {
                choice::ALLOW => Answer::Allow,
                choice::ALLOW_ONCE if one_time => Answer::AllowOnce,
                choice::DENY => Answer::Deny,
                _ => Answer::None,
            };
            info!(
                "permission_answered",
                package = package,
                group = group,
                answer = format!("{a:?}")
            );
            a
        }
        Err(e) => {
            let why = match e {
                RequestError::NoHost => "no manager took the dialog",
                RequestError::TimedOut => "not answered in time",
                RequestError::Stopped => "sysd is stopping",
                RequestError::Withdrawn => "the app process ended",
            };
            warn!(
                "permission_not_asked",
                package = package,
                group = group,
                reason = why
            );
            Answer::None
        }
    }
}

/// Stores `answer` for `names`; whether anything was stored.
fn record(store: &dyn PackageStore, package: &str, names: &[String], answer: Answer) -> bool {
    if answer == Answer::None || names.is_empty() {
        return false;
    }
    let r = store.update_runtime(package, &mut |s| {
        for n in names {
            match answer {
                Answer::Allow => s.grant(n, false),
                Answer::AllowOnce => s.grant(n, true),
                Answer::Deny => s.deny(n),
                Answer::None => {}
            }
        }
        true
    });
    if let Err(e) = r {
        warn!("permission_not_stored", package = package, error = e);
        return false;
    }
    true
}

/// Whether the package holds `name` now (no question). A special app
/// access is held only by an app targeting an API level below 23, and not
/// all of them (`RuntimeInfo::refused`); else see [`allowed`].
fn holds(info: &RuntimeInfo, name: &str) -> bool {
    if !info.requested.iter().any(|p| p == name) || info.refused.iter().any(|p| p == name) {
        return false;
    }
    // Android gives this permission to every app that requests it; what it
    // guards follows the app op alone (ADR 0237).
    if name == rt::USE_FULL_SCREEN_INTENT {
        return false;
    }
    if name == rt::BACKGROUND_LOCATION && !locates(info) {
        return false;
    }
    match rule(info, name) {
        Rule::Install => true,
        Rule::UntilRefused => info.state.not_refused(name),
        Rule::Ask => info.state.is_granted(name),
        Rule::Never => false,
    }
}

/// Whether the package holds a location permission.
fn locates(info: &RuntimeInfo) -> bool {
    holds(info, rt::FINE_LOCATION) || holds(info, rt::COARSE_LOCATION)
}

/// Whether the user may allow the package the location all the time: it holds
/// the location, and not only this time.
fn may_locate_always(info: &RuntimeInfo) -> bool {
    [rt::FINE_LOCATION, rt::COARSE_LOCATION]
        .iter()
        .any(|p| holds(info, p) && !info.state.once.iter().any(|o| o == p))
}

/// Whether `package` may have the location while it is not in use (ADR
/// 0248).
pub fn locates_always(store: &dyn PackageStore, package: &str) -> bool {
    match store.runtime(package) {
        Some(info) => holds(&info, rt::BACKGROUND_LOCATION),
        None => store
            .get(package)
            .ok()
            .flatten()
            .is_some_and(|p| p.permissions.iter().any(|p| p == rt::BACKGROUND_LOCATION)),
    }
}

/// How the package comes to hold `name` ([`rt::rule_for`]).
fn rule(info: &RuntimeInfo, name: &str) -> Rule {
    let declared = info.declared.iter().any(|d| d == name);
    let implied = info.local_network_implied;
    rt::rule_for(info.target_sdk, info.own, declared, implied, name)
}

/// The group the user is asked about for the runtime permission `name`: its
/// permission group, or the permission itself when a package declares it
/// (ADR 0196). None for a permission nobody asks about.
fn group_of<'a>(info: &RuntimeInfo, name: &'a str) -> Option<&'a str> {
    match rt::runtime(name) {
        Some(p) => Some(p.group),
        None => info.declared.iter().any(|d| d == name).then_some(name),
    }
}

/// Whether the package may be asked for `name`: it requests it, or `name`
/// is the access to install apps and the app is older than API 26 (ADR
/// 0211).
fn requests(info: &RuntimeInfo, name: &str) -> bool {
    rt::requests_access(&info.requested, info.target_sdk, name)
}

/// Whether `name` is granted for a request's result: held, or a special
/// app access whose app op the user allowed.
fn allowed(info: &RuntimeInfo, name: &str) -> bool {
    match rt::special(name) {
        Some(s) if requests(info, name) && info.state.op_allowed(s.op) => true,
        _ => holds(info, name),
    }
}

/// The outcome of [`request`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Requested {
    /// Whether each permission asked for is granted, in order.
    pub results: Vec<bool>,
    /// Whether the stored state changed (announce the package again).
    pub changed: bool,
}

/// How often the user refused `package` the local network.
pub fn local_network_refusals(store: &dyn PackageStore, package: &str) -> u32 {
    store
        .runtime(package)
        .map_or(0, |i| i.state.denials(rt::LOCAL_NETWORK))
}

/// [`request`] after a wait that began when the local network had been
/// refused `refusals` times: refused since, by the question of a connection,
/// it is not asked for once more right after.
pub fn request_after(
    store: &dyn PackageStore,
    dialogs: &Dialogs,
    package: &str,
    asked: &[String],
    refusals: u32,
    note: Note<'_>,
    timeout: Duration,
) -> Requested {
    if local_network_refusals(store, package) <= refusals {
        return request(store, dialogs, package, asked, note, timeout);
    }
    let rest: Vec<String> = asked
        .iter()
        .filter(|p| *p != rt::LOCAL_NETWORK)
        .cloned()
        .collect();
    let r = request(store, dialogs, package, &rest, note, timeout);
    let mut results = r.results.into_iter();
    Requested {
        results: asked
            .iter()
            .map(|p| p != rt::LOCAL_NETWORK && results.next().unwrap_or(false))
            .collect(),
        changed: r.changed,
    }
}

/// Answers `requestPermissions` for `package` (see the module
/// documentation).
pub fn request(
    store: &dyn PackageStore,
    dialogs: &Dialogs,
    package: &str,
    asked: &[String],
    note: Note<'_>,
    timeout: Duration,
) -> Requested {
    let Some(mut info) = store.runtime(package) else {
        // A hand-installed record: what it lists is granted.
        let listed = store
            .get(package)
            .ok()
            .flatten()
            .map(|p| p.permissions)
            .unwrap_or_default();
        return Requested {
            results: asked
                .iter()
                .map(|p| listed.contains(p) && rt::special(p).is_none())
                .collect(),
            changed: false,
        };
    };
    let mut changed = false;
    // Special app accesses (all files access) the user has not allowed:
    // one dialog each, as Android's settings page asks for one app op.
    let mut specials: Vec<&'static rt::SpecialAccess> = Vec::new();
    // The groups to ask, in the order of their first permission.
    let mut groups: Vec<(&str, Vec<String>)> = Vec::new();
    for name in asked {
        if holds(&info, name) || !requests(&info, name) {
            continue;
        }
        if let Some(sp) = rt::special(name) {
            if !info.state.op_allowed(sp.op) && !specials.contains(&sp) {
                specials.push(sp);
            }
            continue;
        }
        let Some(group) = group_of(&info, name) else {
            continue;
        };
        if info.state.is_fixed(name) || rule(&info, name) == Rule::Never {
            continue;
        }
        // Another permission of the group is granted for good: this one
        // follows without a question, except precise location after
        // approximate location.
        let group_granted = name != rt::FINE_LOCATION
            && rt::RUNTIME
                .iter()
                .filter(|q| q.group == group && q.name != name)
                .any(|q| info.state.granted.iter().any(|g| g == q.name));
        if group_granted {
            changed |= record(store, package, std::slice::from_ref(name), Answer::Allow);
            continue;
        }
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, v)) if !v.contains(name) => v.push(name.clone()),
            Some(_) => {}
            None => groups.push((group, vec![name.clone()])),
        }
    }
    // After the location itself.
    groups.sort_by_key(|(g, _)| *g == rt::BACKGROUND_LOCATION_GROUP);
    for (group, names) in groups {
        if group == rt::BACKGROUND_LOCATION_GROUP
            && !store
                .runtime(package)
                .is_some_and(|i| may_locate_always(&i))
        {
            continue;
        }
        let one_time = rt::RUNTIME.iter().any(|q| q.group == group && q.one_time);
        let answer = ask(
            dialogs,
            package,
            group,
            names.clone(),
            one_time,
            note,
            timeout,
        );
        changed |= record(store, package, &names, answer);
    }
    for sp in specials {
        // The dialog's group is the permission: a special app access has
        // no permission group. "Deny" leaves the op as it was, as
        // Android's settings page does when the user does not allow it.
        let answer = ask(
            dialogs,
            package,
            sp.permission,
            vec![sp.permission.to_string()],
            false,
            note,
            timeout,
        );
        if answer == Answer::Allow {
            let mut stored = false;
            let r = store.update_runtime(package, &mut |s| {
                stored = s.allow_op(sp.op);
                stored
            });
            match r {
                Ok(()) => changed |= stored,
                Err(e) => warn!("permission_not_stored", package = package, error = e),
            }
        }
    }
    if changed && let Some(i) = store.runtime(package) {
        info = i;
    }
    Requested {
        results: asked.iter().map(|p| allowed(&info, p)).collect(),
        changed,
    }
}

/// The outcome of [`may_use`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Use {
    pub allowed: bool,
    /// Whether the stored state changed (announce the package again).
    pub changed: bool,
}

/// Whether `package` may use what `name` guards now, for a use sysd
/// brokers (see the module documentation).
pub fn may_use(
    store: &dyn PackageStore,
    dialogs: &Dialogs,
    package: &str,
    name: &str,
    note: Note<'_>,
    timeout: Duration,
) -> Use {
    let Some(info) = store.runtime(package) else {
        let listed = store
            .get(package)
            .ok()
            .flatten()
            .is_some_and(|p| p.permissions.iter().any(|p| p == name));
        return Use {
            allowed: listed,
            changed: false,
        };
    };
    let deny = Use {
        allowed: false,
        changed: false,
    };
    if !info.requested.iter().any(|p| p == name) {
        return deny;
    }
    let Some(p) = rt::runtime(name) else {
        return Use {
            allowed: true,
            changed: false,
        };
    };
    if info.state.is_granted(name) {
        return Use {
            allowed: true,
            changed: false,
        };
    }
    if info.asks_at_runtime || info.state.is_fixed(name) {
        return deny;
    }
    // An app below API 23: its first use asks the user.
    let answer = ask(
        dialogs,
        package,
        p.group,
        vec![name.to_string()],
        p.one_time,
        note,
        timeout,
    );
    let changed = record(store, package, &[name.to_string()], answer);
    Use {
        allowed: matches!(answer, Answer::Allow | Answer::AllowOnce),
        changed,
    }
}

/// The outcome of [`local_network`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalUse {
    pub allowed: bool,
    /// Whether the stored state changed (announce the package again).
    pub changed: bool,
    /// The question was closed or could not be shown.
    pub unanswered: bool,
}

/// Whether `package` may use the local network now (ADR 0247). With `ask`,
/// an app that must be allowed and that the user never answered for is asked
/// for; one the user refused is not asked again here, only at its own
/// request ([`request`]).
pub fn local_network(
    store: &dyn PackageStore,
    dialogs: &Dialogs,
    package: &str,
    ask_user: bool,
    timeout: Duration,
) -> LocalUse {
    let is = |allowed| LocalUse {
        allowed,
        changed: false,
        unanswered: false,
    };
    let name = rt::LOCAL_NETWORK;
    let Some(info) = store.runtime(package) else {
        // A hand-installed record: what it lists is granted.
        let listed = store.get(package).ok().flatten();
        return is(listed.is_some_and(|p| p.permissions.iter().any(|p| p == name)));
    };
    if holds(&info, name) {
        return is(true);
    }
    let due = info.requested.iter().any(|p| p == name)
        && rule(&info, name) == Rule::Ask
        && info.state.denials(name) == 0;
    if !ask_user || !due {
        return is(false);
    }
    let answer = ask(
        dialogs,
        package,
        rt::LOCAL_NETWORK_GROUP,
        vec![name.to_string()],
        false,
        &no_note,
        timeout,
    );
    let changed = record(store, package, &[name.to_string()], answer);
    LocalUse {
        // An answer that could not be kept is not a yes.
        allowed: answer == Answer::Allow && changed,
        changed,
        unanswered: answer == Answer::None,
    }
}

/// The runtime permissions `package` should show a rationale for before
/// asking again (`shouldShowRequestPermissionRationale`): requested, not
/// held, denied once (not twice, which is "don't ask again").
pub fn rationale(store: &dyn PackageStore, package: &str) -> Vec<String> {
    let Some(info) = store.runtime(package) else {
        return Vec::new();
    };
    if !info.asks_at_runtime {
        return Vec::new();
    }
    info.requested
        .iter()
        .filter(|p| matches!(rule(&info, p), Rule::Ask | Rule::UntilRefused))
        .filter(|p| !info.state.is_granted(p) && info.state.denials(p) == 1)
        .cloned()
        .collect()
}

/// What the user let the package do with other apps' files in shared
/// storage (bits of [`andruna_ipc::media::access`], ADR 0255), as Android's
/// permissions say for the API level it targets. Only what the user
/// answered counts: a permission held from install is no answer.
pub fn shared_access(info: &RuntimeInfo) -> u32 {
    use andruna_ipc::media::access::{AUDIO, IMAGES, OTHER, VIDEO, WRITE};
    const MEDIA: u32 = IMAGES | VIDEO | AUDIO;
    let all_files = rt::special(rt::MANAGE_EXTERNAL_STORAGE)
        .is_some_and(|s| requests(info, s.permission) && info.state.op_allowed(s.op));
    if all_files {
        return MEDIA | OTHER | WRITE;
    }
    let given =
        |name: &str| info.requested.iter().any(|p| p == name) && info.state.is_granted(name);
    match info.target_sdk {
        33.. => [
            ("android.permission.READ_MEDIA_IMAGES", IMAGES),
            ("android.permission.READ_MEDIA_VIDEO", VIDEO),
            ("android.permission.READ_MEDIA_AUDIO", AUDIO),
        ]
        .into_iter()
        .filter(|(name, _)| given(name))
        .fold(0, |all, (_, bit)| all | bit),
        // Scoped storage: media files, and none of them to change.
        29..=32 if given(rt::READ_EXTERNAL_STORAGE) => MEDIA,
        29..=32 => 0,
        _ => {
            let write = given(rt::WRITE_EXTERNAL_STORAGE);
            let read = write || given(rt::READ_EXTERNAL_STORAGE);
            (if read { MEDIA | OTHER } else { 0 }) | (if write { WRITE } else { 0 })
        }
    }
}

/// Whether the package may read where other apps' pictures and videos were
/// taken: with `ACCESS_MEDIA_LOCATION`, with all files access, and an app for
/// Android 9 or earlier with the storage permission, which Android gives the
/// other one with it (`split-permission`).
pub fn sees_locations(info: &RuntimeInfo) -> bool {
    const NAME: &str = "android.permission.ACCESS_MEDIA_LOCATION";
    (info.requested.iter().any(|p| p == NAME) && info.state.is_granted(NAME))
        || shared_access(info) & andruna_ipc::media::access::OTHER != 0
}

/// Whether an app that targets an API level below 23, which holds the
/// storage permission from install, was not asked yet whether it may have
/// other apps' files.
pub fn storage_not_asked(info: &RuntimeInfo) -> bool {
    !info.asks_at_runtime
        && info
            .requested
            .iter()
            .any(|p| p == rt::READ_EXTERNAL_STORAGE)
        && !info.state.is_granted(rt::READ_EXTERNAL_STORAGE)
        && info.state.denials(rt::READ_EXTERNAL_STORAGE) == 0
}

/// The app ops of special app accesses the user allowed for `package`
/// (`MODE_ALLOWED` in the system server), for those it still requests.
pub fn allowed_ops(store: &dyn PackageStore, package: &str) -> Vec<String> {
    let Some(info) = store.runtime(package) else {
        return Vec::new();
    };
    rt::SPECIAL
        .iter()
        .filter(|s| requests(&info, s.permission))
        .filter(|s| info.state.op_allowed(s.op))
        .map(|s| s.op.to_string())
        .collect()
}

/// The permissions of `group` that the user decides for the package:
/// requested, not refused, and not one it holds from install or never
/// ([`rt::rule`]). An app below API 23 holds its permissions from install; only
/// what it was asked about at its first use (see [`may_use`]) is here.
fn members(info: &RuntimeInfo, group: &str) -> Vec<String> {
    let own: Vec<String> = rt::RUNTIME
        .iter()
        .filter(|p| p.group == group)
        .map(|p| p.name)
        .chain(
            info.declared
                .iter()
                .map(String::as_str)
                .filter(|d| *d == group),
        )
        .filter(|p| info.requested.iter().any(|r| r == p))
        .filter(|p| !info.refused.iter().any(|r| r == p))
        .map(str::to_string)
        .collect();
    let asked = |n: &String| info.state.is_granted(n) || info.state.denials(n) > 0;
    let first_use = !info.asks_at_runtime && own.iter().any(asked);
    own.into_iter()
        .filter(|n| match rule(info, n) {
            Rule::Ask | Rule::UntilRefused => true,
            Rule::Install => first_use,
            Rule::Never => false,
        })
        .collect()
}

/// What the user decides for a package and what they decided: the groups
/// of its runtime permissions, then the permissions other packages declare
/// as dangerous, then its special app accesses, without those
/// an app below API 23 holds from install.
pub fn settings(info: &RuntimeInfo) -> Vec<PermissionSetting> {
    let mut out: Vec<PermissionSetting> = Vec::new();
    let groups = rt::RUNTIME.iter().map(|p| p.group);
    for group in groups.chain(info.declared.iter().map(String::as_str)) {
        if out.iter().any(|s| s.name == group) {
            continue;
        }
        let names = members(info, group);
        let needless = group == rt::BACKGROUND_LOCATION_GROUP && !may_locate_always(info);
        if names.is_empty() || needless {
            continue;
        }
        let in_list = |l: &[String]| names.iter().any(|n| l.contains(n));
        out.push(PermissionSetting {
            name: group.to_string(),
            state: if in_list(&info.state.granted)
                || names
                    .iter()
                    .any(|n| rule(info, n) == Rule::UntilRefused && holds(info, n))
            {
                PermissionState::On
            } else if in_list(&info.state.once) {
                PermissionState::Once
            } else {
                PermissionState::Off
            },
        });
    }
    for s in rt::SPECIAL {
        // An access an old app is asked for without requesting it (ADR
        // 0211) is on the page once allowed, so the user can take it back.
        let listed = info.requested.iter().any(|p| p == s.permission)
            || (requests(info, s.permission) && info.state.op_allowed(s.op));
        if listed && !holds(info, s.permission) {
            out.push(PermissionSetting {
                name: s.permission.to_string(),
                state: if info.state.op_allowed(s.op) {
                    PermissionState::On
                } else {
                    PermissionState::Off
                },
            });
        }
    }
    out
}

/// What [`set`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Set {
    /// Whether the stored state changed (announce the package again).
    pub changed: bool,
    /// Whether the package lost something its process may have open.
    pub ends_process: bool,
}

/// The user's change of one of [`settings`]. Taken back, a runtime
/// permission counts as denied once: the app may ask once more, as after a
/// change in Android's settings.
pub fn set(
    store: &dyn PackageStore,
    package: &str,
    name: &str,
    allowed: bool,
) -> Result<Set, Failure> {
    let listed = store
        .runtime(package)
        .filter(|i| settings(i).iter().any(|s| s.name == name));
    let Some(info) = listed else {
        return Err(Failure::new(
            ErrorCode::InvalidChoice,
            format!("{package} has no setting `{name}`"),
        ));
    };
    let mut out = Set {
        changed: false,
        ends_process: false,
    };
    let stored = store.update_runtime(package, &mut |s| {
        if let Some(sp) = rt::special(name) {
            out.changed = if allowed {
                s.allow_op(sp.op)
            } else {
                s.disallow_op(sp.op)
            };
            // The files it has open; the other accesses are asked at each use.
            out.ends_process =
                out.changed && !allowed && sp.permission == rt::MANAGE_EXTERNAL_STORAGE;
            return out.changed;
        }
        for n in members(&info, name) {
            if allowed {
                out.changed |= !s.granted.contains(&n);
                s.grant(&n, false);
            } else {
                // Nothing stays open of a notification: Android does not
                // end the process for it either.
                let had = (s.is_granted(&n) || holds(&info, &n)) && n != rt::POST_NOTIFICATIONS;
                if s.is_granted(&n) || s.denials(&n) == 0 {
                    s.deny(&n);
                    out.changed = true;
                }
                out.ends_process |= had;
            }
        }
        // All the time was about the location the app had.
        if name == rt::LOCATION_GROUP && !allowed {
            s.revoke(rt::BACKGROUND_LOCATION);
        }
        out.changed
    });
    stored
        .map_err(|e| Failure::new(ErrorCode::Internal, format!("cannot keep the setting: {e}")))?;
    Ok(out)
}

/// `GetPermissions`, and `SetPermission` (`change` given).
pub fn handle(
    ctx: &Context,
    package: &str,
    change: Option<(&str, bool)>,
    peer_pid: Option<u32>,
) -> Response {
    if !is_valid_package_name(package) {
        return Response::error(
            ErrorCode::InvalidPackageName,
            format!("`{package}` is not a valid package name"),
        );
    }
    if ctx.store.get(package).is_none() {
        return Response::error(
            ErrorCode::NotInstalled,
            format!("{package} is not installed"),
        );
    }
    if let Some((name, allowed)) = change {
        if peer_pid.is_some_and(|p| ctx.supervisor.package_for_pid(p).is_some()) {
            return Response::error(
                ErrorCode::NotPermitted,
                "app processes do not change permissions",
            );
        }
        if let Err(e) = ctx.supervisor.set_permission(package, name, allowed) {
            return Response::error(e.code, e.message);
        }
    }
    Response::Permissions {
        settings: ctx.supervisor.permission_settings(package),
    }
}

/// Drops `package`'s "only this time" grants (its process ended);
/// whether any was dropped.
pub fn end_once(store: &dyn PackageStore, package: &str) -> bool {
    if store
        .runtime(package)
        .is_none_or(|i| i.state.once.is_empty())
    {
        return false;
    }
    let mut dropped = false;
    let _ = store.update_runtime(package, &mut |s| {
        dropped = s.end_once();
        dropped
    });
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appcontainer::Salt;
    use crate::apps::store::{InstalledPackage, Launchable, RuntimeState};
    use std::io;
    use std::sync::{Arc, Mutex};

    const MIC: &str = "android.permission.RECORD_AUDIO";
    const NET: &str = "android.permission.INTERNET";

    struct Fake {
        info: Mutex<RuntimeInfo>,
    }

    impl Fake {
        fn new(asks: bool, requested: &[&str]) -> Self {
            Self {
                info: Mutex::new(RuntimeInfo {
                    requested: requested.iter().map(|s| s.to_string()).collect(),
                    refused: requested
                        .iter()
                        .filter(|p| **p == rt::MANAGE_EXTERNAL_STORAGE)
                        .map(|s| s.to_string())
                        .collect(),
                    declared: Vec::new(),
                    asks_at_runtime: asks,
                    target_sdk: if asks { 34 } else { 22 },
                    own: false,
                    local_network_implied: false,
                    state: RuntimeState::default(),
                }),
            }
        }
        fn state(&self) -> RuntimeState {
            self.info.lock().unwrap().state.clone()
        }
    }

    impl PackageStore for Fake {
        fn processes(&self, package: &str) -> io::Result<Arc<andruna_pkg::process::Processes>> {
            Ok(Arc::new(andruna_pkg::process::Processes::only(package)))
        }
        fn get(&self, package: &str) -> io::Result<Option<InstalledPackage>> {
            Ok(Some(InstalledPackage {
                name: package.into(),
                salt: Salt::parse("00112233445566778899aabbccddeeff").unwrap(),
                launch: Launchable::Framework,
                mode: "jit".into(),
                permissions: vec![],
                uid: Some(10_001),
            }))
        }
        fn runtime(&self, _: &str) -> Option<RuntimeInfo> {
            Some(self.info.lock().unwrap().clone())
        }
        fn update_runtime(
            &self,
            _: &str,
            f: &mut dyn FnMut(&mut RuntimeState) -> bool,
        ) -> io::Result<()> {
            f(&mut self.info.lock().unwrap().state);
            Ok(())
        }
    }

    /// A manager that answers every permission dialog with `answer` and
    /// counts them.
    fn manager(d: &Arc<Dialogs>, answer: u16) -> (Arc<Mutex<u32>>, std::thread::JoinHandle<()>) {
        manager_for(d, answer, "android.permission-group.MICROPHONE", true)
    }

    fn manager_for(
        d: &Arc<Dialogs>,
        answer: u16,
        group: &'static str,
        one_time: bool,
    ) -> (Arc<Mutex<u32>>, std::thread::JoinHandle<()>) {
        let n = Arc::new(Mutex::new(0));
        let (d, n2) = (d.clone(), n.clone());
        let t = std::thread::spawn(move || {
            for _ in 0..20 {
                let (_, claimed) = d.wait(77, Duration::from_millis(100));
                if let Some(c) = claimed {
                    let DialogBody::Permission(p) = &c.body else {
                        panic!("{:?}", c.body)
                    };
                    assert_eq!(p.group, group);
                    assert_eq!(p.one_time, one_time);
                    d.shown(77, c.id).unwrap();
                    d.finish(77, c.id, answer).unwrap();
                    *n2.lock().unwrap() += 1;
                }
            }
        });
        (n, t)
    }

    fn dialogs() -> Arc<Dialogs> {
        Arc::new(Dialogs::new(Box::new(|pid| pid == 77)))
    }

    fn ask_mic(s: &Fake, d: &Dialogs) -> Requested {
        request(
            s,
            d,
            "org.example.a",
            &[MIC.into(), NET.into(), "x.Y".into()],
            &no_note,
            Duration::from_secs(5),
        )
    }

    /// Which other apps' files each permission opens, by the API level the
    /// app targets; nothing without the user's own answer.
    #[test]
    fn shared_storage_follows_the_users_answers() {
        use andruna_ipc::media::access::{AUDIO, IMAGES, OTHER, VIDEO, WRITE};
        const PICS: &str = "android.permission.READ_MEDIA_IMAGES";
        const CLIPS: &str = "android.permission.READ_MEDIA_VIDEO";
        const SOUND: &str = "android.permission.READ_MEDIA_AUDIO";
        const PART: &str = "android.permission.READ_MEDIA_VISUAL_USER_SELECTED";
        let (r, w) = (rt::READ_EXTERNAL_STORAGE, rt::WRITE_EXTERNAL_STORAGE);
        let requested = [PICS, CLIPS, SOUND, PART, r, w, rt::MANAGE_EXTERNAL_STORAGE];
        let access = |sdk: u32, granted: &[&str]| {
            let s = Fake::new(sdk >= 23, &requested);
            let mut i = s.info.lock().unwrap().clone();
            i.target_sdk = sdk;
            granted.iter().for_each(|g| i.state.grant(g, false));
            shared_access(&i)
        };
        let media = IMAGES | VIDEO | AUDIO;
        for (sdk, granted, want) in [
            (34, &[][..], 0),
            (34, &[PICS], IMAGES),
            (34, &[CLIPS, SOUND], VIDEO | AUDIO),
            (34, &[PART], 0),
            (34, &[r, w], 0),
            (32, &[PICS], 0),
            (32, &[r], media),
            (30, &[r, w], media),
            (29, &[w], 0),
            (28, &[r], media | OTHER),
            (28, &[r, w], media | OTHER | WRITE),
            (22, &[], 0),
            (22, &[r], media | OTHER),
        ] {
            assert_eq!(access(sdk, granted), want, "{sdk} {granted:?}");
        }
        // Where the pictures were taken.
        const PLACE: &str = "android.permission.ACCESS_MEDIA_LOCATION";
        for (sdk, requested, granted, want) in [
            (34, &[PICS, PLACE][..], &[PICS][..], false),
            (34, &[PICS, PLACE], &[PICS, PLACE], true),
            (34, &[PICS], &[PICS, PLACE], false),
            (29, &[r], &[r], false),
            (28, &[r], &[r], true),
            (28, &[r], &[], false),
        ] {
            let s = Fake::new(true, requested);
            let mut i = s.info.lock().unwrap().clone();
            i.target_sdk = sdk;
            granted.iter().for_each(|g| i.state.grant(g, false));
            assert_eq!(sees_locations(&i), want, "{sdk} {requested:?} {granted:?}");
        }
        // Only what the manifest requests, whatever is kept.
        let s = Fake::new(true, &[NET]);
        s.info.lock().unwrap().state.grant(PICS, false);
        assert_eq!(shared_access(&s.runtime("a").unwrap()), 0);
        // All files access, and taken back.
        let s = Fake::new(true, &[rt::MANAGE_EXTERNAL_STORAGE]);
        assert_eq!(shared_access(&s.runtime("a").unwrap()), 0);
        assert!(
            set(&s, "a", rt::MANAGE_EXTERNAL_STORAGE, true)
                .unwrap()
                .changed
        );
        assert_eq!(
            shared_access(&s.runtime("a").unwrap()),
            media | OTHER | WRITE
        );
        assert!(sees_locations(&s.runtime("a").unwrap()));
        assert!(
            set(&s, "a", rt::MANAGE_EXTERNAL_STORAGE, false)
                .unwrap()
                .ends_process
        );
        assert_eq!(shared_access(&s.runtime("a").unwrap()), 0);
        // An old app is asked once.
        let s = Fake::new(false, &[r]);
        assert!(storage_not_asked(&s.runtime("a").unwrap()));
        s.info.lock().unwrap().state.deny(r);
        assert!(!storage_not_asked(&s.runtime("a").unwrap()));
        assert!(!storage_not_asked(
            &Fake::new(true, &[r]).runtime("a").unwrap()
        ));
    }

    /// A dangerous permission that another package declares is asked for on
    /// its own, kept, and on the app's page (ADR 0196).
    #[test]
    fn a_declared_dangerous_permission_is_asked_for() {
        const APP: &str = "org.example.a";
        const READ: &str = "org.example.owner.READ";
        let s = Fake::new(true, &[NET, READ]);
        s.info.lock().unwrap().declared = vec![READ.into()];
        let held = |s: &Fake| holds(&s.runtime(APP).unwrap(), READ);
        assert!(!held(&s));
        let ask = |answer| {
            let d = dialogs();
            let (n, t) = manager_for(&d, answer, READ, false);
            let asked = [NET.to_string(), READ.to_string()];
            let r = request(&s, &d, APP, &asked, &no_note, Duration::from_secs(5));
            t.join().unwrap();
            let shown = *n.lock().unwrap();
            (r.results, r.changed, shown)
        };
        assert_eq!(ask(choice::DENY), (vec![true, false], true, 1));
        assert_eq!(rationale(&s, APP), [READ]);
        assert_eq!(ask(choice::ALLOW), (vec![true, true], true, 1));
        assert!(held(&s));
        assert_eq!(ask(choice::DENY), (vec![true, true], false, 0));
        let on = settings(&s.runtime(APP).unwrap());
        assert_eq!(on.len(), 1);
        assert_eq!(
            (on[0].name.as_str(), on[0].state),
            (READ, PermissionState::On)
        );
        let off = set(&s, APP, READ, false).unwrap();
        assert!(off.changed && off.ends_process && !held(&s));
        // An app below API 23 holds it from install, without a setting.
        let old = Fake::new(false, &[READ]);
        old.info.lock().unwrap().declared = vec![READ.into()];
        assert!(held(&old));
        assert!(settings(&old.runtime(APP).unwrap()).is_empty());
    }

    /// A signature permission of another signer is requested, not held.
    #[test]
    fn a_refused_signature_permission_is_not_held() {
        const PRIVATE: &str = "org.example.owner.PRIVATE";
        let s = Fake::new(true, &[NET, PRIVATE]);
        let held = |name: &str| holds(&s.runtime("org.example.a").unwrap(), name);
        assert!(held(NET) && held(PRIVATE));
        s.info.lock().unwrap().refused = vec![PRIVATE.into()];
        assert!(held(NET) && !held(PRIVATE));
    }

    /// What the manager's page of the app shows and changes (ADR 0203).
    #[test]
    fn the_user_changes_permissions_on_the_apps_page() {
        const APP: &str = "org.example.a";
        const MIC_GROUP: &str = "android.permission-group.MICROPHONE";
        let s = Fake::new(
            true,
            &[
                NET,
                MIC,
                rt::FINE_LOCATION,
                rt::COARSE_LOCATION,
                ALL_FILES,
                rt::WRITE_SETTINGS,
            ],
        );
        s.info.lock().unwrap().refused = vec![ALL_FILES.into(), rt::WRITE_SETTINGS.into()];
        let list = |s: &Fake| -> Vec<(String, PermissionState)> {
            settings(&s.runtime(APP).unwrap())
                .into_iter()
                .map(|p| (p.name, p.state))
                .collect()
        };
        let off = PermissionState::Off;
        assert_eq!(
            list(&s),
            [MIC_GROUP, rt::LOCATION_GROUP, ALL_FILES, rt::WRITE_SETTINGS]
                .map(|n| (n.to_string(), off))
        );
        let did = |changed, ends_process| Set {
            changed,
            ends_process,
        };
        // Allowed without a question, both permissions of a group at once.
        assert_eq!(
            set(&s, APP, rt::LOCATION_GROUP, true).unwrap(),
            did(true, false)
        );
        assert_eq!(
            set(&s, APP, rt::LOCATION_GROUP, true).unwrap(),
            did(false, false)
        );
        assert_eq!(s.state().granted, [rt::FINE_LOCATION, rt::COARSE_LOCATION]);
        assert_eq!(
            set(&s, APP, rt::WRITE_SETTINGS, true).unwrap(),
            did(true, false)
        );
        assert_eq!(allowed_ops(&s, APP), ["android:write_settings"]);
        // Taken back: the process ends where something may be open.
        assert_eq!(
            set(&s, APP, rt::LOCATION_GROUP, false).unwrap(),
            did(true, true)
        );
        assert_eq!(s.state().denials(rt::FINE_LOCATION), 1);
        assert_eq!(
            set(&s, APP, rt::LOCATION_GROUP, false).unwrap(),
            did(false, false)
        );
        assert_eq!(
            set(&s, APP, rt::WRITE_SETTINGS, false).unwrap(),
            did(true, false)
        );
        set(&s, APP, ALL_FILES, true).unwrap();
        assert_eq!(set(&s, APP, ALL_FILES, false).unwrap(), did(true, true));
        // "Only this time", and the way back from "don't ask again".
        s.info.lock().unwrap().state.grant(MIC, true);
        assert_eq!(list(&s)[0].1, PermissionState::Once);
        for _ in 0..2 {
            s.info.lock().unwrap().state.deny(MIC);
        }
        assert!(s.state().is_fixed(MIC));
        set(&s, APP, MIC_GROUP, true).unwrap();
        assert!(s.state().is_granted(MIC) && !s.state().is_fixed(MIC));
        // Nothing else is a setting.
        for n in [
            NET,
            MIC,
            "android.permission-group.CAMERA",
            rt::SYSTEM_ALERT_WINDOW,
        ] {
            assert_eq!(
                set(&s, APP, n, true).unwrap_err().code,
                ErrorCode::InvalidChoice
            );
        }
        // Before API 23: only what it was asked about.
        let s = Fake::new(false, &[MIC, rt::WRITE_SETTINGS]);
        assert!(list(&s).is_empty());
        s.info.lock().unwrap().state.deny(MIC);
        assert_eq!(list(&s), [(MIC_GROUP.to_string(), off)]);
    }

    /// The local network (ADR 0247): asked once, an answer is remembered, a
    /// closed question is no answer, and the switch on the app's page.
    #[test]
    fn the_local_network_is_asked_for_once() {
        const APP: &str = "org.example.a";
        const LAN: &str = rt::LOCAL_NETWORK;
        const GROUP: &str = rt::LOCAL_NETWORK_GROUP;
        let new = |target, implied| {
            let s = Fake::new(true, &[NET, LAN]);
            let mut i = s.info.lock().unwrap();
            i.target_sdk = target;
            i.local_network_implied = implied;
            drop(i);
            s
        };
        // First uses with a manager that answers `answer`: the outcomes and
        // the number of dialogs.
        let uses = |s: &Fake, answer, n: usize| {
            let d = dialogs();
            let (shown, t) = manager_for(&d, answer, GROUP, false);
            let r: Vec<bool> = (0..n)
                .map(|_| local_network(s, &d, APP, true, Duration::from_secs(5)).allowed)
                .collect();
            t.join().unwrap();
            let shown = *shown.lock().unwrap();
            (r, shown)
        };
        let page = |s: &Fake| settings(&s.runtime(APP).unwrap())[0].clone();

        let s = new(37, false);
        assert_eq!(page(&s).state, PermissionState::Off);
        assert!(!local_network(&s, &dialogs(), APP, false, Duration::ZERO).allowed);
        assert_eq!(uses(&s, choice::ALLOW, 2), (vec![true, true], 1));
        assert_eq!(
            (page(&s).name.as_str(), page(&s).state),
            (GROUP, PermissionState::On)
        );
        let off = set(&s, APP, GROUP, false).unwrap();
        assert!(off.changed && off.ends_process);
        assert_eq!(uses(&s, choice::ALLOW, 1), (vec![false], 0));

        let s = new(37, false);
        assert_eq!(uses(&s, choice::DENY, 3), (vec![false; 3], 1));
        assert_eq!(rationale(&s, APP), [LAN]);
        assert!(set(&s, APP, GROUP, true).unwrap().changed);
        assert_eq!(uses(&s, choice::DENY, 1), (vec![true], 0));

        // Nobody can show the question: refused, and nothing is kept.
        let s = new(37, false);
        let r = local_network(&s, &dialogs(), APP, true, Duration::from_millis(50));
        assert!(!r.allowed && !r.changed && r.unanswered);
        assert_eq!(s.state(), RuntimeState::default());

        // An app Android gives it to: held without a question, until off.
        let s = new(36, true);
        assert_eq!(uses(&s, choice::DENY, 1), (vec![true], 0));
        assert_eq!(page(&s).state, PermissionState::On);
        let off = set(&s, APP, GROUP, false).unwrap();
        assert!(off.changed && off.ends_process);
        assert_eq!(uses(&s, choice::ALLOW, 1), (vec![false], 0));
        assert_eq!(page(&s).state, PermissionState::Off);

        // One that does not name it from 37 on is refused unasked.
        let s = Fake::new(true, &[NET]);
        s.info.lock().unwrap().target_sdk = 37;
        assert_eq!(uses(&s, choice::ALLOW, 1), (vec![false], 0));
    }

    /// Notifications are on for an app from before Android 13 until the
    /// user turns them off, which does not end it; a newer one asks. The
    /// storage permissions of a newer one are refused without a question.
    #[test]
    fn notifications_and_files_follow_the_target() {
        const APP: &str = "org.example.a";
        const NOTIFY: &str = rt::POST_NOTIFICATIONS;
        let page = |s: &Fake| -> Vec<(String, PermissionState)> {
            settings(&s.runtime(APP).unwrap())
                .into_iter()
                .map(|p| (p.name, p.state))
                .collect()
        };
        let group = |state| vec![(rt::NOTIFICATIONS_GROUP.to_string(), state)];
        for target in [22, 32] {
            let s = Fake::new(target >= 23, &[NET, NOTIFY]);
            s.info.lock().unwrap().target_sdk = target;
            let held = |s: &Fake| holds(&s.runtime(APP).unwrap(), NOTIFY);
            assert!(held(&s), "{target}");
            assert_eq!(page(&s), group(PermissionState::On));
            let off = set(&s, APP, rt::NOTIFICATIONS_GROUP, false).unwrap();
            assert!(off.changed && !off.ends_process && !held(&s));
            assert_eq!(page(&s), group(PermissionState::Off));
            assert!(
                set(&s, APP, rt::NOTIFICATIONS_GROUP, true).unwrap().changed && held(&s),
                "{target}"
            );
        }
        let s = Fake::new(true, &[NOTIFY, rt::READ_EXTERNAL_STORAGE]);
        assert_eq!(page(&s), group(PermissionState::Off));
        let asked = [NOTIFY.to_string(), rt::READ_EXTERNAL_STORAGE.to_string()];
        let d = dialogs();
        let (n, t) = manager_for(&d, choice::ALLOW, rt::NOTIFICATIONS_GROUP, false);
        let r = request(&s, &d, APP, &asked, &no_note, Duration::from_secs(5));
        t.join().unwrap();
        assert_eq!((r.results, *n.lock().unwrap()), (vec![true, false], 1));
        let off = set(&s, APP, rt::NOTIFICATIONS_GROUP, false).unwrap();
        assert!(off.changed && !off.ends_process);
    }

    const ALL_FILES: &str = rt::MANAGE_EXTERNAL_STORAGE;

    /// Answers every all files access dialog with `answer`; counts them.
    fn special_manager(
        d: &Arc<Dialogs>,
        answer: u16,
    ) -> (Arc<Mutex<u32>>, std::thread::JoinHandle<()>) {
        let n = Arc::new(Mutex::new(0));
        let (d, n2) = (d.clone(), n.clone());
        let t = std::thread::spawn(move || {
            for _ in 0..20 {
                let (_, claimed) = d.wait(77, Duration::from_millis(100));
                if let Some(c) = claimed {
                    let DialogBody::Permission(p) = &c.body else {
                        panic!("{:?}", c.body)
                    };
                    assert_eq!(p.group, ALL_FILES);
                    assert_eq!(p.permissions, vec![ALL_FILES.to_string()]);
                    assert!(!p.one_time);
                    d.shown(77, c.id).unwrap();
                    d.finish(77, c.id, answer).unwrap();
                    *n2.lock().unwrap() += 1;
                }
            }
        });
        (n, t)
    }

    fn ask_all_files(s: &Fake, d: &Dialogs) -> Requested {
        request(
            s,
            d,
            "org.example.a",
            &[ALL_FILES.into()],
            &no_note,
            Duration::from_secs(5),
        )
    }

    #[test]
    fn all_files_access_is_asked_and_allow_is_kept() {
        let s = Fake::new(true, &[NET, ALL_FILES]);
        let d = dialogs();
        let (n, t) = special_manager(&d, choice::ALLOW);
        assert!(allowed_ops(&s, "org.example.a").is_empty());
        let r = ask_all_files(&s, &d);
        assert_eq!(r.results, vec![true]);
        assert!(r.changed);
        assert_eq!(
            allowed_ops(&s, "org.example.a"),
            vec!["android:manage_external_storage".to_string()]
        );
        // Not a granted permission: the app op carries it.
        assert!(s.state().granted.is_empty());
        let r = ask_all_files(&s, &d);
        assert_eq!(r.results, vec![true]);
        assert!(!r.changed);
        t.join().unwrap();
        assert_eq!(*n.lock().unwrap(), 1);
    }

    #[test]
    fn all_files_access_deny_leaves_it_and_asks_again() {
        let s = Fake::new(false, &[ALL_FILES]);
        let d = dialogs();
        let (n, t) = special_manager(&d, choice::DENY);
        for _ in 0..3 {
            let r = ask_all_files(&s, &d);
            assert_eq!(r.results, vec![false]);
            assert!(!r.changed);
        }
        t.join().unwrap();
        // No "don't ask again": the settings page can always be opened.
        assert_eq!(*n.lock().unwrap(), 3);
        assert_eq!(s.state(), RuntimeState::default());
    }

    #[test]
    fn installing_apps_is_asked_of_old_apps_that_do_not_request_it() {
        const INSTALL: &str = rt::REQUEST_INSTALL_PACKAGES;
        let d = dialogs();
        let n = Arc::new(Mutex::new(0));
        let (d2, n2) = (d.clone(), n.clone());
        let t = std::thread::spawn(move || {
            for _ in 0..20 {
                if let (_, Some(c)) = d2.wait(77, Duration::from_millis(100)) {
                    let DialogBody::Permission(p) = &c.body else {
                        panic!("{:?}", c.body)
                    };
                    assert_eq!(p.group, INSTALL);
                    d2.shown(77, c.id).unwrap();
                    d2.finish(77, c.id, choice::ALLOW).unwrap();
                    *n2.lock().unwrap() += 1;
                }
            }
        });
        let ask = |s: &Fake| {
            request(
                s,
                &d,
                "org.example.a",
                &[INSTALL.into()],
                &no_note,
                Duration::from_secs(5),
            )
        };
        // API 34 without the permission: not asked, not allowed.
        let new = Fake::new(true, &[NET]);
        assert_eq!(ask(&new).results, vec![false]);
        assert!(settings(&new.info.lock().unwrap()).is_empty());
        // API 22 without it: asked as Android asked for "unknown sources".
        let old = Fake::new(false, &[NET]);
        let r = ask(&old);
        assert_eq!(r.results, vec![true]);
        assert!(r.changed);
        assert_eq!(
            allowed_ops(&old, "org.example.a"),
            vec!["android:request_install_packages".to_string()]
        );
        // The manager's page has its switch.
        assert!(
            settings(&old.info.lock().unwrap())
                .iter()
                .any(|s| s.name == INSTALL && s.state == PermissionState::On)
        );
        t.join().unwrap();
        assert_eq!(*n.lock().unwrap(), 1);
    }

    #[test]
    fn all_files_access_not_requested_is_not_asked() {
        let s = Fake::new(true, &[NET]);
        let d = dialogs();
        let r = ask_all_files(&s, &d);
        assert_eq!(r.results, vec![false]);
        let (_, claimed) = d.wait(77, Duration::from_millis(100));
        assert!(claimed.is_none());
    }

    #[test]
    fn allow_is_stored_and_not_asked_again() {
        let s = Fake::new(true, &[NET, MIC]);
        let d = dialogs();
        let (n, t) = manager(&d, choice::ALLOW);
        let r = ask_mic(&s, &d);
        assert_eq!(r.results, vec![true, true, false]);
        assert!(r.changed);
        assert_eq!(s.state().granted, vec![MIC]);
        let r = ask_mic(&s, &d);
        assert_eq!(r.results, vec![true, true, false]);
        assert!(!r.changed);
        t.join().unwrap();
        assert_eq!(*n.lock().unwrap(), 1);
        assert!(
            may_use(
                &s,
                &d,
                "org.example.a",
                MIC,
                &no_note,
                Duration::from_secs(1)
            )
            .allowed
        );
    }

    #[test]
    fn deny_twice_is_dont_ask_again() {
        let s = Fake::new(true, &[MIC]);
        let d = dialogs();
        let (n, t) = manager(&d, choice::DENY);
        for _ in 0..3 {
            let r = request(
                &s,
                &d,
                "org.example.a",
                &[MIC.into()],
                &no_note,
                Duration::from_secs(5),
            );
            assert_eq!(r.results, vec![false]);
        }
        t.join().unwrap();
        assert_eq!(*n.lock().unwrap(), 2);
        assert!(s.state().is_fixed(MIC));
        assert!(rationale(&s, "org.example.a").is_empty());
        assert!(
            !may_use(
                &s,
                &d,
                "org.example.a",
                MIC,
                &no_note,
                Duration::from_secs(1)
            )
            .allowed
        );
    }

    #[test]
    fn only_this_time_ends_with_the_process() {
        let s = Fake::new(true, &[MIC]);
        let d = dialogs();
        let (_, t) = manager(&d, choice::ALLOW_ONCE);
        let r = request(
            &s,
            &d,
            "org.example.a",
            &[MIC.into()],
            &no_note,
            Duration::from_secs(5),
        );
        t.join().unwrap();
        assert_eq!(r.results, vec![true]);
        assert_eq!(s.state().once, vec![MIC]);
        assert!(end_once(&s, "org.example.a"));
        assert!(!end_once(&s, "org.example.a"));
        assert!(
            !may_use(
                &s,
                &d,
                "org.example.a",
                MIC,
                &no_note,
                Duration::from_secs(1)
            )
            .allowed
        );
    }

    #[test]
    fn not_requested_or_no_manager_is_denied_without_counting() {
        let s = Fake::new(true, &[NET]);
        let d = dialogs();
        assert_eq!(ask_mic(&s, &d).results, vec![false, true, false]);
        let s = Fake::new(true, &[MIC]);
        // Nobody polls: the request gives up.
        let r = request(
            &s,
            &d,
            "org.example.a",
            &[MIC.into()],
            &no_note,
            Duration::from_millis(200),
        );
        assert_eq!(r.results, vec![false]);
        assert_eq!(s.state(), RuntimeState::default());
    }

    #[test]
    fn a_legacy_app_holds_it_and_is_asked_at_first_use() {
        let s = Fake::new(false, &[MIC]);
        let d = dialogs();
        assert_eq!(
            request(
                &s,
                &d,
                "org.example.a",
                &[MIC.into()],
                &no_note,
                Duration::from_secs(1)
            )
            .results,
            vec![true]
        );
        let (n, t) = manager(&d, choice::ALLOW);
        let u = may_use(
            &s,
            &d,
            "org.example.a",
            MIC,
            &no_note,
            Duration::from_secs(5),
        );
        assert!(u.allowed && u.changed);
        assert!(
            may_use(
                &s,
                &d,
                "org.example.a",
                MIC,
                &no_note,
                Duration::from_secs(5)
            )
            .allowed
        );
        t.join().unwrap();
        assert_eq!(*n.lock().unwrap(), 1);
    }

    const FINE: &str = rt::FINE_LOCATION;
    const COARSE: &str = rt::COARSE_LOCATION;
    const BACKGROUND: &str = rt::BACKGROUND_LOCATION;

    /// Answers location dialogs with `answer`; returns what each showed.
    fn location_manager(
        d: &Arc<Dialogs>,
        answer: u16,
    ) -> (
        Arc<Mutex<Vec<PermissionDialog>>>,
        std::thread::JoinHandle<()>,
    ) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (d, s2) = (d.clone(), seen.clone());
        let t = std::thread::spawn(move || {
            for _ in 0..20 {
                let (_, claimed) = d.wait(77, Duration::from_millis(100));
                if let Some(c) = claimed {
                    let DialogBody::Permission(p) = &c.body else {
                        panic!("{:?}", c.body)
                    };
                    s2.lock().unwrap().push(p.clone());
                    d.shown(77, c.id).unwrap();
                    d.finish(77, c.id, answer).unwrap();
                }
            }
        });
        (seen, t)
    }

    #[test]
    fn location_asks_once_for_the_group_with_the_windows_note() {
        let s = Fake::new(true, &[FINE, COARSE, BACKGROUND]);
        let d = dialogs();
        let (seen, t) = location_manager(&d, choice::ALLOW_ONCE);
        let note = |package: &str, group: &str| {
            assert_eq!(package, "org.example.a");
            if group == rt::LOCATION_GROUP {
                WindowsLocation::NoPosition
            } else {
                WindowsLocation::Unknown
            }
        };
        let r = request(
            &s,
            &d,
            "org.example.a",
            &[FINE.into(), COARSE.into(), BACKGROUND.into()],
            &note,
            Duration::from_secs(5),
        );
        t.join().unwrap();
        // All the time is not asked for after "only this time".
        assert_eq!(r.results, vec![true, true, false]);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].group, rt::LOCATION_GROUP);
        assert_eq!(
            seen[0].permissions,
            vec![FINE.to_string(), COARSE.to_string()]
        );
        assert!(seen[0].one_time);
        assert_eq!(seen[0].windows_location, WindowsLocation::NoPosition);
        assert_eq!(s.state().once, vec![FINE.to_string(), COARSE.to_string()]);
    }

    /// Location all the time (ADR 0248): its own question, after the
    /// location and only when that was allowed for good; its own switch,
    /// which the location's takes along.
    #[test]
    fn location_all_the_time_is_a_question_of_its_own() {
        const APP: &str = "org.example.a";
        const ALWAYS: &str = rt::BACKGROUND_LOCATION_GROUP;
        let ask = |s: &Fake, answer, asked: &[&str]| {
            let d = dialogs();
            let (seen, t) = location_manager(&d, answer);
            let asked: Vec<String> = asked.iter().map(|a| a.to_string()).collect();
            let r = request(s, &d, APP, &asked, &no_note, Duration::from_secs(5));
            t.join().unwrap();
            let groups: Vec<(String, bool)> = seen
                .lock()
                .unwrap()
                .iter()
                .map(|p| (p.group.clone(), p.one_time))
                .collect();
            (r.results, groups)
        };
        let switches = |s: &Fake| -> Vec<(String, PermissionState)> {
            settings(&s.runtime(APP).unwrap())
                .into_iter()
                .map(|p| (p.name, p.state))
                .collect()
        };
        let (on, off) = (PermissionState::On, PermissionState::Off);
        let location = rt::LOCATION_GROUP.to_string();
        let always = ALWAYS.to_string();

        // Alone, it is refused without a question.
        let s = Fake::new(true, &[FINE, BACKGROUND]);
        assert_eq!(ask(&s, choice::ALLOW, &[BACKGROUND]), (vec![false], vec![]));
        assert_eq!(switches(&s), [(location.clone(), off)]);
        // Both at once, in any order: the location first.
        assert_eq!(
            ask(&s, choice::ALLOW, &[BACKGROUND, FINE]),
            (
                vec![true, true],
                vec![(location.clone(), true), (always.clone(), false)]
            )
        );
        assert!(locates_always(&s, APP));
        assert_eq!(switches(&s), [(location.clone(), on), (always.clone(), on)]);
        // The switch of the location takes it along, and giving the location
        // back does not give this back.
        assert!(set(&s, APP, &location, false).unwrap().ends_process);
        assert!(!locates_always(&s, APP));
        assert_eq!(switches(&s), [(location.clone(), off)]);
        set(&s, APP, &location, true).unwrap();
        assert!(!locates_always(&s, APP));
        assert_eq!(
            switches(&s),
            [(location.clone(), on), (always.clone(), off)]
        );
        set(&s, APP, ALWAYS, true).unwrap();
        assert!(locates_always(&s, APP));
        assert!(set(&s, APP, ALWAYS, false).unwrap().changed);
        assert!(!locates_always(&s, APP) && locates(&s.runtime(APP).unwrap()));

        // Refused: the location stays for when the app is in use.
        let s = Fake::new(true, &[FINE, BACKGROUND]);
        ask(&s, choice::ALLOW, &[FINE]);
        assert_eq!(
            ask(&s, choice::DENY, &[BACKGROUND]),
            (vec![false], vec![(always, false)])
        );
        assert!(locates(&s.runtime(APP).unwrap()) && !locates_always(&s, APP));
    }

    #[test]
    fn precise_location_is_asked_for_after_approximate() {
        let s = Fake::new(true, &[FINE, COARSE]);
        let d = dialogs();
        let (seen, t) = location_manager(&d, choice::ALLOW);
        let r = request(
            &s,
            &d,
            "org.example.a",
            &[COARSE.into()],
            &no_note,
            Duration::from_secs(5),
        );
        assert_eq!(r.results, vec![true]);
        // Asking for precise location later asks again (not a group grant).
        let r = request(
            &s,
            &d,
            "org.example.a",
            &[FINE.into()],
            &no_note,
            Duration::from_secs(5),
        );
        assert_eq!(r.results, vec![true]);
        t.join().unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert!(
            may_use(
                &s,
                &d,
                "org.example.a",
                FINE,
                &no_note,
                Duration::from_secs(1)
            )
            .allowed
        );
    }

    /// An app from before runtime permissions never asks, so location all
    /// the time is off until the user turns the switch on (ADR 0248).
    #[test]
    fn an_old_app_has_the_location_all_the_time_only_by_its_switch() {
        const APP: &str = "org.example.a";
        let s = Fake::new(false, &[FINE, BACKGROUND]);
        let switch = || {
            settings(&s.runtime(APP).unwrap())
                .into_iter()
                .find(|p| p.name == rt::BACKGROUND_LOCATION_GROUP)
                .map(|p| p.state)
        };
        assert!(!locates_always(&s, APP));
        assert_eq!(switch(), Some(PermissionState::Off));
        set(&s, APP, rt::BACKGROUND_LOCATION_GROUP, true).unwrap();
        assert!(locates_always(&s, APP));
        assert_eq!(switch(), Some(PermissionState::On));
        set(&s, APP, rt::BACKGROUND_LOCATION_GROUP, false).unwrap();
        assert!(!locates_always(&s, APP));
    }

    /// The question of a connection was refused while a request of the app
    /// for the same waited for it: that was the answer.
    #[test]
    fn a_refusal_during_the_wait_is_not_asked_again() {
        const APP: &str = "org.example.a";
        const NET: &str = rt::LOCAL_NETWORK;
        let s = Fake::new(true, &[NET, MIC]);
        let asked = [NET.to_string(), MIC.to_string()];
        let before = local_network_refusals(&s, APP);
        assert!(record(&s, APP, &[NET.to_string()], Answer::Deny));
        let wait = Duration::from_secs(5);
        let d = dialogs();
        let (seen, t) = location_manager(&d, choice::ALLOW);
        let r = request_after(&s, &d, APP, &asked, before, &no_note, wait);
        t.join().unwrap();
        assert_eq!(r.results, [false, true]);
        assert_eq!(seen.lock().unwrap().len(), 1);
        // A request that comes later is a question of its own, as on Android.
        let before = local_network_refusals(&s, APP);
        let (seen, t) = location_manager(&d, choice::ALLOW);
        let r = request_after(&s, &d, APP, &asked, before, &no_note, wait);
        t.join().unwrap();
        assert_eq!(r.results, [true, true]);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }
}
