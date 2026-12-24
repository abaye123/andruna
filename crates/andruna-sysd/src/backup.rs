//! Saving an app's data to an encrypted file and restoring it (ADR 0263;
//! proto/backup.rs in andruna-ipc). andruna-backup does the work on the
//! files; this module decides whether it may be done and sees to it that
//! nothing else happens to the app meanwhile.
//!
//! Each runs on a thread of its own as a job that the process that began
//! it follows and can cancel. From its start to its end the job claims the
//! package ([`Backups::claim`]): starts of the app are refused, and so are
//! clearing its data and uninstalling it. It holds the package in the store
//! ([`Store::hold`]), so no install or update of it goes on, and it ends the
//! app and every process left in the app's container. What sysd itself does
//! in an app's data directory, such as a download, holds a [`DataUse`]: a job
//! does not begin meanwhile, and none is given while a job goes on.
//!
//! A restore that was cut off, by the end of sysd or of the PC, is settled
//! from its journal before any app starts ([`settle_at_start`]), and again
//! before a start of its app, and before an install or an uninstall looks at
//! the data, when that failed ([`settle`]).
//!
//! The password is a [`Secret`]; it is in no log line, no error and no job
//! that a client can ask for.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use andruna_backup::archive::{MAX_KEYS, Meta};
use andruna_backup::stream::Kdf;
use andruna_backup::swap::{self, Settled};
use andruna_backup::walk::Choice;
use andruna_backup::{Observer, Stage, backup, restore};
use andruna_ipc::account::Secret;
use andruna_ipc::proto::MAX_WAIT_MS;
use andruna_ipc::{
    BackupKeys, BackupProgress, BackupRequest, BackupResponse, BackupStage, ErrorCode,
    MAX_BACKUP_PASSWORD, MIN_BACKUP_PASSWORD, Response, is_valid_package_name,
};
use andruna_pkg::backup_rules::{self, BackupPolicy};
use andruna_pkg::db::PackageRecord;
use andruna_pkg::sig::SigningDetails;
use andruna_pkg::store::Store;

use crate::activity::Activity;
use crate::exits::StopCause;
use crate::server::Context;
use crate::supervisor::Supervisor;
use crate::{Layout, appcontainer, info, warn};

/// How long an ended job's answer waits for its owner.
const KEEP_ENDED: Duration = Duration::from_secs(600);
/// Jobs begun and not yet reported at most.
const MAX_JOBS: usize = 16;
/// The shortest time between two reports of the copied bytes.
const REPORT_EVERY: Duration = Duration::from_millis(100);
/// How long the app's keystore keys are waited for.
const KEYSTORE_WAIT: Duration = Duration::from_secs(20);
/// How long a process left in the app's container may take to end.
const END_WAIT_MS: u32 = 5000;
/// How long new processes may appear in the container of an app that ends.
const END_ALL_WAIT: Duration = Duration::from_secs(15);
/// How long short uses of the app's data are waited for.
const USE_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 3 });

/// Why a request or a job was refused or failed.
pub type Refusal = (ErrorCode, String);

struct Job {
    owner: u32,
    progress: BackupProgress,
    cancel: Arc<AtomicBool>,
    result: Option<(Result<BackupResponse, Refusal>, Instant)>,
}

/// What a package's data is claimed for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Saving or restoring it: the app cannot start.
    Backup,
    /// Clearing it, or uninstalling the app.
    Change,
}

/// The jobs of this sysd and the packages they, and others that change an
/// app's whole data, claim.
#[derive(Default)]
pub struct Backups {
    jobs: Mutex<HashMap<u64, Job>>,
    changed: Condvar,
    claims: Mutex<Claims>,
    /// A use ended.
    unused: Condvar,
}

#[derive(Default)]
struct Claims {
    /// For what, and since when.
    claimed: HashMap<String, (Purpose, SystemTime)>,
    /// How many [`DataUse`]s of a package there are.
    used: HashMap<String, usize>,
}

/// A package that only the holder may change, until this is dropped.
pub struct Claim {
    backups: Arc<Backups>,
    package: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.backups.claims().claimed.remove(&self.package);
    }
}

/// Work of sysd's own in the data directory of an app, until this is
/// dropped.
pub struct DataUse {
    backups: Arc<Backups>,
    package: String,
}

