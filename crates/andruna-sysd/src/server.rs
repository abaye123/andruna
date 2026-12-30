//! The pipe server: accepts clients and answers their requests.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use andruna_ipc::proto::{self, DecodeError};
use andruna_ipc::{
    Connection, ErrorCode, PROTOCOL_VERSION, PipeListener, Request, Response, Status, Waker,
};

use crate::activity::Activity;
use crate::dialogs::{ReportError, RequestError};
use crate::supervisor::{StartOrigin, Supervisor};
use crate::{Layout, diagnostics, info, pkg, warn};

/// Most client connections served at once.
pub const MAX_CONNECTIONS: u32 = 64;

/// What the request handlers work with.
pub struct Context {
    pub layout: Layout,
    pub activity: Arc<Activity>,
    pub supervisor: Arc<Supervisor>,
    /// The package store (andruna-pkg).
    pub store: Arc<andruna_pkg::store::Store>,
    pub started: Instant,
    /// `--test-dialogs`: clients may queue dialogs with `RequestDialog`.
    pub test_dialogs: bool,
    /// A development or test instance (`--root`): the app sweep's
    /// automation (`InjectTouch`, `DumpViews`) is answered.
    pub test_automation: bool,
    /// Installs that report progress (`BeginInstall`).
    pub installs: Arc<crate::installs::Installs>,
}

impl Context {
    /// `BeginInstall`, or `BeginInstallDeletingData` with the version the
    /// user agreed to delete the kept data of.
    fn begin_install(
        &self,
        peer_pid: Option<u32>,
        paths: &[String],
        delete_data_of: Option<u64>,
    ) -> Response {
        // Only a known process can follow its install.
        let Some(owner) = peer_pid else {
            return Response::error(ErrorCode::NotPermitted, "the caller's process is not known");
        };
        match pkg::paths(paths) {
            Ok(paths) => self.installs.begin(
                owner,
                crate::installs::Work {
                    store: self.store.clone(),
                    supervisor: self.supervisor.clone(),
                    activity: self.activity.clone(),
                    part: andruna_pkg::store::InstallPart {
                        delete_data_of,
                        ..andruna_pkg::store::InstallPart::full(&paths)
                    },
                },
            ),
            Err(r) => *r,
        }
    }

    /// Answers one request from an unknown process.
    pub fn handle(&self, req: Request) -> Response {
        self.handle_from(req, None)
    }

