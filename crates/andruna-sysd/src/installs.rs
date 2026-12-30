//! Installs the manager follows and can cancel (`BeginInstall`,
//! `WaitInstall`, `CancelInstall`; proto/install.rs in andruna-ipc).
//!
//! Each install runs on a thread of its own with the same store call as
//! `InstallPackage`, reporting to its [`Job`]: the latest progress with a
//! sequence number, and at the end the answer `InstallPackage` would have
//! given. Only the process that began an install may follow or cancel it.
//! A cancel sets the store's cancel flag; the store stops at its next check
//! and rolls back ([`andruna_pkg::progress`]).
//!
//! While an install runs it counts as a connection for the idle timeout,
//! so sysd does not exit under it when the manager closes. An ended
//! install's answer is kept until its owner asks for it, or for
//! [`KEEP_ENDED`].

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::{ErrorCode, InstallProgress, InstallStage, Response, proto::MAX_WAIT_MS};
use andruna_pkg::progress::{CancelFlag, InstallObserver, Progress, Step};
use andruna_pkg::store::InstallPart;

use crate::activity::Activity;
use crate::{info, warn};

/// Installs begun and not yet reported at most (all callers together).
pub const MAX_JOBS: usize = 16;

/// How long an ended install's answer waits for its owner.
pub const KEEP_ENDED: Duration = Duration::from_secs(600);

struct Job {
    owner: u32,
    progress: InstallProgress,
    cancel: Arc<CancelFlag>,
    /// The final answer, once the install has ended.
    result: Option<(Response, Instant)>,
}

/// The installs of this sysd.
#[derive(Default)]
pub struct Installs {
    jobs: Mutex<HashMap<u64, Job>>,
    changed: Condvar,
}

/// What a store install needs, owned by the install's thread.
pub struct Work {
    pub store: Arc<andruna_pkg::store::Store>,
    pub supervisor: Arc<crate::supervisor::Supervisor>,
    pub activity: Arc<Activity>,
    pub part: InstallPart,
}

fn stage(s: Step) -> InstallStage {
    match s {
        Step::Waiting => InstallStage::Waiting,
        Step::Copying => InstallStage::Copying,
        Step::Verifying => InstallStage::Verifying,
        Step::ExtractingLibraries => InstallStage::ExtractingLibraries,
        Step::Compiling => InstallStage::Compiling,
        Step::Registering => InstallStage::Registering,
        Step::Finished => InstallStage::Finished,
    }
}

/// The store's reports, into the job.
struct Observer<'a> {
    installs: &'a Installs,
    id: u64,
    cancel: Arc<CancelFlag>,
    supervisor: &'a crate::supervisor::Supervisor,
}

impl InstallObserver for Observer<'_> {
    fn progress(&self, p: Progress) {
        self.installs.update(self.id, |job| {
            job.progress = InstallProgress {
                seq: job.progress.seq.wrapping_add(1),
                stage: stage(p.step),
                done: p.done,
                total: p.total,
                cancellable: p.step < Step::Registering,
            };
        });
    }

    fn cancelled(&self) -> bool {
        self.cancel.is_set()
    }

    fn data_deleted(&self, package: &str) {
        crate::pkg::forget_kept_data(self.supervisor, package);
    }
}

fn new_id() -> u64 {
    let mut b = [0u8; 8];
    if andruna_pkg::sys::random_bytes(&mut b).is_err() {
        // Not a secret: the owner check is what protects an install.
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        b = t.to_le_bytes();
    }
    u64::from_le_bytes(b).max(1)
}

impl Installs {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Job>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, id: u64, f: impl FnOnce(&mut Job)) {
        if let Some(job) = self.lock().get_mut(&id) {
            f(job);
        }
        self.changed.notify_all();
    }

    /// `BeginInstall` from process `owner`: starts the install on its own
    /// thread and answers with its handle.
    pub fn begin(self: &Arc<Self>, owner: u32, work: Work) -> Response {
        let id = {
            let mut jobs = self.lock();
            jobs.retain(|_, j| {
                j.result
                    .as_ref()
                    .is_none_or(|(_, t)| t.elapsed() < KEEP_ENDED)
            });
            if jobs.len() >= MAX_JOBS {
                return Response::error(ErrorCode::Busy, "too many installs at once");
            }
            let mut id = new_id();
            while jobs.contains_key(&id) {
                id = new_id();
            }
            jobs.insert(
                id,
                Job {
                    owner,
                    progress: InstallProgress {
                        seq: 0,
                        stage: InstallStage::Waiting,
                        done: 0,
                        total: 0,
                        cancellable: true,
                    },
                    cancel: Arc::new(CancelFlag::default()),
                    result: None,
                },
            );
            id
        };
        let cancel = self.lock()[&id].cancel.clone();
        work.activity.connection_opened();
        let installs = self.clone();
        let spawned = std::thread::Builder::new()
            .name("install".into())
            .spawn(move || {
                let observer = Observer {
                    installs: &installs,
                    id,
                    cancel,
                    supervisor: &work.supervisor,
                };
                let running = |p: &str| work.supervisor.is_running(p);
                let resp =
                    crate::pkg::install_observed(&work.store, &work.part, &running, &observer);
                // Before the client hears of it: it may start the app.
                if let Response::Installed(o) = &resp {
                    work.supervisor.package_installed(&o.package);
                }
                installs.update(id, |job| job.result = Some((resp, Instant::now())));
                work.activity.connection_closed();
            });
        match spawned {
            Ok(_) => {
                info!(
                    "install_begun",
                    install = format!("{id:016x}"),
                    owner = owner
                );
                Response::InstallBegun { install: id }
            }
            Err(e) => {
                self.lock().remove(&id);
                warn!("install_thread_failed", error = e);
                Response::error(
                    ErrorCode::Internal,
                    format!("cannot start the install: {e}"),
                )
            }
        }
    }

    /// `WaitInstall` from process `owner`.
    pub fn wait(&self, owner: u32, id: u64, after: u32, timeout_ms: u32) -> Response {
        let until = Instant::now() + Duration::from_millis(u64::from(timeout_ms.min(MAX_WAIT_MS)));
        let mut jobs = self.lock();
        loop {
            let Some(job) = jobs.get(&id).filter(|j| j.owner == owner) else {
                return unknown(id);
            };
            if job.result.is_some() {
                let job = jobs.remove(&id);
                return job
                    .and_then(|j| j.result)
                    .map(|(r, _)| r)
                    .unwrap_or_else(|| unknown(id));
            }
            if job.progress.seq != after {
                return Response::InstallProgress(job.progress);
            }
            let now = Instant::now();
            if now >= until {
                return Response::InstallProgress(job.progress);
            }
            jobs = self
                .changed
                .wait_timeout(jobs, until - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// `CancelInstall` from process `owner`.
    pub fn cancel(&self, owner: u32, id: u64) -> Response {
        let jobs = self.lock();
        let Some(job) = jobs.get(&id).filter(|j| j.owner == owner) else {
            return unknown(id);
        };
        let cancelling = job.result.is_none() && job.progress.cancellable;
        if cancelling {
            job.cancel.cancel();
            info!("install_cancel_requested", install = format!("{id:016x}"));
        }
        Response::InstallCancelNoted { cancelling }
    }
}

fn unknown(id: u64) -> Response {
    Response::error(
        ErrorCode::UnknownInstall,
        format!("no install {id:016x} of this process"),
    )
}
