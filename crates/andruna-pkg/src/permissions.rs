//! Runtime permissions (ADR 0134): the dangerous permissions an app
//! targeting API 23 or later holds only after the user allows them, as on
//! Android.
//!
//! [`RUNTIME`] lists the permissions Andruna asks the user for; a
//! permission group joins by adding its rows (the microphone; the camera,
//! ADR 0151; nearby
//! devices for Bluetooth, ADR 0135; location, ADR 0135 and ADR 0136;
//! contacts, ADR 0231).
//! A `dangerous` permission that another package declares is asked for too,
//! each on its own ([`Registry::declared_dangerous`], ADR 0196).
//! Every other permission an app requests is granted at install when its
//! protection level allows it ([`crate::protection`], ADR 0196), except
//! the special app accesses ([`SPECIAL`]: all files access, drawing over
//! other apps, changing system settings): not held as permissions, their
//! app ops follow the user's answer (ADR 0146, ADR 0203). An app targeting an API level below 23 holds its
//! runtime permissions from install, as on Android; sysd still asks the
//! user before the first use of what it brokers (the microphone, the
//! camera), and
//! keeps that answer in the same [`RuntimeState`].
//!
//! The state lives in the package record ([`RuntimeState`]): granted
//! permissions, granted "only this time" (until the app's process ends;
//! sysd clears them), and how many times the user denied each permission
//! (twice means "don't ask again", as since Android 11).

use serde::{Deserialize, Serialize};

use crate::db::PackageRecord;
use crate::protection::Registry;

/// The first API level with runtime permissions (Android 6.0).
pub const RUNTIME_PERMISSIONS_SDK: u32 = 23;

/// Denials after which a request is answered without asking (Android
/// 11's "don't ask again" after the second denial).
pub const DENIALS_BEFORE_FIXED: u32 = 2;

/// A runtime permission: its group (one question to the user for the
/// group's permissions) and whether the user may allow it "only this
/// time" (the microphone, the camera and location).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimePermission {
    pub name: &'static str,
    pub group: &'static str,
    pub one_time: bool,
}

/// Precise location (ADR 0136).
pub const FINE_LOCATION: &str = "android.permission.ACCESS_FINE_LOCATION";
/// Approximate location: positions coarsened to about 2 km (ADR 0136).
pub const COARSE_LOCATION: &str = "android.permission.ACCESS_COARSE_LOCATION";
/// Location while the app is in the background. Andruna does not offer
/// "Allow all the time": the permission is never granted to an app that
/// asks at runtime (ADR 0136).
pub const BACKGROUND_LOCATION: &str = "android.permission.ACCESS_BACKGROUND_LOCATION";
/// The location permission group.
pub const LOCATION_GROUP: &str = "android.permission-group.LOCATION";

/// Reading the user's contacts, which are Windows' (ADR 0231).
pub const READ_CONTACTS: &str = "android.permission.READ_CONTACTS";
/// The contacts permission group.
pub const CONTACTS_GROUP: &str = "android.permission-group.CONTACTS";

/// The runtime permissions Andruna asks for.
pub const RUNTIME: &[RuntimePermission] = &[
    RuntimePermission {
        name: "android.permission.RECORD_AUDIO",
        group: "android.permission-group.MICROPHONE",
        one_time: true,
    },
    // The camera (ADR 0151): captured by sysd, as the microphone.
    RuntimePermission {
        name: "android.permission.CAMERA",
        group: "android.permission-group.CAMERA",
        one_time: true,
    },
    // Bluetooth (ADR 0135): nearby devices, from API 31.
    RuntimePermission {
        name: "android.permission.BLUETOOTH_SCAN",
        group: "android.permission-group.NEARBY_DEVICES",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.BLUETOOTH_CONNECT",
        group: "android.permission-group.NEARBY_DEVICES",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.BLUETOOTH_ADVERTISE",
        group: "android.permission-group.NEARBY_DEVICES",
        one_time: false,
    },
    // Location (ADR 0136; Bluetooth scanning needs it before API 31, ADR 0135).
    RuntimePermission {
        name: FINE_LOCATION,
        group: LOCATION_GROUP,
        one_time: true,
    },
    RuntimePermission {
        name: COARSE_LOCATION,
        group: LOCATION_GROUP,
        one_time: true,
    },
    RuntimePermission {
        name: BACKGROUND_LOCATION,
        group: LOCATION_GROUP,
        one_time: false,
    },
    // Contacts (ADR 0231). GET_ACCOUNTS, Android's third of the group,
    // reads no contacts and stays granted at install.
    RuntimePermission {
        name: READ_CONTACTS,
        group: CONTACTS_GROUP,
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.WRITE_CONTACTS",
        group: CONTACTS_GROUP,
        one_time: false,
    },
];