    /// Answers one request from the process `peer_pid`, when known.
    pub fn handle_from(&self, req: Request, peer_pid: Option<u32>) -> Response {
        match req {
            Request::Ping => Response::Pong {
                protocol: PROTOCOL_VERSION,
            },
            Request::Status => {
                let (connections, hosts) = self.activity.counts();
                Response::Status(Status {
                    pid: std::process::id(),
                    uptime_ms: self.started.elapsed().as_millis() as u64,
                    connections,
                    hosts,
                    idle_timeout_ms: self.activity.timeout().as_millis() as u64,
                    version: env!("CARGO_PKG_VERSION").to_string(),
                })
            }
            Request::StartPackage { package } => match self.supervisor.start_from(
                &package,
                None,
                &StartOrigin::client("StartPackage", peer_pid),
            ) {
                Ok((pid, already_running)) => Response::Started {
                    pid,
                    already_running,
                },
                Err(f) => {
                    info!(
                        "start_package_refused",
                        package = package,
                        code = format!("{:?}", f.code),
                        reason = f.message
                    );
                    Response::error(f.code, f.message)
                }
            },
            Request::FocusWindow { package } => match self.supervisor.focus(&package) {
                Ok(()) => Response::Focused,
                Err(f) => Response::error(f.code, f.message),
            },
            Request::ListPackages => pkg::list_names(&self.store),
            Request::InspectPackage { paths, locale } => pkg::inspect(&self.store, &paths, &locale),
            Request::InstallPackage { paths } => pkg::install(self, &paths),
            Request::UninstallPackage { package, keep_data } => {
                pkg::uninstall(self, &package, keep_data)
            }
            Request::ListPackageInfo { locale } => pkg::list_info(&self.store, &locale),
            Request::ClearPackageData {
                package,
                cache_only,
            } => pkg::clear_data(self, &package, cache_only),
            Request::WaitEvents {
                epoch,
                after,
                timeout_ms,
            } => self.supervisor.events().wait(
                epoch,
                after,
                Duration::from_millis(u64::from(timeout_ms.min(proto::MAX_WAIT_MS))),
            ),
            Request::InjectTouch {
                package,
                action,
                x,
                y,
            } => {
                if !self.test_automation {
                    return Response::error(
                        ErrorCode::NotPermitted,
                        "test automation is answered by a development or test instance only",
                    );
                }
                let wm = self.supervisor.windows();
                let Some(window) = wm.window_of(&package) else {
                    return Response::error(
                        ErrorCode::NotRunning,
                        format!("{package} has no task window"),
                    );
                };
                match wm
                    .compositor()
                    .and_then(|c| c.inject_touch(window, action, x as f32, y as f32))
                {
                    Ok(()) => Response::Injected,
                    Err(e) => Response::error(ErrorCode::Internal, e.to_string()),
                }
            }
            Request::DumpViews { package } => {
                if !self.test_automation {
                    return Response::error(
                        ErrorCode::NotPermitted,
                        "test automation is answered by a development or test instance only",
                    );
                }
                let Some(server) = self.supervisor.system_server() else {
                    return Response::error(
                        ErrorCode::NotRunning,
                        "the system server does not run",
                    );
                };
                match server.dump_views(&package, Duration::from_secs(10)) {
                    Ok(mut text) => {
                        text.truncate(proto::MAX_FRAME - 64);
                        Response::Views { text }
                    }
                    Err(e) => Response::error(ErrorCode::NotRunning, e),
                }
            }
            Request::GetMissingFunctions { package } => {
                if !andruna_ipc::is_valid_package_name(&package) {
                    return Response::error(
                        ErrorCode::InvalidPackageName,
                        format!("`{package}` is not a valid package name"),
                    );
                }
                match diagnostics::read(&self.layout.diagnostics_dir(), &package) {
                    Ok((updated_ms, entries)) => Response::MissingFunctions {
                        updated_ms,
                        entries,
                    },
                    Err(e) => Response::error(
                        ErrorCode::Internal,
                        format!("cannot read the counters: {e}"),
                    ),
                }
            }
            Request::ReportMissingFunctions { entries } => {
                // The package is the one sysd started this process for;
                // nothing the caller says about itself is trusted.
                let Some(package) = peer_pid.and_then(|p| self.supervisor.package_for_pid(p))
                else {
                    return Response::error(
                        ErrorCode::NotPermitted,
                        "only app processes started by sysd report missing functions",
                    );
                };
                match diagnostics::add(&self.layout.diagnostics_dir(), &package, &entries) {
                    Ok(()) => Response::Reported,
                    Err(e) => Response::error(
                        ErrorCode::Internal,
                        format!("cannot write the counters: {e}"),
                    ),
                }
            }
            Request::WaitDialog { locale, timeout_ms } => {
                self.wait_dialog(peer_pid, &locale, timeout_ms)
            }
            Request::DialogShown { id } => {
                let Some(pid) = self.dialog_host(peer_pid) else {
                    return not_a_dialog_host();
                };
                match self.supervisor.dialogs().shown(pid, id) {
                    Ok((package, shown_us)) => {
                        info!(
                            "dialog_shown",
                            id = id,
                            package = package,
                            manager_pid = pid,
                            shown_ms = format!("{:.1}", shown_us as f64 / 1000.0)
                        );
                        Response::DialogShownNoted
                    }
                    Err(e) => report_error(e, id),
                }
            }
            Request::FinishDialog { id, choice } => {
                let Some(pid) = self.dialog_host(peer_pid) else {
                    return not_a_dialog_host();
                };
                match self.supervisor.dialogs().finish(pid, id, choice) {
                    Ok(d) => {
                        info!(
                            "dialog_finished",
                            id = id,
                            package = d.package,
                            kind = dialog_kind(&d.body),
                            choice = choice
                        );
                        Response::DialogFinished
                    }
                    Err(e) => report_error(e, id),
                }
            }
            Request::GetLocationSettings { package } => {
                if !package.is_empty() && !andruna_ipc::is_valid_package_name(&package) {
                    return Response::error(
                        ErrorCode::InvalidPackageName,
                        format!("`{package}` is not a package name"),
                    );
                }
                let l = self.supervisor.location();
                let windows = l.windows_location(crate::location::PROBE_TIMEOUT);
                let (_, gnss) = l.status();
                let (app, all) = l.manual_settings(&package);
                Response::LocationSettings {
                    windows,
                    gnss,
                    app,
                    all,
                    uses: l.uses(&package),
                }
            }
            Request::SetManualLocation { package, location } => {
                // The user's choice, from the manager: an app may not set
                // its own location.
                if self.dialog_host(peer_pid).is_none() && peer_pid.is_some() {
                    return Response::error(
                        ErrorCode::NotPermitted,
                        "app processes do not choose locations",
                    );
                }
                if !package.is_empty() && !andruna_ipc::is_valid_package_name(&package) {
                    return Response::error(
                        ErrorCode::InvalidPackageName,
                        format!("`{package}` is not a package name"),
                    );
                }
                if location.as_ref().is_some_and(|l| !l.is_valid()) {
                    return Response::error(ErrorCode::Malformed, "the location is out of range");
                }
                match self.supervisor.location().set_manual(&package, location) {
                    Ok(()) => Response::ManualLocationSet,
                    Err(e) => {
                        crate::location::log_store_error(&package, &e);
                        Response::error(ErrorCode::Internal, format!("cannot store it: {e}"))
                    }
                }
            }
            Request::FinishPicker { id, paths } => {
                let Some(pid) = self.dialog_host(peer_pid) else {
                    return not_a_dialog_host();
                };
                let n = paths.len();
                match self.supervisor.dialogs().finish_picked(pid, id, paths) {
                    Ok(d) => {
                        info!(
                            "dialog_finished",
                            id = id,
                            package = d.package,
                            kind = dialog_kind(&d.body),
                            paths = n
                        );
                        Response::DialogFinished
                    }
                    Err(e) => report_error(e, id),
                }
            }
            Request::RequestDialog {
                package,
                body,
                timeout_ms,
            } => self.request_dialog(peer_pid, package, body, timeout_ms),
            Request::StartWithWindow {
                package,
                activity,
                starting_window,
            } => {
                // Only a window of the process that asks (ADR 0165).
                let wm = self.supervisor.windows();
                if let Some(pid) = peer_pid {
                    wm.offer_starting_window(
                        &package,
                        Some(andruna_compositor::compositor::StartingWindow {
                            hwnd: starting_window as isize,
                            pid,
                        }),
                    );
                }
                let r = self.supervisor.start_from(
                    &package,
                    Some(activity.as_str()).filter(|a| !a.is_empty()),
                    &StartOrigin::client("StartWithWindow", peer_pid),
                );
                // An offer no window took (the app ran already, or opens
                // no window) is withdrawn.
                wm.offer_starting_window(&package, None);
                match r {
                    Ok((pid, already_running)) => Response::Started {
                        pid,
                        already_running,
                    },
                    Err(f) => {
                        info!(
                            "start_package_refused",
                            package = package,
                            activity = activity,
                            code = format!("{:?}", f.code),
                            reason = f.message
                        );
                        Response::error(f.code, f.message)
                    }
                }
            }
            Request::OpenShortcut { package, id } => {
                match self.supervisor.open_shortcut(&package, &id, peer_pid) {
                    Ok((pid, already_running)) => Response::Started {
                        pid,
                        already_running,
                    },
                    Err(f) => {
                        info!(
                            "open_shortcut_refused",
                            package = package,
                            code = format!("{:?}", f.code),
                            reason = f.message
                        );
                        Response::error(f.code, f.message)
                    }
                }
            }
            Request::ClickNotification { package, id, tag } => {
                match self
                    .supervisor
                    .click_notification(&package, id, &tag, peer_pid)
                {
                    Ok((pid, already_running)) => Response::Started {
                        pid,
                        already_running,
                    },
                    Err(f) => {
                        info!(
                            "click_notification_refused",
                            package = package,
                            id = id,
                            code = format!("{:?}", f.code),
                            reason = f.message
                        );
                        Response::error(f.code, f.message)
                    }
                }
            }
            Request::PressNotificationAction {
                package,
                id,
                tag,
                index,
                key,
                text,
            } => {
                let press = crate::framework::ActionPress {
                    id,
                    tag: &tag,
                    index,
                    key,
                    text: &text,
                };
                match self
                    .supervisor
                    .press_notification_action(&package, &press, peer_pid)
                {
                    Ok((pid, already_running)) => Response::Started {
                        pid,
                        already_running,
                    },
                    Err(f) => {
                        info!(
                            "notification_action_refused",
                            package = package,
                            id = id,
                            code = format!("{:?}", f.code),
                            reason = f.message
                        );
                        Response::error(f.code, f.message)
                    }
                }
            }
            Request::WaitTaskWindow {
                package,
                timeout_ms,
            } => Response::TaskWindow {
                state: self.supervisor.windows().wait_shown(
                    &package,
                    Duration::from_millis(u64::from(timeout_ms.min(proto::MAX_WAIT_MS))),
                ),
            },
            Request::BeginInstall { paths } => self.begin_install(peer_pid, &paths, None),
            Request::BeginInstallDeletingData {
                paths,
                data_version_code,
            } => self.begin_install(peer_pid, &paths, Some(data_version_code)),
            Request::WaitInstall {
                install,
                after,
                timeout_ms,
            } => match peer_pid {
                Some(owner) => self.installs.wait(owner, install, after, timeout_ms),
                None => Response::error(ErrorCode::UnknownInstall, "the caller is not known"),
            },
            Request::CancelInstall { install } => match peer_pid {
                Some(owner) => self.installs.cancel(owner, install),
                None => Response::error(ErrorCode::UnknownInstall, "the caller is not known"),
            },
            Request::GetInstallerSource { package } => {
                crate::installer_source::handle(self, &package, None)
            }
            Request::SetInstallerSource { package, choice } => {
                crate::installer_source::handle(self, &package, Some(choice))
            }
            Request::GetDesktopShortcut { package } => {
                crate::pkg::desktop_shortcut(&self.store, &package, None)
            }
            Request::SetDesktopShortcut { package, on } => {
                crate::pkg::desktop_shortcut(&self.store, &package, Some(on))
            }
            Request::GetAppNetwork { .. }
            | Request::SetAppProxy { .. }
            | Request::SetAppAdapter { .. } => crate::app_network::handle(self, req, peer_pid),
            Request::GetSiteLinks { .. }
            | Request::SetSiteLinks { .. }
            | Request::CheckSiteLinks { .. } => crate::site_links::handle(self, req, peer_pid),
            Request::GetAppLinks { .. }
            | Request::SetAppLinks { .. }
            | Request::OpenLink { .. } => crate::links::handle(self, req, peer_pid),
            Request::ListRunningApps | Request::StopApp { .. } => {
                crate::running::handle(self, req, peer_pid)
            }
            Request::GetPermissions { package } => {
                crate::permissions::handle(self, &package, None, peer_pid)
            }
            Request::SetPermission {
                package,
                name,
                allowed,
            } => crate::permissions::handle(self, &package, Some((&name, allowed)), peer_pid),
            Request::Passwords(r) => {
                if !self.manages_passwords(peer_pid) {
                    return Response::error(
                        ErrorCode::NotPermitted,
                        "this process does not manage saved passwords",
                    );
                }
                let describe =
                    |package: &str, locale: &str| pkg::label_and_icon(&self.store, package, locale);
                match self.supervisor.passwords().manage(peer_pid, r, &describe) {
                    Ok(r) => Response::Passwords(r),
                    Err((code, message)) => Response::error(code, message),
                }
            }
            Request::Backup(r) => {
                if !self.manages_passwords(peer_pid) {
                    return Response::error(
                        ErrorCode::NotPermitted,
                        "this process does not save or restore an app's data",
                    );
                }
                crate::backup::handle(self, r, peer_pid.unwrap_or(0))
            }
            Request::Accounts(r) => {
                if !self.manages_passwords(peer_pid) {
                    return Response::error(
                        ErrorCode::NotPermitted,
                        "this process does not manage the accounts",
                    );
                }
                self.accounts(r)
            }
            Request::GetGoogleAccount => self.google(peer_pid, |g| Ok(g.state())),
            Request::BeginGoogleSignIn => self.google(peer_pid, |g| Ok(g.begin_sign_in())),
            Request::CancelGoogleSignIn => self.google(peer_pid, |g| Ok(g.cancel_sign_in())),
            Request::GoogleSignOut => self.google(peer_pid, |g| {
                g.sign_out()
                    .map_err(|e| format!("sign-out did not finish: {e}"))
            }),
            Request::WaitGoogleAccount { after, timeout_ms } => self.google(peer_pid, |g| {
                let ms = u64::from(timeout_ms.min(proto::MAX_WAIT_MS));
                Ok(g.wait(after, Duration::from_millis(ms)))
            }),
            Request::SetGoogleTier { tier } => self.google(peer_pid, |g| g.set_tier(tier)),
            Request::StartActivity { package, activity } => {
                match self.supervisor.start_from(
                    &package,
                    Some(&activity),
                    &StartOrigin::client("StartActivity", peer_pid),
                ) {
                    Ok((pid, already_running)) => Response::Started {
                        pid,
                        already_running,
                    },
                    Err(f) => {
                        info!(
                            "start_activity_refused",
                            package = package,
                            activity = activity,
                            code = format!("{:?}", f.code),
                            reason = f.message
                        );
                        Response::error(f.code, f.message)
                    }
                }
            }
        }
    }

