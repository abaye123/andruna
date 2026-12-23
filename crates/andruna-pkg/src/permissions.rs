//! Runtime permissions (ADR 0134): the dangerous permissions an app
//! targeting API 23 or later holds only after the user allows them, as on
//! Android.
//!
//! [`RUNTIME`] lists the permissions Andruna asks the user for; a
//! permission group joins by adding its rows (the microphone; the camera,
//! ADR 0151; nearby
//! devices for Bluetooth, ADR 0135; location, ADR 0135 and ADR 0136;
//! contacts, ADR 0231; notifications, files, calendar, phone, SMS, call log,
//! sensors and activity, ADR 0134's amendment of 2026-12-23).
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
/// Location while the app is not in use (ADR 0248): held only with one of the
/// other two.
pub const BACKGROUND_LOCATION: &str = "android.permission.ACCESS_BACKGROUND_LOCATION";
/// The location permission group.
pub const LOCATION_GROUP: &str = "android.permission-group.LOCATION";
/// The question and the switch of [`BACKGROUND_LOCATION`]. The name is
/// Andruna's: Android has it in the location's group, but asks for it apart
/// (on a page of its settings).
pub const BACKGROUND_LOCATION_GROUP: &str = "android.permission-group.BACKGROUND_LOCATION";
/// Android gives an app that targets less and requests a location
/// permission [`BACKGROUND_LOCATION`] among what it requests
/// (`split-permission`, Android 10).
pub const BACKGROUND_LOCATION_SPLIT: u32 = 29;

/// Reading the user's contacts, which are Windows' (ADR 0231).
pub const READ_CONTACTS: &str = "android.permission.READ_CONTACTS";
/// The contacts permission group.
pub const CONTACTS_GROUP: &str = "android.permission-group.CONTACTS";

/// Showing notifications (Android 13).
pub const POST_NOTIFICATIONS: &str = "android.permission.POST_NOTIFICATIONS";
/// The notifications permission group.
pub const NOTIFICATIONS_GROUP: &str = "android.permission-group.NOTIFICATIONS";
/// Files of the shared storage, until Android 13 split it by media type.
pub const READ_EXTERNAL_STORAGE: &str = "android.permission.READ_EXTERNAL_STORAGE";
/// Writing files of the shared storage; see [`READ_EXTERNAL_STORAGE`].
pub const WRITE_EXTERNAL_STORAGE: &str = "android.permission.WRITE_EXTERNAL_STORAGE";
/// Body sensors in the background: not offered, a PC has none.
pub const BODY_SENSORS_BACKGROUND: &str = "android.permission.BODY_SENSORS_BACKGROUND";

/// Devices of the local network (ADR 0247).
pub const LOCAL_NETWORK: &str = "android.permission.ACCESS_LOCAL_NETWORK";
/// The question and the switch of [`LOCAL_NETWORK`]. The name is Andruna's:
/// on Android the permission belongs to the nearby devices, but the user is
/// asked for the home network apart, and an answer about Bluetooth does not
/// give it.
pub const LOCAL_NETWORK_GROUP: &str = "android.permission-group.LOCAL_NETWORK";
/// Internet sockets.
pub const INTERNET: &str = "android.permission.INTERNET";
/// The API level from which an app must be allowed [`LOCAL_NETWORK`]
/// (Android 17). Android gives it to an app that targets less, requests
/// [`INTERNET`] and does not mention it (`split-permission`).
pub const LOCAL_NETWORK_ASKED_FROM: u32 = 37;

/// The API level that made notifications a runtime permission and split
/// the storage permissions (Android 13).
pub const TIRAMISU: u32 = 33;

/// How an app comes to hold a permission that its protection level allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// From install.
    Install,
    /// From install until the user takes it back: notifications of an app
    /// that targets an API level below 33, or of a package of Andruna's.
    /// (Android asks for such an app when it makes its first channel.)
    UntilRefused,
    /// Only once the user allowed it.
    Ask,
    /// Not at all, and nobody is asked: the storage permissions from API 33
    /// on, and what an app would do in the background.
    Never,
}