/// "All files access" (ADR 0146, amendment of 2026-12-03).
pub const MANAGE_EXTERNAL_STORAGE: &str = "android.permission.MANAGE_EXTERNAL_STORAGE";

/// Drawing over other apps (ADR 0203).
pub const SYSTEM_ALERT_WINDOW: &str = "android.permission.SYSTEM_ALERT_WINDOW";

/// Changing `Settings.System` (ADR 0203).
pub const WRITE_SETTINGS: &str = "android.permission.WRITE_SETTINGS";

/// "Install unknown apps": asking to install other apps (ADR 0211).
pub const REQUEST_INSTALL_PACKAGES: &str = "android.permission.REQUEST_INSTALL_PACKAGES";

/// Opening an activity at once for a notification (ADR 0237).
pub const USE_FULL_SCREEN_INTENT: &str = "android.permission.USE_FULL_SCREEN_INTENT";

/// The app op of [`USE_FULL_SCREEN_INTENT`].
pub const FULL_SCREEN_OP: &str = "android:use_full_screen_intent";

/// The API level from which an app must request [`USE_FULL_SCREEN_INTENT`]
/// (Android 10).
pub const FULL_SCREEN_REQUESTED_FROM: u32 = 29;

/// An app that manages its own calls (`ConnectionService`) requests this.
const MANAGE_OWN_CALLS: &str = "android.permission.MANAGE_OWN_CALLS";

/// The intents a clock app answers (`AlarmClock.ACTION_SET_ALARM`,
/// `ACTION_SHOW_ALARMS`).
const CLOCK_ACTIONS: [&str; 2] = [
    "android.intent.action.SET_ALARM",
    "android.intent.action.SHOW_ALARMS",
];

/// Whether an app is one for alarms or calls, whose full-screen
/// notifications are allowed until the user says otherwise (ADR 0237): it
/// has an activity for the clock's intents, or manages its own calls.
pub fn rings(m: &crate::manifest::Manifest) -> bool {
    m.permissions.iter().any(|p| p.name == MANAGE_OWN_CALLS)
        || m.activities
            .iter()
            .flat_map(|a| &a.filters)
            .flat_map(|f| &f.actions)
            .any(|a| CLOCK_ACTIONS.contains(&a.as_str()))
}

/// The API level from which an app must request [`REQUEST_INSTALL_PACKAGES`]
/// to install apps (Android 8). Older apps are asked for the access as if
/// they requested it, as Android asked them through its global "unknown
/// sources" setting (ADR 0211).
pub const INSTALL_PACKAGES_REQUESTED_FROM: u32 = 26;

/// Whether an app targeting `target_sdk` that requests `requested` may be
/// asked for the special app access `name`.
pub fn requests_access(requested: &[String], target_sdk: u32, name: &str) -> bool {
    requested.iter().any(|p| p == name)
        || (name == REQUEST_INSTALL_PACKAGES && target_sdk < INSTALL_PACKAGES_REQUESTED_FROM)
        || (name == USE_FULL_SCREEN_INTENT && target_sdk < FULL_SCREEN_REQUESTED_FROM)
}

/// A special app access: a permission whose protection level is
/// `signature|appop`, so an app that requests it does not hold it, and
/// what it guards follows an app op the user allows on a settings page
/// (Andruna asks with sysd's dialog, and the manager's page of the app
/// changes it). The op's mode is `MODE_ALLOWED` once the user allowed it,
/// else the op's default, which follows the permission: an app targeting an
/// API level below 23 holds the `pre23` ones from install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpecialAccess {
    /// The permission an app requests in its manifest.
    pub permission: &'static str,
    /// The app op (`AppOpsManager.OPSTR_*`).
    pub op: &'static str,
}