    /// The Google account requests (ADR 0181): the management app's, never
    /// an app process's.
    fn google(
        &self,
        peer_pid: Option<u32>,
        f: impl FnOnce(&crate::gms::GoogleServices) -> Result<proto::GoogleAccountState, String>,
    ) -> Response {
        if peer_pid.is_some_and(|p| self.supervisor.package_for_pid(p).is_some()) {
            return Response::error(
                ErrorCode::NotPermitted,
                "app processes do not manage the Google account",
            );
        }
        match f(self.supervisor.google()) {
            Ok(s) => Response::GoogleAccount(s),
            Err(e) => Response::error(ErrorCode::Internal, e),
        }
    }

    /// The accounts' page (ADR 0245).
    fn accounts(&self, r: andruna_ipc::AccountsRequest) -> Response {
        use andruna_ipc::{AccountApp, AccountEntry, AccountsRequest, AccountsResponse};
        let accounts = self.supervisor.accounts();
        let done = match r {
            AccountsRequest::List { locale } => {
                let app = |package: String| {
                    let (label, icon_png) = pkg::label_and_icon(&self.store, &package, &locale);
                    AccountApp {
                        label,
                        icon_png,
                        package,
                    }
                };
                let entries = accounts.listed().into_iter().map(|l| AccountEntry {
                    account: l.account,
                    app: app(l.package),
                    seen_by: l.seen_by.into_iter().map(app).collect(),
                });
                return Response::Accounts(AccountsResponse::List(entries.collect()));
            }
            AccountsRequest::Remove { account } => accounts.remove(&account),
            AccountsRequest::Hide { account, package } => accounts.hide(&account, &package),
        };
        match done {
            Ok(()) => Response::Accounts(AccountsResponse::Changed),
            Err(e) => Response::error(ErrorCode::Internal, e),
        }
    }