/// [`rule`] for a package whose [`LOCAL_NETWORK`] Android `implied`: it has
/// that until the user takes it back.
pub fn rule_for(target_sdk: u32, own: bool, declared: bool, implied: bool, name: &str) -> Rule {
    // Every refusal can be made, so also by an app from before API 23.
    if name == LOCAL_NETWORK && (implied || target_sdk < RUNTIME_PERMISSIONS_SDK) {
        Rule::UntilRefused
    } else {
        rule(target_sdk, own, declared, name)
    }
}

/// The [`Rule`] of permission `name` for an app targeting `target_sdk`;
/// `own` for a package Andruna ships (microG), `declared` when a package
/// declares `name` as `dangerous`.
///
/// Andruna's own package gets what a phone's maker gives its own at
/// install, but still not what reaches the user's devices, location or
/// contacts: the groups that were asked for before ADR 0134's amendment.
pub fn rule(target_sdk: u32, own: bool, declared: bool, name: &str) -> Rule {
    let Some(p) = runtime(name) else {
        return if declared && target_sdk >= RUNTIME_PERMISSIONS_SDK {
            Rule::Ask
        } else {
            Rule::Install
        };
    };
    if name == POST_NOTIFICATIONS && (own || target_sdk < TIRAMISU) {
        return Rule::UntilRefused;
    }
    // Off until the user turns it on, also for an app that never asks
    // (ADR 0248).
    if name == BACKGROUND_LOCATION && !own {
        return Rule::Ask;
    }
    if target_sdk < RUNTIME_PERMISSIONS_SDK {
        return Rule::Install;
    }
    if own && (name == GET_ACCOUNTS || !ASKED_OF_OWN.contains(&p.group)) {
        return Rule::Install;
    }
    match name {
        READ_EXTERNAL_STORAGE | WRITE_EXTERNAL_STORAGE if target_sdk >= TIRAMISU => Rule::Never,
        BODY_SENSORS_BACKGROUND => Rule::Never,
        _ => Rule::Ask,
    }
}

const GET_ACCOUNTS: &str = "android.permission.GET_ACCOUNTS";