/// The special app accesses Andruna asks for.
pub const SPECIAL: &[SpecialAccess] = &[
    SpecialAccess {
        permission: MANAGE_EXTERNAL_STORAGE,
        op: "android:manage_external_storage",
    },
    // Windows over other apps, and Settings.System (ADR 0203).
    SpecialAccess {
        permission: SYSTEM_ALERT_WINDOW,
        op: "android:system_alert_window",
    },
    SpecialAccess {
        permission: WRITE_SETTINGS,
        op: "android:write_settings",
    },
    // Apps that install apps (ADR 0211).
    SpecialAccess {
        permission: REQUEST_INSTALL_PACKAGES,
        op: "android:request_install_packages",
    },
    // Activities notifications open at once (ADR 0237). Every app that
    // requests the permission holds it; the op decides.
    SpecialAccess {
        permission: USE_FULL_SCREEN_INTENT,
        op: FULL_SCREEN_OP,
    },
];

/// The special app access of permission `name`, if it is one.
pub fn special(name: &str) -> Option<&'static SpecialAccess> {
    SPECIAL.iter().find(|p| p.permission == name)
}

/// The runtime permission named `name`, if it is one.
pub fn runtime(name: &str) -> Option<&'static RuntimePermission> {
    RUNTIME.iter().find(|p| p.name == name)
}

/// The user's answers for a package's runtime permissions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeState {
    /// Allowed (for an app below API 23: allowed at its first use).
    #[serde(default)]
    pub granted: Vec<String>,
    /// Allowed only this time: until the app's process ends.
    #[serde(default)]
    pub once: Vec<String>,
    /// Denials by permission.
    #[serde(default)]
    pub denials: Vec<(String, u32)>,
    /// The app ops of special app accesses the user allowed
    /// ([`SpecialAccess::op`]).
    #[serde(default)]
    pub allowed_ops: Vec<String>,
    /// The user turned [`FULL_SCREEN_OP`] off, which an app for alarms or
    /// calls has without being asked ([`rings`]).
    #[serde(default)]
    pub no_full_screen: bool,
}

impl RuntimeState {
    pub fn is_granted(&self, name: &str) -> bool {
        self.granted.iter().any(|p| p == name) || self.once.iter().any(|p| p == name)
    }

    pub fn denials(&self, name: &str) -> u32 {
        self.denials
            .iter()
            .find(|(p, _)| p == name)
            .map_or(0, |(_, n)| *n)
    }

    /// Whether a request is answered "denied" without asking.
    pub fn is_fixed(&self, name: &str) -> bool {
        self.denials(name) >= DENIALS_BEFORE_FIXED
    }

    /// Allows `name` (only this time when `once`); clears its denials.
    pub fn grant(&mut self, name: &str, once: bool) {
        self.revoke(name);
        self.denials.retain(|(p, _)| p != name);
        let list = if once {
            &mut self.once
        } else {
            &mut self.granted
        };
        list.push(name.to_string());
    }

    /// Removes a grant (both kinds); denials stay.
    pub fn revoke(&mut self, name: &str) {
        self.granted.retain(|p| p != name);
        self.once.retain(|p| p != name);
    }

    /// The user denied `name`: no grant, one more denial.
    pub fn deny(&mut self, name: &str) {
        self.revoke(name);
        match self.denials.iter_mut().find(|(p, _)| p == name) {
            Some((_, n)) => *n = n.saturating_add(1),
            None => self.denials.push((name.to_string(), 1)),
        }
    }

    /// Whether the user allowed the app op `op`.
    pub fn op_allowed(&self, op: &str) -> bool {
        self.allowed_ops.iter().any(|o| o == op)
    }

    /// The user allowed the app op `op`; whether that changed anything.
    pub fn allow_op(&mut self, op: &str) -> bool {
        let refused = op == FULL_SCREEN_OP && std::mem::take(&mut self.no_full_screen);
        if self.op_allowed(op) {
            return refused;
        }
        self.allowed_ops.push(op.to_string());
        true
    }