    /// The process that may hold dialogs: a known client that is not an
    /// app process (an app never answers its own permission request).
    fn dialog_host(&self, peer_pid: Option<u32>) -> Option<u32> {
        peer_pid.filter(|p| self.supervisor.package_for_pid(*p).is_none())
    }

    /// Whether the peer may ask for the user's page of saved passwords: a
    /// process that is known and runs in no AppContainer. Every process of
    /// an app does, also WebView2's, a second one, and one that is ending
    /// and no longer in the supervisor's record; none of them can open the
    /// pipe either (its access list names the user alone). A peer that is
    /// not known (process id 0) or cannot be looked at is refused.
    fn manages_passwords(&self, peer_pid: Option<u32>) -> bool {
        self.dialog_host(peer_pid).is_some_and(|p| {
            p != 0 && andruna_ipc::process_is_app_container(p).is_ok_and(|contained| !contained)
        })
    }

    fn wait_dialog(&self, peer_pid: Option<u32>, locale: &str, timeout_ms: u32) -> Response {
        let Some(pid) = self.dialog_host(peer_pid) else {
            return not_a_dialog_host();
        };
        let timeout = Duration::from_millis(u64::from(timeout_ms.min(proto::MAX_WAIT_MS)));
        let (cancelled, claimed) = self.supervisor.dialogs().wait(pid, timeout);
        let dialog = claimed.map(|c| {
            // The dialog appears over the app the user works in. Its window
            // is the app's own, so the app gives sysd the right to the
            // foreground first (ADR 0172), and sysd gives it to the manager.
            // Not for a sign-in's list and question (ADR 0208): the user
            // goes on typing in the app.
            if !matches!(
                c.body,
                andruna_ipc::DialogBody::SignInOffer(_) | andruna_ipc::DialogBody::SavePassword(_)
            ) {
                self.supervisor.windows().take_foreground();
                crate::sys::allow_foreground(pid);
            }
            let (mut label, icon_png) = pkg::label_and_icon(&self.store, &c.package, locale);
            let mut body = c.body;
            if matches!(
                body,
                andruna_ipc::DialogBody::SignInOffer(_) | andruna_ipc::DialogBody::SavePassword(_)
            ) {
                label = crate::passwords::clean_label(&label, &c.package);
            }
            if let andruna_ipc::DialogBody::Chooser(d) = &mut body {
                crate::chooser::describe(
                    d,
                    |name| {
                        crate::l10n::text(crate::l10n::Lang::pick(&[locale.to_string()]), name, &[])
                    },
                    |package| pkg::label_and_icon(&self.store, package, locale),
                    |package, activity| pkg::activity_label(&self.store, package, activity, locale),
                );
            }
            info!(
                "dialog_claimed",
                id = c.id,
                package = c.package,
                kind = dialog_kind(&body),
                manager_pid = pid
            );
            andruna_ipc::Dialog {
                id: c.id,
                package: c.package,
                label,
                icon_png,
                body,
            }
        });
        Response::Dialogs { cancelled, dialog }
    }