/// The groups that also Andruna's own package is asked for ([`rule`]).
const ASKED_OF_OWN: [&str; 5] = [
    "android.permission-group.MICROPHONE",
    "android.permission-group.CAMERA",
    "android.permission-group.NEARBY_DEVICES",
    LOCATION_GROUP,
    CONTACTS_GROUP,
];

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
        group: BACKGROUND_LOCATION_GROUP,
        one_time: false,
    },
    // Contacts (ADR 0231).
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
    // Android 10 gives an app its own accounts without it; the question is
    // the contacts', as on Android.
    RuntimePermission {
        name: "android.permission.GET_ACCOUNTS",
        group: CONTACTS_GROUP,
        one_time: false,
    },
    // Notifications (Android 13), see [`rule`].
    RuntimePermission {
        name: POST_NOTIFICATIONS,
        group: NOTIFICATIONS_GROUP,
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.READ_CALENDAR",
        group: "android.permission-group.CALENDAR",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.WRITE_CALENDAR",
        group: "android.permission-group.CALENDAR",
        one_time: false,
    },
    // Files: up to API 32 the storage group, from 33 the media groups.
    RuntimePermission {
        name: READ_EXTERNAL_STORAGE,
        group: "android.permission-group.STORAGE",
        one_time: false,
    },
    RuntimePermission {
        name: WRITE_EXTERNAL_STORAGE,
        group: "android.permission-group.STORAGE",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.READ_MEDIA_IMAGES",
        group: "android.permission-group.READ_MEDIA_VISUAL",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.READ_MEDIA_VIDEO",
        group: "android.permission-group.READ_MEDIA_VISUAL",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.READ_MEDIA_VISUAL_USER_SELECTED",
        group: "android.permission-group.READ_MEDIA_VISUAL",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.ACCESS_MEDIA_LOCATION",
        group: "android.permission-group.READ_MEDIA_VISUAL",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.READ_MEDIA_AUDIO",
        group: "android.permission-group.READ_MEDIA_AURAL",
        one_time: false,
    },
    // A PC has no telephony; the user is asked as on a tablet without it.
    RuntimePermission {
        name: "android.permission.READ_PHONE_STATE",
        group: "android.permission-group.PHONE",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.READ_PHONE_NUMBERS",
        group: "android.permission-group.PHONE",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.CALL_PHONE",
        group: "android.permission-group.PHONE",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.ANSWER_PHONE_CALLS",
        group: "android.permission-group.PHONE",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.ACCEPT_HANDOVER",
        group: "android.permission-group.PHONE",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.USE_SIP",
        group: "android.permission-group.PHONE",
        one_time: false,
    },
    RuntimePermission {
        name: "com.android.voicemail.permission.ADD_VOICEMAIL",
        group: "android.permission-group.PHONE",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.READ_CALL_LOG",
        group: "android.permission-group.CALL_LOG",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.WRITE_CALL_LOG",
        group: "android.permission-group.CALL_LOG",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.PROCESS_OUTGOING_CALLS",
        group: "android.permission-group.CALL_LOG",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.SEND_SMS",
        group: "android.permission-group.SMS",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.RECEIVE_SMS",
        group: "android.permission-group.SMS",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.READ_SMS",
        group: "android.permission-group.SMS",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.RECEIVE_MMS",
        group: "android.permission-group.SMS",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.RECEIVE_WAP_PUSH",
        group: "android.permission-group.SMS",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.READ_CELL_BROADCASTS",
        group: "android.permission-group.SMS",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.BODY_SENSORS",
        group: "android.permission-group.SENSORS",
        one_time: false,
    },
    RuntimePermission {
        name: BODY_SENSORS_BACKGROUND,
        group: "android.permission-group.SENSORS",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.ACTIVITY_RECOGNITION",
        group: "android.permission-group.ACTIVITY_RECOGNITION",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.NEARBY_WIFI_DEVICES",
        group: "android.permission-group.NEARBY_DEVICES",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.UWB_RANGING",
        group: "android.permission-group.NEARBY_DEVICES",
        one_time: false,
    },
    RuntimePermission {
        name: "android.permission.RANGING",
        group: "android.permission-group.NEARBY_DEVICES",
        one_time: false,
    },
    // The home network (ADR 0247), asked for apart from its group.
    RuntimePermission {
        name: LOCAL_NETWORK,
        group: LOCAL_NETWORK_GROUP,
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

    /// Whether the user has not taken `name` back ([`Rule::UntilRefused`]).
    pub fn not_refused(&self, name: &str) -> bool {
        self.is_granted(name) || self.denials(name) == 0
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

    /// Drops every answer for the permissions `names`.
    pub fn forget(&mut self, names: &[String]) {
        self.granted.retain(|p| !names.contains(p));
        self.once.retain(|p| !names.contains(p));
        self.denials.retain(|(p, _)| !names.contains(p));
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
    pub fn retain_requested(&mut self, requested: &[String], target_sdk: u32) {
        let keep = |p: &String| requested.contains(p);
        self.granted.retain(keep);
        self.once.retain(keep);
        self.denials.retain(|(p, _)| requested.contains(p));
        self.allowed_ops.retain(|o| {
            SPECIAL
                .iter()
                .any(|s| s.op == o && requests_access(requested, target_sdk, s.permission))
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
    if name == BACKGROUND_LOCATION
        && !holds(rec, declared, FINE_LOCATION)
        && !holds(rec, declared, COARSE_LOCATION)
    {
        return false;
    }
    let own = is_own(rec);
    let dangerous = declared.declared_dangerous(name);
    let implied = rec.local_network_implied;
    match rule_for(rec.target_sdk, own, dangerous, implied, name) {
        Rule::Install => true,
        Rule::UntilRefused => rec.runtime.not_refused(name),
        Rule::Ask => rec.runtime.is_granted(name),
        // Only an earlier version could store a grant.
        Rule::Never => false,
    }
}

/// Whether the package is one Andruna ships, for [`rule`].
pub fn is_own(rec: &PackageRecord) -> bool {
    rec.system || crate::protection::is_microg(rec)
}

/// The version of what a record keeps of an app's permissions: 1 since
/// notifications are asked for ([`adopt`]), 2 since [`requested`] looks at
/// `maxSdkVersion` ([`crate::store::Store::write_missing_links`]).
pub const RULES: u32 = 2;

/// The permissions the package of `m` requests on this Android version:
/// without those only for earlier ones (`maxSdkVersion`), with those it
/// requests without saying so.
pub fn requested(m: &crate::manifest::Manifest) -> Vec<String> {
    let mut p = m
        .permissions
        .iter()
        .filter(|p| p.max_sdk.is_none_or(|max| max >= crate::PLATFORM_SDK))
        .map(|p| p.name.clone())
        .collect();
    add_implied(m.target_sdk, &mut p);
    p
}

/// What Android adds to what a package requests: reading files to writing
/// them, and notifications to a package that targets an API level below 33.
fn add_implied(target_sdk: u32, permissions: &mut Vec<String>) {
    let has = |p: &[String], name: &str| p.iter().any(|p| p == name);
    if has(permissions, WRITE_EXTERNAL_STORAGE) && !has(permissions, READ_EXTERNAL_STORAGE) {
        permissions.push(READ_EXTERNAL_STORAGE.to_string());
    }
    if target_sdk < TIRAMISU && !has(permissions, POST_NOTIFICATIONS) {
        permissions.push(POST_NOTIFICATIONS.to_string());
    }
}

/// Adds to what `rec` requests what Android adds to an older app's
/// ([`imply_local_network`], [`BACKGROUND_LOCATION_SPLIT`]); whether it changed
/// the record.
pub fn imply(rec: &mut PackageRecord) -> bool {
    let has = |name: &str| rec.permissions.iter().any(|p| p == name);
    let background = rec.target_sdk < BACKGROUND_LOCATION_SPLIT
        && (has(FINE_LOCATION) || has(COARSE_LOCATION))
        && !has(BACKGROUND_LOCATION);
    if background {
        rec.permissions.push(BACKGROUND_LOCATION.to_string());
    }
    imply_local_network(rec) || background
}

/// Adds [`LOCAL_NETWORK`] to what `rec` requests where Android does: the
/// package targets an API level below 37, requests [`INTERNET`] and does not
/// mention the other. Whether it changed the record.
fn imply_local_network(rec: &mut PackageRecord) -> bool {
    let has = |name: &str| rec.permissions.iter().any(|p| p == name);
    if rec.target_sdk >= LOCAL_NETWORK_ASKED_FROM || !has(INTERNET) || has(LOCAL_NETWORK) {
        return false;
    }
    rec.permissions.push(LOCAL_NETWORK.to_string());
    rec.local_network_implied = true;
    true
}

/// Gives the installed `rec` the `permissions` its APK turned out to
/// request. The user who allowed it to write files allowed reading them,
/// whatever it was called then, unless they answered that apart.
pub fn set_requested(rec: &mut PackageRecord, permissions: Vec<String>) {
    rec.permissions = permissions;
    rec.local_network_implied = false;
    imply(rec);
    let has = |name: &str| rec.permissions.iter().any(|p| p == name);
    if has(WRITE_EXTERNAL_STORAGE)
        && has(READ_EXTERNAL_STORAGE)
        && !rec.runtime.is_granted(READ_EXTERNAL_STORAGE)
        && rec.runtime.denials(READ_EXTERNAL_STORAGE) == 0
        && rec
            .runtime
            .granted
            .iter()
            .any(|p| p == WRITE_EXTERNAL_STORAGE)
    {
        rec.runtime.grant(READ_EXTERNAL_STORAGE, false);
    }
}

/// Brings the record of a package installed before notifications were asked
/// for to the first [`RULES`]; whether it changed. Its notifications stay on, as
/// Android 13 kept those of the apps a phone already had. The other groups
/// are asked for at the app's next request.
pub fn adopt(rec: &mut PackageRecord) -> bool {
    if rec.rules >= 1 {
        return imply(rec);
    }
    let mut permissions = std::mem::take(&mut rec.permissions);
    add_implied(rec.target_sdk, &mut permissions);
    set_requested(rec, permissions);
    if rec.target_sdk >= TIRAMISU
        && rec.permissions.iter().any(|p| p == POST_NOTIFICATIONS)
        && rec.runtime.not_refused(POST_NOTIFICATIONS)
    {
        rec.runtime.grant(POST_NOTIFICATIONS, false);
    }
    rec.rules = 1;
    true
}

/// The answers an update `new` of the installed `now` starts with: those
/// for what it still requests. When it begins to target API 33,
/// notifications that were on stay on, and what the user allowed for files
/// holds for the media permissions that take its place; when it goes back,
/// notifications nobody allowed stay off.
pub fn after_update(now: &PackageRecord, new: &PackageRecord) -> RuntimeState {
    let mut state = now.runtime.clone();
    if now.target_sdk < TIRAMISU
        && new.target_sdk >= TIRAMISU
        && now.permissions.iter().any(|p| p == POST_NOTIFICATIONS)
        && state.not_refused(POST_NOTIFICATIONS)
    {
        state.grant(POST_NOTIFICATIONS, false);
    }
    if now.target_sdk < TIRAMISU
        && new.target_sdk >= TIRAMISU
        && holds_storage(now)
        && now.target_sdk >= RUNTIME_PERMISSIONS_SDK
    {
        for p in MEDIA {
            // Its own answer, if there was one, counts.
            if state.denials(p) == 0 {
                state.grant(p, false);
            }
        }
    }
    if now.target_sdk >= TIRAMISU
        && new.target_sdk < TIRAMISU
        && !is_own(new)
        && !state.is_granted(POST_NOTIFICATIONS)
        && state.denials(POST_NOTIFICATIONS) == 0
    {
        state.deny(POST_NOTIFICATIONS);
    }
    state.retain_requested(&new.permissions, new.target_sdk);
    state
}

/// What [`READ_EXTERNAL_STORAGE`] became from API 33 on.
const MEDIA: [&str; 3] = [
    "android.permission.READ_MEDIA_IMAGES",
    "android.permission.READ_MEDIA_VIDEO",
    "android.permission.READ_MEDIA_AUDIO",
];

/// Whether the user allowed the app to read files, or to write them, which
/// includes it; not only this time.
fn holds_storage(rec: &PackageRecord) -> bool {
    [READ_EXTERNAL_STORAGE, WRITE_EXTERNAL_STORAGE]
        .iter()
        .any(|s| {
            rec.permissions.iter().any(|p| p == s) && rec.runtime.granted.iter().any(|p| p == s)
        })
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
        for p in [FINE_LOCATION, COARSE_LOCATION] {
            assert_eq!(runtime(p).unwrap().group, LOCATION_GROUP);
        }
        // All the time: a question of its own, and nothing without the other.
        let background = runtime(BACKGROUND_LOCATION).unwrap();
        assert_eq!(background.group, BACKGROUND_LOCATION_GROUP);
        assert!(!background.one_time);
        let mut r = r;
        r.runtime.grant(BACKGROUND_LOCATION, false);
        assert_eq!(granted(&r), vec![NET]);
        r.runtime.grant(COARSE_LOCATION, false);
        assert_eq!(granted(&r), vec![NET, COARSE_LOCATION, BACKGROUND_LOCATION]);
        // An app from before API 29 requests it without saying so, and has
        // it only once the user says so.
        for (sdk, asks) in [(22, true), (28, true), (29, false)] {
            let mut old = rec(sdk, &[COARSE_LOCATION]);
            old.runtime.grant(COARSE_LOCATION, false);
            assert_eq!(imply(&mut old), asks);
            assert!(!imply(&mut old));
            assert_eq!(granted(&old), vec![COARSE_LOCATION]);
            old.runtime.grant(BACKGROUND_LOCATION, false);
            assert_eq!(holds(&old, BACKGROUND_LOCATION), asks);
        }
        assert!(!imply(&mut rec(28, &[MIC])));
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
            r.runtime
                .retain_requested(&r.permissions.clone(), r.target_sdk);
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

    /// Every `dangerous` permission of the platform is asked for, except
    /// those named here.
    #[test]
    fn every_dangerous_permission_has_a_group() {
        let without: Vec<&str> = crate::protection::dangerous()
            .filter(|n| runtime(n).is_none())
            .map(|n| n.trim_start_matches("android.permission."))
            .collect();
        assert_eq!(
            without,
            [
                // Headsets.
                "EYE_TRACKING_COARSE",
                "EYE_TRACKING_FINE",
                "FACE_TRACKING",
                "HAND_TRACKING",
                "HEAD_TRACKING",
                "SCENE_UNDERSTANDING_COARSE",
                "SCENE_UNDERSTANDING_FINE",
            ]
        );
        for p in RUNTIME {
            assert_eq!(RUNTIME.iter().filter(|q| q.name == p.name).count(), 1);
        }
    }

    #[test]
    fn rules_follow_the_target_and_the_package() {
        let r = |sdk, own, n| rule(sdk, own, false, n);
        const CALENDAR: &str = "android.permission.READ_CALENDAR";
        for (sdk, name, want) in [
            (22, CALENDAR, Rule::Install),
            (23, CALENDAR, Rule::Ask),
            (22, POST_NOTIFICATIONS, Rule::UntilRefused),
            (32, POST_NOTIFICATIONS, Rule::UntilRefused),
            (33, POST_NOTIFICATIONS, Rule::Ask),
            (22, READ_EXTERNAL_STORAGE, Rule::Install),
            (32, READ_EXTERNAL_STORAGE, Rule::Ask),
            (33, READ_EXTERNAL_STORAGE, Rule::Never),
            (33, WRITE_EXTERNAL_STORAGE, Rule::Never),
            (22, BACKGROUND_LOCATION, Rule::Ask),
            (34, BACKGROUND_LOCATION, Rule::Ask),
            (36, NET, Rule::Install),
        ] {
            assert_eq!(r(sdk, false, name), want, "{sdk} {name}");
        }
        for (name, want) in [
            (CALENDAR, Rule::Install),
            (GET_ACCOUNTS, Rule::Install),
            (POST_NOTIFICATIONS, Rule::UntilRefused),
            (READ_CONTACTS, Rule::Ask),
            (FINE_LOCATION, Rule::Ask),
            (BACKGROUND_LOCATION, Rule::Install),
            (MIC, Rule::Ask),
        ] {
            assert_eq!(r(36, true, name), want, "own {name}");
        }
    }

    /// Notifications of the apps installed before they were asked for stay
    /// on; the user's answers count, and nothing else is given.
    #[test]
    fn an_older_record_keeps_its_notifications() {
        const CALENDAR: &str = "android.permission.READ_CALENDAR";
        let old = |sdk, perms: &[&str]| {
            let mut r = rec(sdk, perms);
            r.rules = 0;
            r
        };
        let mut r = old(34, &[NET, POST_NOTIFICATIONS, CALENDAR]);
        assert!(!holds(&r, POST_NOTIFICATIONS));
        assert!(adopt(&mut r) && !adopt(&mut r));
        assert_eq!(granted(&r), [NET, POST_NOTIFICATIONS, LOCAL_NETWORK]);
        // Not requested: not given. One the user refused: neither.
        let mut r = old(34, &[NET]);
        assert!(adopt(&mut r));
        assert_eq!(granted(&r), [NET, LOCAL_NETWORK]);
        // An older target requests it without saying so.
        let mut r = old(30, &[NET]);
        assert!(adopt(&mut r));
        assert_eq!(granted(&r), [NET, POST_NOTIFICATIONS, LOCAL_NETWORK]);
        r.runtime.deny(POST_NOTIFICATIONS);
        assert_eq!(granted(&r), [NET, LOCAL_NETWORK]);
        // A new install targeting API 33 asks.
        let r = rec(34, &[NET, POST_NOTIFICATIONS]);
        assert_eq!(granted(&r), [NET]);
    }

    #[test]
    fn an_update_to_api_33_keeps_notifications_that_were_on() {
        let now = rec(32, &[POST_NOTIFICATIONS, MIC]);
        let new = rec(33, &[POST_NOTIFICATIONS]);
        assert_eq!(after_update(&now, &new).granted, [POST_NOTIFICATIONS]);
        assert!(after_update(&now, &rec(33, &[NET])).granted.is_empty());
        let mut refused = now.clone();
        refused.runtime.deny(POST_NOTIFICATIONS);
        let s = after_update(&refused, &new);
        assert!(!s.is_granted(POST_NOTIFICATIONS));
        assert_eq!(s.denials(POST_NOTIFICATIONS), 1);
        // From 33 on the user's answer is what counts.
        assert!(after_update(&new, &new).granted.is_empty());
        // Going back below 33 and up again does not turn them on.
        let mut back = rec(32, &[POST_NOTIFICATIONS]);
        back.runtime = after_update(&new, &back);
        assert!(!holds(&back, POST_NOTIFICATIONS));
        let mut again = new.clone();
        again.runtime = after_update(&back, &again);
        assert!(!holds(&again, POST_NOTIFICATIONS));
        // Allowed ones stay.
        let mut on = new.clone();
        on.runtime.grant(POST_NOTIFICATIONS, false);
        back.runtime = after_update(&on, &back);
        assert!(holds(&back, POST_NOTIFICATIONS));
    }

    #[test]
    fn an_update_to_api_33_keeps_the_files_the_user_allowed() {
        let mut now = rec(32, &[READ_EXTERNAL_STORAGE]);
        let new = rec(33, &[READ_EXTERNAL_STORAGE, MEDIA[0], MEDIA[2]]);
        assert!(after_update(&now, &new).granted.is_empty());
        now.runtime.grant(READ_EXTERNAL_STORAGE, true);
        assert!(!after_update(&now, &new).is_granted(MEDIA[0]));
        now.runtime.grant(READ_EXTERNAL_STORAGE, false);
        let mut r = new.clone();
        r.runtime = after_update(&now, &new);
        assert_eq!(granted(&r), [MEDIA[0], MEDIA[2]]);
        // One it does not request is not kept, and an answer counts.
        assert!(!r.runtime.is_granted(MEDIA[1]));
        now.runtime.deny(MEDIA[2]);
        assert!(!after_update(&now, &new).is_granted(MEDIA[2]));
        // From 33 on the old permission gives nothing.
        let mut later = rec(33, &[READ_EXTERNAL_STORAGE]);
        later.runtime.grant(READ_EXTERNAL_STORAGE, false);
        assert!(!after_update(&later, &new).is_granted(MEDIA[0]));
    }

    #[test]
    fn who_may_write_files_may_read_them() {
        // From an earlier release: only the grant to write.
        let mut old = rec(30, &[WRITE_EXTERNAL_STORAGE]);
        old.runtime.grant(WRITE_EXTERNAL_STORAGE, false);
        old.rules = 0;
        let mut now = old.clone();
        assert!(adopt(&mut now));
        assert!(holds(&now, READ_EXTERNAL_STORAGE));
        // An update to API 33 keeps it for the media permissions, also from
        // a record without the grant to read.
        let new = rec(33, &[MEDIA[0]]);
        for r in [&now, &old] {
            assert!(after_update(r, &new).is_granted(MEDIA[0]));
        }
        // Not when the user refused reading, or never allowed writing.
        let mut refused = old.clone();
        refused.runtime.deny(READ_EXTERNAL_STORAGE);
        adopt(&mut refused);
        assert!(!holds(&refused, READ_EXTERNAL_STORAGE));
        let mut unasked = rec(30, &[WRITE_EXTERNAL_STORAGE]);
        unasked.rules = 0;
        adopt(&mut unasked);
        assert!(!holds(&unasked, READ_EXTERNAL_STORAGE));
    }

    #[test]
    fn writing_files_implies_reading_them() {
        let mut p = vec![WRITE_EXTERNAL_STORAGE.to_string()];
        add_implied(34, &mut p);
        assert_eq!(p, [WRITE_EXTERNAL_STORAGE, READ_EXTERNAL_STORAGE]);
        add_implied(34, &mut p);
        assert_eq!(p.len(), 2);
    }

    /// An access asked for without a permission (an app older than the
    /// permission) outlives an update.
    #[test]
    fn an_update_keeps_an_access_the_app_need_not_request() {
        let op = special(REQUEST_INSTALL_PACKAGES).unwrap().op;
        let mut now = rec(25, &[NET]);
        now.runtime.allow_op(op);
        assert!(after_update(&now, &now).op_allowed(op));
        assert!(!after_update(&now, &rec(26, &[NET])).op_allowed(op));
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
        s.retain_requested(&[NET.to_string()], 34);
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
        r.runtime.retain_requested(&[NET.to_string()], 34);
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

    /// The local network (ADR 0247): Android 17's rules by the target, the
    /// user's answer over an update, and records written before it.
    #[test]
    fn the_local_network_follows_the_target_and_the_answer() {
        let made = |sdk, perms: &[&str]| {
            let mut r = rec(sdk, perms);
            imply_local_network(&mut r);
            r
        };
        // Below 37 it comes with INTERNET, until the user takes it back.
        for sdk in [22, 30, 36] {
            let mut r = made(sdk, &[INTERNET]);
            assert!(r.local_network_implied && holds(&r, LOCAL_NETWORK));
            assert!(!imply_local_network(&mut r));
            r.runtime.deny(LOCAL_NETWORK);
            assert!(!holds(&r, LOCAL_NETWORK), "{sdk}");
            assert!(holds(&r, INTERNET));
        }
        // Not without INTERNET, and one that names it is asked, as is
        // every app from 37 on; one that does not name it there never has it.
        assert!(!holds(&made(36, &[MIC]), LOCAL_NETWORK));
        for sdk in [36, 37] {
            let mut r = made(sdk, &[INTERNET, LOCAL_NETWORK]);
            assert!(!r.local_network_implied && !holds(&r, LOCAL_NETWORK));
            r.runtime.grant(LOCAL_NETWORK, false);
            assert!(holds(&r, LOCAL_NETWORK));
        }
        let mut silent = made(37, &[INTERNET]);
        silent.runtime.grant(LOCAL_NETWORK, false);
        assert!(!holds(&silent, LOCAL_NETWORK));
        // An update keeps an answer; what nobody answered is asked from 37.
        let new = made(37, &[INTERNET, LOCAL_NETWORK]);
        let mut now = made(36, &[INTERNET]);
        assert_eq!(after_update(&now, &new), RuntimeState::default());
        now.runtime.deny(LOCAL_NETWORK);
        assert_eq!(after_update(&now, &new).denials(LOCAL_NETWORK), 1);
        let mut on = new.clone();
        on.runtime.grant(LOCAL_NETWORK, false);
        assert!(after_update(&on, &new).is_granted(LOCAL_NETWORK));
        // A record from before, in the first pass and in a later one.
        for rules in [0, RULES] {
            let mut old = rec(34, &[INTERNET]);
            old.rules = rules;
            assert!(adopt(&mut old) && holds(&old, LOCAL_NETWORK), "{rules}");
            assert!(!adopt(&mut old));
        }
        // Bluetooth allowed is not the home network allowed.
        assert_ne!(
            runtime(LOCAL_NETWORK).unwrap().group,
            runtime("android.permission.BLUETOOTH_SCAN").unwrap().group
        );
    }
}