impl Drop for DataUse {
    fn drop(&mut self) {
        let mut claims = self.backups.claims();
        if let Some(n) = claims.used.get_mut(&self.package) {
            *n -= 1;
            if *n == 0 {
                claims.used.remove(&self.package);
            }
        }
        drop(claims);
        self.backups.unused.notify_all();
    }
}

/// Why an app's data cannot be worked in now.
#[derive(Clone, Debug)]
pub struct NotNow {
    pub why: String,
    /// Nothing but the job, or the settling, changed the data after this.
    pub since: SystemTime,
}

/// What keeps an app's data from being saved or restored while it is held.
pub type Held = Box<dyn std::any::Any + Send>;

/// Holds the data of a package ([`Backups::use_data`]).
pub type HoldData = Box<dyn Fn(&str) -> Result<Held, NotNow> + Send + Sync>;

/// Counts as activity: sysd does not exit under a job when the manager
/// closes.
struct Active(Arc<Activity>);

impl Active {
    fn new(activity: &Arc<Activity>) -> Self {
        activity.connection_opened();
        Self(activity.clone())
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.0.connection_closed();
    }
}

/// What a job does, with its reports.
type Run = Box<dyn FnOnce(&JobObserver<'_>) -> Result<BackupResponse, Refusal> + Send>;

impl Backups {
    fn claims(&self) -> MutexGuard<'_, Claims> {
        self.claims.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn jobs(&self) -> MutexGuard<'_, HashMap<u64, Job>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Claims the data of `package`; the answer to give when something else
    /// has it.
    pub fn claim(self: &Arc<Self>, package: &str, purpose: Purpose) -> Result<Claim, Refusal> {
        let until = Instant::now() + USE_WAIT;
        let mut claims = self.claims();
        loop {
            if let Some((has, _)) = claims.claimed.get(package) {
                return Err((ErrorCode::Busy, claimed(package, *has)));
            }
            // An uninstall does not wait for a download of the app.
            if purpose == Purpose::Change || !claims.used.contains_key(package) {
                break;
            }
            let now = Instant::now();
            if now >= until {
                return Err((
                    ErrorCode::AppDataInUse,
                    format!("a download or other work in the data of {package} goes on"),
                ));
            }
            claims = self
                .unused
                .wait_timeout(claims, until - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        claims
            .claimed
            .insert(package.to_string(), (purpose, SystemTime::now()));
        Ok(Claim {
            backups: self.clone(),
            package: package.to_string(),
        })
    }

    /// Whether the data of `package` is being saved or restored: the app
    /// must not start.
    pub fn is_working_on(&self, package: &str) -> bool {
        let claims = self.claims();
        matches!(claims.claimed.get(package), Some((Purpose::Backup, _)))
    }

    /// For work of sysd's own in the data directory of `package`; refused
    /// while a job saves or restores it, and while the data is aside after
    /// a restore that was cut off and cannot be settled at once: what would
    /// be written then goes when it is.
    pub fn use_data(self: &Arc<Self>, layout: &Layout, package: &str) -> Result<DataUse, NotNow> {
        let held = {
            let mut claims = self.claims();
            if let Some((Purpose::Backup, since)) = claims.claimed.get(package) {
                return Err(NotNow {
                    why: claimed(package, Purpose::Backup),
                    since: *since,
                });
            }
            *claims.used.entry(package.to_string()).or_default() += 1;
            DataUse {
                backups: self.clone(),
                package: package.to_string(),
            }
        };
        // Counted first, so that no job begins under it.
        settle_now(layout, package).map_err(|why| NotNow {
            why,
            since: SystemTime::now(),
        })?;
        Ok(held)
    }

    fn update(&self, id: u64, f: impl FnOnce(&mut Job)) {
        if let Some(job) = self.jobs().get_mut(&id) {
            f(job);
        }
        self.changed.notify_all();
    }

    /// Begins a job of `owner` that does `run`, on the thread that `spawn`
    /// makes.
    fn begin(
        self: &Arc<Self>,
        owner: u32,
        claim: Claim,
        activity: &Arc<Activity>,
        restore: bool,
        run: Run,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    ) -> Response {
        let cancel = Arc::new(AtomicBool::new(false));
        let id = {
            let mut jobs = self.jobs();
            jobs.retain(|_, j| {
                j.result
                    .as_ref()
                    .is_none_or(|(_, t)| t.elapsed() < KEEP_ENDED)
            });
            if jobs.len() >= MAX_JOBS {
                return Response::error(ErrorCode::Busy, "too many backups at once");
            }
            let mut b = [0u8; 8];
            if let Err(e) = andruna_pkg::sys::random_bytes(&mut b) {
                return Response::error(ErrorCode::Internal, format!("no random numbers: {e}"));
            }
            let id = u64::from_le_bytes(b).max(1);
            jobs.insert(
                id,
                Job {
                    owner,
                    progress: BackupProgress {
                        seq: 0,
                        stage: BackupStage::Preparing,
                        done: 0,
                        total: 0,
                        cancellable: true,
                    },
                    cancel: cancel.clone(),
                    result: None,
                },
            );
            id
        };
        let active = Active::new(activity);
        let backups = self.clone();
        let spawned = spawn(Box::new(move || {
            let started = Instant::now();
            let observer = JobObserver {
                backups: &backups,
                id,
                cancel,
                last: Mutex::new(None),
            };
            let package = claim.package.clone();
            let what = if restore { "restore" } else { "backup" };
            // A panic must not leave the job without an end.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&observer)))
                .unwrap_or_else(|_| Err((ErrorCode::Internal, format!("the {what} failed"))));
            let ms = started.elapsed().as_millis();
            match &r {
                Ok(BackupResponse::Saved { files, bytes, .. })
                | Ok(BackupResponse::Restored { files, bytes, .. }) => info!(
                    "app_data_done",
                    what = what,
                    package = package,
                    files = files,
                    bytes = bytes,
                    ms = ms
                ),
                Ok(_) => {}
                Err((code, message)) => info!(
                    "app_data_failed",
                    what = what,
                    package = package,
                    code = format!("{code:?}"),
                    reason = message,
                    ms = ms
                ),
            }
            // Free before the client hears of it: it may start the app.
            drop(claim);
            backups.update(id, |job| job.result = Some((r, Instant::now())));
            drop(active);
        }));
        match spawned {
            Ok(()) => Response::Backup(BackupResponse::Begun { job: id }),
            Err(e) => {
                // The closure is dropped, and with it the claim and what
                // keeps sysd running.
                self.jobs().remove(&id);
                Response::error(ErrorCode::Internal, format!("cannot start it: {e}"))
            }
        }
    }

    fn wait(&self, owner: u32, id: u64, after: u32, timeout_ms: u32) -> Response {
        let until = Instant::now() + Duration::from_millis(u64::from(timeout_ms.min(MAX_WAIT_MS)));
        let mut jobs = self.jobs();
        loop {
            let Some(job) = jobs.get(&id).filter(|j| j.owner == owner) else {
                return unknown();
            };
            if job.result.is_some() {
                return match jobs.remove(&id).and_then(|j| j.result) {
                    Some((Ok(r), _)) => Response::Backup(r),
                    Some((Err((code, message)), _)) => Response::error(code, message),
                    None => unknown(),
                };
            }
            let now = Instant::now();
            if job.progress.seq != after || now >= until {
                return Response::Backup(BackupResponse::Progress(job.progress));
            }
            jobs = self
                .changed
                .wait_timeout(jobs, until - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn cancel(&self, owner: u32, id: u64) -> Response {
        let jobs = self.jobs();
        let Some(job) = jobs.get(&id).filter(|j| j.owner == owner) else {
            return unknown();
        };
        let cancelling = job.result.is_none() && job.progress.cancellable;
        if cancelling {
            job.cancel.store(true, Ordering::SeqCst);
        }
        Response::Backup(BackupResponse::CancelNoted { cancelling })
    }
}

fn unknown() -> Response {
    Response::error(ErrorCode::UnknownInstall, "no such job of this process")
}

fn claimed(package: &str, has: Purpose) -> String {
    match has {
        Purpose::Backup => format!("the data of {package} is being saved or restored"),
        Purpose::Change => format!("the data of {package} is being removed"),
    }
}

/// The reports of andruna-backup, into the job.
struct JobObserver<'a> {
    backups: &'a Backups,
    id: u64,
    cancel: Arc<AtomicBool>,
    last: Mutex<Option<(Stage, Instant)>>,
}

impl Observer for JobObserver<'_> {
    fn progress(&self, stage: Stage, done: u64, total: u64) {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|(s, t)| s == stage && t.elapsed() < REPORT_EVERY) {
            return;
        }
        *last = Some((stage, Instant::now()));
        self.backups.update(self.id, |job| {
            job.progress = BackupProgress {
                seq: job.progress.seq.wrapping_add(1),
                stage: match stage {
                    Stage::Preparing => BackupStage::Preparing,
                    Stage::Copying => BackupStage::Copying,
                    Stage::Finishing => BackupStage::Finishing,
                },
                done,
                total,
                cancellable: stage != Stage::Finishing,
            };
        });
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// What a job works with.
struct Work {
    layout: Layout,
    store: Arc<Store>,
    supervisor: Arc<Supervisor>,
    package: String,
    file: PathBuf,
    password: Secret,
    restore: bool,
}

/// Answers a [`BackupRequest`] of the management app, the process `owner`.
pub fn handle(ctx: &Context, req: BackupRequest, owner: u32) -> Response {
    let backups = ctx.supervisor.backups();
    let (package, path, password, restore) = match req {
        BackupRequest::Wait {
            job,
            after,
            timeout_ms,
        } => return backups.wait(owner, job, after, timeout_ms),
        BackupRequest::Cancel { job } => return backups.cancel(owner, job),
        BackupRequest::Check { package } => {
            let policy = installed(&ctx.store, &package)
                .and_then(|_| policy(&ctx.store.app_dir(&package).join("base.apk")));
            return match policy {
                Ok(_) => Response::Backup(BackupResponse::Possible),
                Err((code, message)) => Response::error(code, message),
            };
        }
        BackupRequest::Save {
            package,
            path,
            password,
        } => (package, path, password, false),
        BackupRequest::Restore {
            package,
            path,
            password,
        } => (package, path, password, true),
    };
    if let Err((code, message)) = installed(&ctx.store, &package) {
        return Response::error(code, message);
    }
    // The manager asks for the same length. An old file opens with whatever
    // it was made with.
    let characters = std::str::from_utf8(password.expose()).map(|p| p.chars().count());
    let long_enough = characters.is_ok_and(|n| n >= MIN_BACKUP_PASSWORD);
    if password.len() > MAX_BACKUP_PASSWORD || (!restore && !long_enough) {
        return Response::error(
            ErrorCode::Malformed,
            "the password is too short, too long or not text",
        );
    }
    let claim = match backups.claim(&package, Purpose::Backup) {
        Ok(c) => c,
        Err((code, message)) => return Response::error(code, message),
    };
    let work = Work {
        layout: ctx.layout.clone(),
        store: ctx.store.clone(),
        supervisor: ctx.supervisor.clone(),
        package,
        file: PathBuf::from(path),
        password,
        restore,
    };
    let run: Run = Box::new(move |observer| {
        if work.restore {
            restore_app(&work, observer)
        } else {
            save_app(&work, observer)
        }
    });
    backups.begin(owner, claim, &ctx.activity, restore, run, |job| {
        std::thread::Builder::new()
            .name("backup".into())
            .spawn(job)
            .map(|_| ())
    })
}

/// The record of an app whose data can be saved.
fn installed(store: &Store, package: &str) -> Result<PackageRecord, Refusal> {
    if !is_valid_package_name(package) {
        return Err((
            ErrorCode::InvalidPackageName,
            format!("`{package}` is not a valid package name"),
        ));
    }
    let r = store.get(package).ok_or_else(|| {
        (
            ErrorCode::NotInstalled,
            format!("{package} is not installed"),
        )
    })?;
    if r.system {
        return Err((
            ErrorCode::SystemPackage,
            format!("{package} is part of Andruna"),
        ));
    }
    Ok(r)
}

/// What the app says about backups; an error when it does not want them.
fn policy(apk: &Path) -> Result<BackupPolicy, Refusal> {
    let p = backup_rules::of_apk(apk).map_err(|e| {
        (
            ErrorCode::BackupNotAllowed,
            format!("what the app says about backups cannot be read: {e}"),
        )
    })?;
    if !p.allowed {
        return Err((
            ErrorCode::BackupNotAllowed,
            "the app does not let its data be saved".into(),
        ));
    }
    Ok(p)
}

fn refusal(e: andruna_backup::Error) -> Refusal {
    use andruna_backup::Error as E;
    let code = match &e {
        E::NotABackup => ErrorCode::NotABackup,
        E::NewerFormat => ErrorCode::BackupNewerFormat,
        E::WrongPassword => ErrorCode::WrongPassword,
        E::Damaged(_) => ErrorCode::BackupDamaged,
        E::ChosenFile(_) => ErrorCode::BackupFile,
        E::Data(_) => ErrorCode::AppDataUnusable,
        E::InUse(_) => ErrorCode::AppDataInUse,
        E::NotSettled(_) => ErrorCode::AppDataNotSettled,
        E::NoSpace => ErrorCode::NoSpace,
        E::Cancelled => ErrorCode::Cancelled,
    };
    (code, e.to_string())
}

fn store_refusal(e: andruna_pkg::Error) -> Refusal {
    (crate::pkg::error_code(e.code), e.to_string())
}

/// Ends the app and everything in its container. The package is claimed and
/// held, and the start that was let through before the claim has ended
/// ([`Supervisor::finish_starts`]), so nothing starts it again.
fn end_app(work: &Work, record: &PackageRecord) -> Result<(), Refusal> {
    let what = if work.restore { "restored" } else { "saved" };
    let stopped =
        crate::pkg::stop_and_wait_on(&work.supervisor, &work.package, what, StopCause::Stopped);
    if let Some(Response::Error { code, message }) = stopped {
        return Err((code, message));
    }
    end_container(record, Duration::ZERO)
}

/// Ends what still runs in the container of an app that was stopped, and
/// only there: WebView2's processes end a moment after the app, and hold
/// files of its data until then. They get `grace` to end by themselves,
/// which saves what they have.
pub(crate) fn end_container(record: &PackageRecord, grace: Duration) -> Result<(), Refusal> {
    let package = record.package.as_str();
    let sid = appcontainer::Salt::parse(&record.install_salt)
        .and_then(|salt| appcontainer::sandbox(package, &salt))
        .map_err(|e| (ErrorCode::Internal, e.to_string()))?
        .sid;
    let until = Instant::now() + grace;
    while Instant::now() < until {
        // An error is told below.
        if crate::sys::processes_in_container(&sid).map_or(true, |p| p.is_empty()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    end_all(
        END_ALL_WAIT,
        || {
            crate::sys::processes_in_container(&sid)
                .map_err(|e| (ErrorCode::Internal, format!("the processes: {e}")))
        },
        |p| {
            info!("app_process_ended", package = package, pid = p.pid);
            if p.terminate(END_WAIT_MS) {
                return Ok(());
            }
            Err((
                ErrorCode::Busy,
                format!("process {} of {package} did not end", p.pid),
            ))
        },
    )
}

/// Ends what `list` finds until it finds nothing: a process can start
/// another one after it was listed and before it is ended.
fn end_all<P>(
    limit: Duration,
    mut list: impl FnMut() -> Result<Vec<P>, Refusal>,
    mut end: impl FnMut(&P) -> Result<(), Refusal>,
) -> Result<(), Refusal> {
    let until = Instant::now() + limit;
    loop {
        let left = list()?;
        if left.is_empty() {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err((
                ErrorCode::Busy,
                "processes of the app start again and again".into(),
            ));
        }
        left.iter().try_for_each(&mut end)?;
    }
}

/// A digest of each of the app's Android Keystore keys; `None` when they
/// cannot be listed. The keys stay where they are.
fn keys_of(work: &Work) -> Option<Vec<String>> {
    match work
        .supervisor
        .keystore()
        .fingerprints(&work.package, KEYSTORE_WAIT)
    {
        Ok(k) if k.len() <= MAX_KEYS => Some(k),
        Ok(_) => None,
        Err(e) => {
            warn!("backup_keys_unknown", package = work.package, error = e);
            None
        }
    }
}

fn save_app(work: &Work, observer: &JobObserver<'_>) -> Result<BackupResponse, Refusal> {
    let hold = work.store.hold(&work.package).map_err(store_refusal)?;
    work.supervisor.finish_starts();
    settle(&work.layout, &work.package)?;
    let policy = policy(&work.store.app_dir(&work.package).join("base.apk"))?;
    outside_of_andruna(&work.layout, &work.file)?;
    end_app(work, &hold.record)?;
    let done = backup::backup(
        backup::Request {
            data: &work.store.data_dir(&work.package),
            choice: Choice {
                package: &work.package,
                rules: &policy.rules,
            },
            meta: Meta {
                package: work.package.clone(),
                version_code: hold.record.version_code,
                version_name: hold.record.version_name.clone(),
                signers: hold.record.signing.signers.clone(),
                created_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64),
                keys: keys_of(work),
                ..Meta::default()
            },
            target: &work.file,
            password: work.password.expose(),
            kdf: Kdf::DEFAULT,
        },
        observer,
    )
    .map_err(refusal)?;
    Ok(BackupResponse::Saved {
        files: done.totals.files,
        bytes: done.totals.bytes,
        length: done.length,
        left_out: done.skipped,
    })
}

/// A backup inside Andruna's own directory would go with the app, or be
/// taken for something else.
fn outside_of_andruna(layout: &Layout, file: &Path) -> Result<(), Refusal> {
    let Some(Ok(dir)) = file.parent().map(std::fs::canonicalize) else {
        return Err((
            ErrorCode::BackupFile,
            "the chosen file is in no directory".into(),
        ));
    };
    let fold = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let root = std::fs::canonicalize(&layout.root)
        .map_err(|e| (ErrorCode::Internal, format!("Andruna's directory: {e}")))?;
    if fold(&dir).starts_with(fold(&root)) {
        return Err((
            ErrorCode::BackupFile,
            "the chosen file is in Andruna's own directory".into(),
        ));
    }
    Ok(())
}

/// Whether a backup of an app signed by `signers` is one of the installed
/// app: the same rule as for its data at an update.
fn same_signer(signers: &[String], installed: &SigningDetails) -> bool {
    let saved = SigningDetails {
        scheme: installed.scheme,
        signers: signers.to_vec(),
        certificates: Vec::new(),
        lineage: Vec::new(),
    };
    !signers.is_empty() && installed.can_update(&saved)
}

fn restore_app(work: &Work, observer: &JobObserver<'_>) -> Result<BackupResponse, Refusal> {
    // A wrong password or file does not end the app.
    let opened = restore::open(&work.file, work.password.expose()).map_err(refusal)?;
    let meta = opened.meta().clone();
    if meta.package != work.package {
        return Err((
            ErrorCode::BackupOfOtherApp,
            format!("the backup is not of {}", work.package),
        ));
    }
    let hold = work.store.hold(&work.package).map_err(store_refusal)?;
    work.supervisor.finish_starts();
    settle(&work.layout, &work.package)?;
    let policy = policy(&work.store.app_dir(&work.package).join("base.apk"))?;
    if !same_signer(&meta.signers, &hold.record.signing) {
        return Err((
            ErrorCode::BackupOfOtherSigner,
            format!("the backup is of a {} by another signer", work.package),
        ));
    }
    if meta.version_code > hold.record.version_code && !policy.restore_any_version {
        return Err((
            ErrorCode::BackupOfNewerVersion,
            format!(
                "the backup is of version {}, installed is {}",
                meta.version_code, hold.record.version_code
            ),
        ));
    }
    end_app(work, &hold.record)?;
    let salt = appcontainer::Salt::parse(&hold.record.install_salt)
        .map_err(|e| (ErrorCode::Internal, e.to_string()))?;
    let done = opened
        .restore(
            &restore::Request {
                data_root: &data_root(&work.layout),
                choice: Choice {
                    package: &work.package,
                    rules: &policy.rules,
                },
                make_dir: &|dir| {
                    appcontainer::create_data_dir(dir, &work.package, &salt)
                        .map_err(|e| std::io::Error::other(e.to_string()))
                },
            },
            observer,
        )
        .map_err(refusal)?;
    let (keys, missing_keys) = compare_keys(meta.keys, || keys_of(work));
    Ok(BackupResponse::Restored {
        files: done.totals.files,
        bytes: done.totals.bytes,
        keys,
        missing_keys,
    })
}

/// Which of the `saved` keys are among the `present` ones.
fn compare_keys(
    saved: Option<Vec<String>>,
    present: impl FnOnce() -> Option<Vec<String>>,
) -> (BackupKeys, u32) {
    let Some(saved) = saved else {
        return (BackupKeys::Unknown, 0);
    };
    if saved.is_empty() {
        return (BackupKeys::None, 0);
    }
    let Some(present) = present() else {
        return (BackupKeys::Unknown, 0);
    };
    match saved.iter().filter(|k| !present.contains(k)).count() {
        0 => (BackupKeys::Present, 0),
        n => (BackupKeys::Missing, u32::try_from(n).unwrap_or(u32::MAX)),
    }
}

/// `data`, with a directory for each package.
fn data_root(layout: &Layout) -> PathBuf {
    layout.root.join("data")
}

/// Ends a restore of `package` that was cut off, if there is one. An error:
/// the app's data is not whole, so the app must not start and nothing may
/// change its data. Not while a job restores the package.
pub fn settle(layout: &Layout, package: &str) -> Result<(), Refusal> {
    let root = data_root(layout);
    // Its directory is the last thing that settling removes.
    if !swap::is_unsettled(&root, package) {
        return Ok(());
    }
    let _one = SETTLING.lock().unwrap_or_else(|e| e.into_inner());
    let r = swap::settle(&root, package);
    log_settled(package, &r);
    r.map(|_| ()).map_err(|e| {
        (
            ErrorCode::AppDataNotSettled,
            format!("a restore of {package} was cut off and cannot be ended now: {e}"),
        )
    })
}

/// A start, an uninstall and a download can find the same one.
static SETTLING: Mutex<()> = Mutex::new(());

/// [`settle`] without any wait, for work that is tried again.
fn settle_now(layout: &Layout, package: &str) -> Result<(), String> {
    let root = data_root(layout);
    if !swap::is_unsettled(&root, package) {
        return Ok(());
    }
    let _one = match SETTLING.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(p)) => p.into_inner(),
        Err(TryLockError::WouldBlock) => {
            return Err(format!("a restore of {package} is being settled"));
        }
    };
    match swap::settle_within(&root, package, Duration::ZERO) {
        Ok(found) => {
            log_settled(package, &Ok(found));
            Ok(())
        }
        Err(e) => Err(format!(
            "a restore of {package} was cut off and cannot be ended now: {e}"
        )),
    }
}

fn log_settled(package: &str, r: &std::io::Result<Settled>) {
    match r {
        Ok(found) => info!(
            "restore_settled",
            package = package,
            found = format!("{found:?}")
        ),
        Err(e) => warn!("restore_not_settled", package = package, error = e),
    }
}

/// Ends every restore that was cut off when sysd or the PC ended. Before
/// anything of an app starts.
pub fn settle_at_start(layout: &Layout) {
    for (package, r) in swap::settle_all(&data_root(layout)) {
        log_settled(&package, &r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use andruna_pkg::sig::{CAP_INSTALLED_DATA, LineageEntry, Scheme};

    fn signed(signers: &[&str], lineage: &[(&str, u32)]) -> SigningDetails {
        SigningDetails {
            scheme: Scheme::V3,
            signers: signers.iter().map(|s| s.to_string()).collect(),
            certificates: Vec::new(),
            lineage: lineage
                .iter()
                .map(|(s, flags)| LineageEntry {
                    cert_sha256: s.to_string(),
                    flags: *flags,
                })
                .collect(),
        }
    }

    #[test]
    fn a_backup_goes_to_the_same_signer_or_one_it_rotated_to() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let plain = signed(&["a"], &[]);
        assert!(same_signer(&s(&["a"]), &plain));
        assert!(!same_signer(&s(&["b"]), &plain));
        assert!(!same_signer(&[], &plain));
        assert!(!same_signer(&s(&["a", "b"]), &plain));
        let rotated = signed(&["b"], &[("a", CAP_INSTALLED_DATA), ("b", 0)]);
        assert!(same_signer(&s(&["a"]), &rotated));
        // Not back, and not without the capability.
        assert!(!same_signer(&s(&["b"]), &plain));
        assert!(!same_signer(&s(&["a"]), &signed(&["b"], &[("a", 0)])));
        assert!(!same_signer(&[], &signed(&[], &[])));
    }

    #[test]
    fn keys_are_compared_with_those_on_this_pc() {
        let k = |v: &[&str]| Some(v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let c = |saved, present| compare_keys(saved, || present);
        assert_eq!(c(None, k(&["a"])), (BackupKeys::Unknown, 0));
        assert_eq!(c(k(&[]), None), (BackupKeys::None, 0));
        assert_eq!(c(k(&["a"]), None), (BackupKeys::Unknown, 0));
        assert_eq!(
            c(k(&["a", "b"]), k(&["b", "c", "a"])),
            (BackupKeys::Present, 0)
        );
        assert_eq!(c(k(&["a", "b"]), k(&["b"])), (BackupKeys::Missing, 1));
        assert_eq!(c(k(&["a", "b"]), k(&[])), (BackupKeys::Missing, 2));
    }

    #[test]
    fn a_package_is_claimed_once_and_only_a_backup_keeps_it_from_starting() {
        let b = Arc::new(Backups::default());
        let one = b.claim("com.example.a", Purpose::Backup).ok().unwrap();
        assert!(b.is_working_on("com.example.a"));
        assert!(b.claim("com.example.a", Purpose::Backup).is_err());
        assert!(b.claim("com.example.a", Purpose::Change).is_err());
        let two = b.claim("com.example.b", Purpose::Change).ok().unwrap();
        assert!(!b.is_working_on("com.example.b"));
        drop((one, two));
        assert!(!b.is_working_on("com.example.a"));
        assert!(b.claim("com.example.a", Purpose::Change).is_ok());
    }

    #[test]
    fn work_in_an_apps_data_and_a_backup_of_it_keep_each_other_out() {
        const APP: &str = "com.example.a";
        let b = Arc::new(Backups::default());
        let l = Layout::new(PathBuf::from("C:/no such directory of a test"));
        let (one, two) = (b.use_data(&l, APP).ok(), b.use_data(&l, APP).ok());
        assert!(one.is_some() && two.is_some());
        let refused = |b: &Arc<Backups>| b.claim(APP, Purpose::Backup).err().unwrap().0;
        assert_eq!(refused(&b), ErrorCode::AppDataInUse);
        drop(one);
        assert_eq!(refused(&b), ErrorCode::AppDataInUse);
        // Another app's is free, and an uninstall does not wait.
        assert!(b.claim("com.example.b", Purpose::Backup).is_ok());
        let change = b.claim(APP, Purpose::Change).ok().unwrap();
        assert!(b.use_data(&l, APP).is_ok());
        drop(change);
        // A short use is waited for.
        let ends = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(two);
        });
        let claim = b.claim(APP, Purpose::Backup).ok().unwrap();
        ends.join().unwrap();
        let refused = b.use_data(&l, APP).err().unwrap();
        assert!(refused.since <= SystemTime::now());
        drop(claim);
        assert!(b.use_data(&l, APP).is_ok());
        assert!(b.claims().used.is_empty());
    }

    #[test]
    fn a_job_keeps_sysd_running_until_it_ends_also_when_no_thread_starts() {
        const APP: &str = "com.example.a";
        let b = Arc::new(Backups::default());
        let activity = Arc::new(Activity::new(Duration::from_secs(1)));
        let run = || -> Run { Box::new(|_| Err((ErrorCode::Cancelled, String::new()))) };
        let claim = || b.claim(APP, Purpose::Backup).ok().unwrap();
        let r = b.begin(1, claim(), &activity, false, run(), |_| {
            Err(std::io::ErrorKind::OutOfMemory.into())
        });
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        assert_eq!(activity.counts().0, 0);
        assert!(!b.is_working_on(APP) && b.jobs().is_empty());

        let r = b.begin(1, claim(), &activity, false, run(), |job| {
            assert_eq!(activity.counts().0, 1);
            job();
            Ok(())
        });
        assert!(
            matches!(r, Response::Backup(BackupResponse::Begun { .. })),
            "{r:?}"
        );
        assert_eq!(activity.counts().0, 0);
        assert!(!b.is_working_on(APP));
    }

    #[test]
    fn processes_that_come_while_others_end_are_ended_too() {
        let lists = |l: Vec<Vec<u32>>| {
            let mut l = l.into_iter();
            move || Ok(l.next().unwrap_or_default())
        };
        let ended = Mutex::new(Vec::new());
        let end = |p: &u32| {
            ended.lock().unwrap().push(*p);
            Ok(())
        };
        let long = Duration::from_secs(60);
        assert!(end_all(long, lists(vec![]), end).is_ok());
        assert!(ended.lock().unwrap().is_empty());
        assert!(end_all(long, lists(vec![vec![1, 2], vec![3], vec![]]), end).is_ok());
        assert_eq!(*ended.lock().unwrap(), [1, 2, 3]);
        // Never none: refused, not taken for ended.
        let r = end_all(Duration::from_millis(20), || Ok(vec![4]), end);
        assert_eq!(r.unwrap_err().0, ErrorCode::Busy);
        let r = end_all(long, || Ok(vec![5]), |_| Err((ErrorCode::Busy, "5".into())));
        assert_eq!(r.unwrap_err().1, "5");
    }
}