    fn request_dialog(
        &self,
        peer_pid: Option<u32>,
        package: String,
        body: andruna_ipc::DialogBody,
        timeout_ms: u32,
    ) -> Response {
        let from_app = peer_pid.is_some_and(|p| self.supervisor.package_for_pid(p).is_some());
        if !self.test_dialogs || from_app {
            return Response::error(
                ErrorCode::NotPermitted,
                "dialogs are requested by sysd's services; RequestDialog needs --test-dialogs",
            );
        }
        if !andruna_ipc::is_valid_package_name(&package) {
            return Response::error(
                ErrorCode::InvalidPackageName,
                format!("`{package}` is not a valid package name"),
            );
        }
        if matches!(body, andruna_ipc::DialogBody::Unknown(_)) {
            return Response::error(ErrorCode::Malformed, "unknown dialog type");
        }
        let kind = dialog_kind(&body);
        info!("dialog_requested", package = package, kind = kind);
        if let andruna_ipc::DialogBody::FilePicker(picker) = body {
            // Through the documents service, as the system server's
            // picker call goes: the answer is the granted documents.
            return match self.supervisor.documents().pick(&package, picker, true) {
                Ok((docs, shown_us)) => Response::PickResult {
                    shown_us,

                    documents: docs
                        .into_iter()
                        .map(|d| andruna_ipc::PickedDocument {
                            uri: d.uri,
                            display_name: d.display_name,
                            mime_type: d.mime_type,
                            size: d.size,
                        })
                        .collect(),
                },
                Err(crate::documents::DocError::NoDialogHost) => {
                    warn!("dialog_no_host", package = package, kind = kind);
                    Response::error(ErrorCode::NoDialogHost, "no manager took the dialog")
                }
                Err(e) => Response::error(ErrorCode::Internal, e.to_string()),
            };
        }
        match self.supervisor.dialogs().request(
            &package,
            body,
            Duration::from_millis(u64::from(timeout_ms)),
        ) {
            Ok(o) => Response::DialogResult {
                choice: o.choice,
                shown_us: o.shown_us,
            },
            Err(RequestError::NoHost) => {
                warn!("dialog_no_host", package = package, kind = kind);
                Response::error(ErrorCode::NoDialogHost, "no manager took the dialog")
            }
            Err(RequestError::TimedOut) => Response::error(
                ErrorCode::DialogTimedOut,
                "the dialog was shown but not answered in time",
            ),
            Err(RequestError::Stopped) => Response::error(ErrorCode::Internal, "sysd is stopping"),
            Err(RequestError::Withdrawn) => {
                Response::error(ErrorCode::Internal, "the app process ended")
            }
        }
    }

