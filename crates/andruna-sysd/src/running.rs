//! The apps that run, for the management app (ADR 0187): an app whose
//! window is closed runs on while it plays, downloads or answers another
//! app, and the user ends it there.

use andruna_ipc::{ErrorCode, Request, Response, is_valid_package_name};

use crate::exits::StopCause;
use crate::server::Context;

/// `ListRunningApps` and `StopApp`.
pub fn handle(ctx: &Context, req: Request, peer_pid: Option<u32>) -> Response {
    if peer_pid.is_some_and(|p| ctx.supervisor.package_for_pid(p).is_some()) {
        return Response::error(
            ErrorCode::NotPermitted,
            "app processes neither see nor stop the apps that run",
        );
    }
    if let Request::StopApp { package } = req {
        // The system server is no app.
        if !is_valid_package_name(&package) || package == crate::framework::SYSTEM_PACKAGE {
            return Response::error(
                ErrorCode::InvalidPackageName,
                format!("`{package}` is not an app's package name"),
            );
        }
        if let Some(r) = crate::pkg::stop_and_wait(ctx, &package, "stopped", StopCause::Stopped) {
            return r;
        }
    }
    Response::RunningApps(ctx.supervisor.running_apps())
}