    /// The user took the app op `op` back; whether that changed anything.
    pub fn disallow_op(&mut self, op: &str) -> bool {
        let before = self.allowed_ops.len();
        self.allowed_ops.retain(|o| o != op);
        let refused = op == FULL_SCREEN_OP && !std::mem::replace(&mut self.no_full_screen, true);
        refused || before != self.allowed_ops.len()
    }

    /// The state with what an app for alarms or calls has by default.
    pub fn with_defaults(mut self, rings: bool) -> Self {
        if rings && !self.no_full_screen && !self.op_allowed(FULL_SCREEN_OP) {
            self.allowed_ops.push(FULL_SCREEN_OP.to_string());
        }
        self
    }

    /// Drops the "only this time" grants; whether any was dropped.
    pub fn end_once(&mut self) -> bool {
        let had = !self.once.is_empty();
        self.once.clear();
        had
    }

    /// Keeps only the state of permissions in `requested` (an update that
    /// no longer requests a permission loses its grant, as on Android).
    pub fn retain_requested(&mut self, requested: &[String]) {
        let keep = |p: &String| requested.contains(p);
        self.granted.retain(keep);
        self.once.retain(keep);
        self.denials.retain(|(p, _)| requested.contains(p));
        self.allowed_ops.retain(|o| {
            SPECIAL
                .iter()
                .any(|s| s.op == o && requested.iter().any(|p| p == s.permission))
        });
    }
}

/// Whether the app gets runtime permissions only from the user (it
/// targets API 23 or later).
pub fn asks_at_runtime(rec: &PackageRecord) -> bool {
    rec.target_sdk >= RUNTIME_PERMISSIONS_SDK
}

/// Whether the package holds `name`: it requests it, its protection level
/// allows it ([`Registry::allows`]; a special app access only for `pre23`,
/// see [`SpecialAccess`]), and for a runtime permission (Andruna's
/// [`RUNTIME`] or a package's `dangerous` one) of an app targeting API 23 or
/// later, the user allowed it.
pub fn holds(rec: &PackageRecord, declared: &Registry, name: &str) -> bool {
    if !rec.permissions.iter().any(|p| p == name) || !declared.allows(rec, name) {
        return false;
    }
    let asked = runtime(name).is_some() || declared.declared_dangerous(name);
    if !asked || !asks_at_runtime(rec) {
        return true;
    }
    rec.runtime.is_granted(name)
}

/// The permissions the package holds (see [`holds`]), in request order.
pub fn granted(rec: &PackageRecord, declared: &Registry) -> Vec<String> {
    rec.permissions
        .iter()
        .filter(|p| holds(rec, declared, p))
        .cloned()
        .collect()
}