    /// Serves one connection until the client closes it or sends a frame
    /// that cannot be answered. Returns true when the connection became
    /// passive ([`Activity::connection_passive`]).
    pub fn serve(&self, conn: &mut Connection) -> bool {
        let mut passive = false;
        loop {
            let mut payload = match conn.read_frame() {
                Ok(Some(p)) => p,
                Ok(None) => return passive,
                Err(e) => {
                    warn!(
                        "client_read_failed",
                        client_pid = conn.peer_pid(),
                        error = e
                    );
                    return passive;
                }
            };
            let id = proto::decode_header(&payload).map(|h| h.id).unwrap_or(0);
            let (resp, keep_open) = match Request::decode(&payload) {
                Ok((_, req)) => {
                    if matches!(req, Request::Backup(_)) {
                        // It can have a password; the request zeroes its own
                        // copy.
                        payload.fill(0);
                        std::hint::black_box(&payload);
                    }
                    // The event stream and the dialog host's connections do
                    // not keep sysd running (the background manager).
                    if !passive
                        && matches!(
                            req,
                            Request::WaitEvents { .. }
                                | Request::WaitDialog { .. }
                                | Request::DialogShown { .. }
                                | Request::FinishDialog { .. }
                                | Request::FinishPicker { .. }
                                | Request::WaitGoogleAccount { .. }
                        )
                    {
                        passive = true;
                        self.activity.connection_passive();
                    }
                    (self.handle_from(req, Some(conn.peer_pid())), true)
                }
                Err(DecodeError::UnsupportedVersion(v)) => (
                    Response::error(
                        ErrorCode::UnsupportedVersion,
                        format!(
                            "protocol version {v} is not supported; this server speaks {PROTOCOL_VERSION}"
                        ),
                    ),
                    false,
                ),
                Err(DecodeError::UnknownKind(k)) => (
                    Response::error(
                        ErrorCode::UnknownRequest,
                        format!("unknown request {k:#06x}"),
                    ),
                    true,
                ),
                Err(e) => (Response::error(ErrorCode::Malformed, e.to_string()), false),
            };
            if let Response::Error { code, message } = &resp
                && !keep_open
            {
                warn!(
                    "client_protocol_error",
                    client_pid = conn.peer_pid(),
                    code = format!("{code:?}"),
                    reason = message
                );
            }
            if conn.write_frame(&resp.encode(id)).is_err() || !keep_open {
                return passive;
            }
        }
    }
}

/// The accept loop on its own thread; one thread per connection.
pub struct Server {
    stopping: Arc<AtomicBool>,
    waker: Waker,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn spawn(mut listener: PipeListener, ctx: Arc<Context>) -> std::io::Result<Self> {
        let stopping = Arc::new(AtomicBool::new(false));
        let waker = listener.waker();
        let stop = stopping.clone();
        let thread = thread::Builder::new()
            .name("pipe-accept".into())
            .spawn(move || {
                loop {
                    let conn = listener.accept();
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let mut conn = match conn {
                        Ok(c) => c,
                        Err(e) => {
                            warn!("pipe_accept_failed", error = e);
                            thread::sleep(std::time::Duration::from_millis(50));
                            continue;
                        }
                    };
                    let (connections, _) = ctx.activity.counts();
                    if connections >= MAX_CONNECTIONS {
                        let busy = Response::error(ErrorCode::Busy, "too many connections");
                        let _ = conn.write_frame(&busy.encode(0));
                        continue;
                    }
                    ctx.activity.connection_opened();
                    let client_ctx = ctx.clone();
                    let spawned =
                        thread::Builder::new()
                            .name("pipe-client".into())
                            .spawn(move || {
                                if !client_ctx.serve(&mut conn) {
                                    client_ctx.activity.connection_closed();
                                }
                            });
                    if let Err(e) = spawned {
                        // The connection was dropped with the closure; the
                        // client sees a closed pipe.
                        warn!("client_thread_failed", error = e);
                        ctx.activity.connection_closed();
                    }
                }
            })?;
        Ok(Self {
            stopping,
            waker,
            thread: Some(thread),
        })
    }