/// The app ops the user allowed for the package's special app accesses,
/// for those it still requests.
pub fn allowed_ops(rec: &PackageRecord) -> Vec<String> {
    let state = rec.runtime.clone().with_defaults(rec.rings == Some(true));
    SPECIAL
        .iter()
        .filter(|s| requests_access(&rec.permissions, rec.target_sdk, s.permission))
        .filter(|s| state.op_allowed(s.op))
        .map(|s| s.op.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holds(r: &PackageRecord, name: &str) -> bool {
        super::holds(r, &Registry::default(), name)
    }

    fn granted(r: &PackageRecord) -> Vec<String> {
        super::granted(r, &Registry::default())
    }

    const MIC: &str = "android.permission.RECORD_AUDIO";
    const NET: &str = "android.permission.INTERNET";
    const WRITE_CONTACTS: &str = "android.permission.WRITE_CONTACTS";

    fn rec(target_sdk: u32, perms: &[&str]) -> PackageRecord {
        let mut r = crate::db::tests::rec("org.example.a", 10_000);
        r.target_sdk = target_sdk;
        r.permissions = perms.iter().map(|s| s.to_string()).collect();
        r
    }

    #[test]
    fn runtime_permissions_wait_for_the_user_from_api_23() {
        let mut r = rec(34, &[NET, MIC]);
        assert_eq!(granted(&r), vec![NET]);
        assert!(!holds(&r, MIC));
        r.runtime.grant(MIC, false);
        assert_eq!(granted(&r), vec![NET, MIC]);
        // Not requested: never held.
        let mut other = rec(34, &[NET]);
        other.runtime.grant(MIC, false);
        assert!(!holds(&other, MIC));
    }

    #[test]
    fn location_permissions_are_runtime_permissions() {
        let r = rec(
            34,
            &[NET, FINE_LOCATION, COARSE_LOCATION, BACKGROUND_LOCATION],
        );
        assert_eq!(granted(&r), vec![NET]);
        for p in [FINE_LOCATION, COARSE_LOCATION, BACKGROUND_LOCATION] {
            assert_eq!(runtime(p).unwrap().group, LOCATION_GROUP);
        }
        assert!(runtime(FINE_LOCATION).unwrap().one_time);
        let r = rec(22, &[FINE_LOCATION]);
        assert!(holds(&r, FINE_LOCATION));
    }

    /// An app for alarms or calls opens its full-screen notifications until
    /// the user turns that off; every other one once the user turned it on
    /// (ADR 0237).
    #[test]
    fn full_screen_is_on_only_for_alarms_and_calls() {
        let ops = |r: &PackageRecord| allowed_ops(r);
        for (rings, requested, target, want) in [
            (Some(true), true, 36, true),
            (Some(false), true, 36, false),
            // Recorded before `rings` was: off until the APK is read.
            (None, true, 36, false),
            // Not requested: needed from Android 10 on.
            (Some(true), false, 36, false),
            (Some(true), false, 28, true),
        ] {
            let mut r = rec(
                target,
                if requested {
                    &[USE_FULL_SCREEN_INTENT]
                } else {
                    &[]
                },
            );
            r.rings = rings;
            assert_eq!(ops(&r) == [FULL_SCREEN_OP], want, "{rings:?} {target}");
        }
        for rings in [true, false] {
            let mut r = rec(36, &[USE_FULL_SCREEN_INTENT]);
            r.rings = Some(rings);
            assert!(r.runtime.allow_op(FULL_SCREEN_OP));
            assert_eq!(ops(&r), [FULL_SCREEN_OP]);
            assert!(r.runtime.disallow_op(FULL_SCREEN_OP));
            assert!(!r.runtime.disallow_op(FULL_SCREEN_OP));
            assert!(ops(&r).is_empty(), "rings {rings}");
            // An update keeps the user's answer.
            r.runtime.retain_requested(&r.permissions.clone());
            assert!(ops(&r).is_empty(), "rings {rings}");
            assert!(r.runtime.allow_op(FULL_SCREEN_OP));
            assert_eq!(ops(&r), [FULL_SCREEN_OP]);
        }
    }

    #[test]
    fn clocks_and_apps_with_calls_ring() {
        use crate::manifest::{Activity, IntentFilter, Manifest, Permission};
        let app = |action: &str, permission: &str| Manifest {
            activities: vec![Activity {
                name: "a".into(),
                target: None,
                enabled: true,
                exported: None,
                label: None,
                icon: None,
                theme: None,
                filters: vec![IntentFilter {
                    actions: vec![action.into()],
                    ..Default::default()
                }],
            }],
            permissions: vec![Permission {
                name: permission.into(),
                max_sdk: None,
            }],
            ..Default::default()
        };
        assert!(rings(&app("android.intent.action.SET_ALARM", NET)));
        assert!(rings(&app("android.intent.action.SHOW_ALARMS", NET)));
        assert!(rings(&app("android.intent.action.VIEW", MANAGE_OWN_CALLS)));
        assert!(!rings(&app(
            "android.intent.action.VIEW",
            USE_FULL_SCREEN_INTENT
        )));
        assert!(!rings(&Manifest::default()));
    }

    /// An app installed before contacts were a runtime permission (ADR
    /// 0231) has a record without an answer for them: it does not hold
    /// them any more and is asked at its next request. One below API 23
    /// keeps them, and sysd asks at its first use.
    #[test]
    fn contacts_of_an_older_record_wait_for_the_user() {
        let stored = |target| {
            let mut v =
                serde_json::to_value(rec(target, &[NET, READ_CONTACTS, WRITE_CONTACTS, MIC]))
                    .unwrap();
            v["runtime"] = serde_json::json!({"granted": [MIC]});
            serde_json::from_value::<PackageRecord>(v).unwrap()
        };
        let mut r = stored(34);
        assert_eq!(granted(&r), vec![NET, MIC]);
        assert!(!r.runtime.is_fixed(READ_CONTACTS));
        r.runtime.grant(READ_CONTACTS, false);
        assert!(holds(&r, READ_CONTACTS) && !holds(&r, WRITE_CONTACTS));
        assert!(holds(&stored(22), READ_CONTACTS));
        assert!(!stored(22).runtime.is_granted(READ_CONTACTS));
    }

    #[test]
    fn legacy_apps_hold_them_from_install() {
        let r = rec(22, &[NET, MIC]);
        assert_eq!(granted(&r), vec![NET, MIC]);
    }

    #[test]
    fn once_denials_and_fixed() {
        let mut s = RuntimeState::default();
        s.grant(MIC, true);
        assert!(s.is_granted(MIC));
        assert!(s.end_once());
        assert!(!s.is_granted(MIC));
        assert!(!s.end_once());
        s.deny(MIC);
        assert!(!s.is_fixed(MIC));
        s.deny(MIC);
        assert!(s.is_fixed(MIC));
        s.grant(MIC, false);
        assert_eq!(s.denials(MIC), 0);
        assert!(s.is_granted(MIC));
        s.retain_requested(&[NET.to_string()]);
        assert_eq!(s, RuntimeState::default());
    }

    #[test]
    fn all_files_access_is_not_held_and_follows_the_user() {
        let op = special(MANAGE_EXTERNAL_STORAGE).unwrap().op;
        let mut r = rec(22, &[NET, MANAGE_EXTERNAL_STORAGE]);
        // Not granted at install, at any target SDK.
        assert_eq!(granted(&r), vec![NET]);
        assert!(allowed_ops(&r).is_empty());
        assert!(r.runtime.allow_op(op));
        assert!(!r.runtime.allow_op(op));
        assert_eq!(allowed_ops(&r), vec![op.to_string()]);
        // Still not a held permission: the op carries the access.
        assert!(!holds(&r, MANAGE_EXTERNAL_STORAGE));
        // An app that no longer requests it loses the access.
        r.runtime.retain_requested(&[NET.to_string()]);
        assert!(!r.runtime.op_allowed(op));
        assert!(r.runtime.allow_op(op));
        assert!(r.runtime.disallow_op(op));
        assert!(!r.runtime.disallow_op(op));
    }

    #[test]
    fn every_special_access_waits_for_the_user_except_before_api_23() {
        let all: Vec<&str> = SPECIAL.iter().map(|s| s.permission).collect();
        let mut r = rec(34, &all);
        // Android gives this one to every app that requests it (`normal`);
        // the op alone decides (ADR 0237).
        assert_eq!(granted(&r), [USE_FULL_SCREEN_INTENT]);
        assert!(allowed_ops(&r).is_empty());
        for s in SPECIAL {
            assert!(r.runtime.allow_op(s.op));
        }
        assert_eq!(granted(&r), [USE_FULL_SCREEN_INTENT]);
        assert_eq!(allowed_ops(&r).len(), SPECIAL.len());
        // pre23: held from install; all files access is not one of those.
        let r = rec(22, &all);
        assert_eq!(
            granted(&r),
            [SYSTEM_ALERT_WINDOW, WRITE_SETTINGS, USE_FULL_SCREEN_INTENT]
        );
    }

    #[test]
    fn a_record_without_runtime_state_reads() {
        let mut v = serde_json::to_value(rec(34, &[MIC])).unwrap();
        v.as_object_mut().unwrap().remove("runtime");
        let r: PackageRecord = serde_json::from_value(v).unwrap();
        assert_eq!(r.runtime, RuntimeState::default());
    }
}