    /// Stops accepting and waits for the accept thread. Open connections
    /// end with the process.
    pub fn stop(mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.waker.wake();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn dialog_kind(b: &andruna_ipc::DialogBody) -> &'static str {
    match b {
        andruna_ipc::DialogBody::Permission(_) => "permission",
        andruna_ipc::DialogBody::Crash(_) => "crash",
        andruna_ipc::DialogBody::FilePicker(_) => "file_picker",
        andruna_ipc::DialogBody::CameraSource(_) => "camera_source",
        andruna_ipc::DialogBody::Chooser(_) => "chooser",
        andruna_ipc::DialogBody::SignInOffer(_) => "sign_in_offer",
        andruna_ipc::DialogBody::SavePassword(_) => "save_password",
        andruna_ipc::DialogBody::Install(_) => "install",
        andruna_ipc::DialogBody::InstallSet(_) => "install_set",
        andruna_ipc::DialogBody::WifiJoin(_) => "wifi_join",
        andruna_ipc::DialogBody::Uninstall(_) => "uninstall",
        andruna_ipc::DialogBody::InstallFailed(_) => "install_failed",
        andruna_ipc::DialogBody::Accounts(_) => "accounts",
        andruna_ipc::DialogBody::TakePicture(_) => "take_picture",
        andruna_ipc::DialogBody::AccountAccess(_) => "account_access",
        andruna_ipc::DialogBody::FrameImage(_) => "frame_image",
        andruna_ipc::DialogBody::MediaRequest(_) => "media_request",
        andruna_ipc::DialogBody::Unknown(_) => "unknown",
    }
}

fn report_error(e: ReportError, id: u64) -> Response {
    match e {
        ReportError::Unknown => Response::error(
            ErrorCode::UnknownDialog,
            format!("dialog {id} is not held by this process"),
        ),
        ReportError::InvalidChoice => Response::error(
            ErrorCode::InvalidChoice,
            format!("not an answer dialog {id} can have"),
        ),
    }
}

fn not_a_dialog_host() -> Response {
    Response::error(
        ErrorCode::NotPermitted,
        "app processes do not show system dialogs",
    )
}
