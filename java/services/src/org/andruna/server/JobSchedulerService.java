package org.andruna.server;

import android.app.job.IJobCallback;
import android.app.job.IJobScheduler;
import android.app.job.IJobService;
import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobWorkItem;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ParceledListSlice;
import android.content.pm.ServiceInfo;
import android.database.IContentObserver;
import android.net.Network;
import android.net.Uri;
import android.os.Binder;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIJobScheduler;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * {@code jobscheduler}: apps' jobs, run when their constraints are met, as
 * far as Andruna knows them:
 * <ul>
 * <li>a network constraint is met while Windows reports internet access
 * and the app's network has what the job asks for (unmetered, not roaming,
 * a transport), as Android's ConnectivityController decides it; a network
 * change is acted on at once (sysd's network line, ADR 0188): waiting jobs
 * start, a running job whose network is gone is stopped with
 * STOP_REASON_CONSTRAINT_CONNECTIVITY and, when it asks for it, waits for
 * the next one, and one that goes on is told its new network;</li>
 * <li>charging and battery not low from sysd's power line (ADR 0139), by
 * {@link JobConstraints}; storage not low from the free space of the
 * data volume;</li>
 * <li>a job with trigger content URIs waits until one of them changes, is
 * told what changed, and hands what changes while it runs to the job
 * scheduled in its place ({@link ContentTrigger});</li>
 * <li>device idle is not known, so such a job waits (until its deadline,
 * when it has one);</li>
 * <li>minimum latency, deadlines, periodic jobs and back-off follow
 * JobInfo.</li>
 * </ul>
 * A job whose constraints are met while its app's process does not run
 * makes the activity manager ask sysd for the process
 * ({@code start-process <package> job}, ADR 0104); the job runs when it
 * attaches. A job runs as JobServiceContext runs it: its JobService is
 * bound in the app's process, startJob gets JobParameters with a callback,
 * jobFinished ends it (rescheduled with back-off when asked), and a job
 * that runs longer than 10 minutes is stopped. Persisted jobs
 * (JobInfo.isPersisted, which needs RECEIVE_BOOT_COMPLETED) are kept in
 * {@link JobStore} across system server starts. See
 * docs/plan/quality-debt.md.
 *
 * <p>Implemented: schedule, enqueue, cancel, cancelAll,
 * cancelAllInNamespace, getAllPendingJobsInNamespace, getPendingJob,
 * getPendingJobReason, getPendingJobReasons, getAllPendingJobs,
 * getStartedJobs, canRunUserInitiatedJobs. Other methods: Android's
 * unsupported path.
 */
public final class JobSchedulerService extends UnsupportedIJobScheduler {
    public static final String NAME = "jobscheduler";
    private static final String TAG = "AndrunaJobScheduler";
    private static final long MAX_RUN_MS = 10 * 60 * 1000L;
    /** How long sysd's word for the end of a process may come after the end itself. */
    private static final long DIED_WAIT_MS = 1_000;
    private static final String BIND_JOB_SERVICE = "android.permission.BIND_JOB_SERVICE";

    /** One scheduled job. */
    private final class Job {
        final String packageName;
        final int uid;
        final String namespace;
        final JobInfo info;
        final ArrayDeque<JobWorkItem> work = new ArrayDeque<>();
        long earliest;
        long deadline;
        int failures;
        Running running;
        /** What its trigger content URIs wait for; null when it has none. */
        final ContentTrigger<Uri> trigger;
        /** Hears of the changes of those URIs while the job is scheduled. */
        IContentObserver observer;
        /** The job that was scheduled in place of this one. */
        Job replacedBy;

        Job(String packageName, int uid, String namespace, JobInfo info, long now) {
            this.packageName = packageName;
            this.uid = uid;
            this.namespace = namespace;
            this.info = info;
            trigger = info.getTriggerContentUris() == null ? null
                    : new ContentTrigger<>(info.getTriggerContentUpdateDelay(),
                            info.getTriggerContentMaxDelay());
            if (info.isPeriodic()) {
                earliest = now + info.getIntervalMillis() - info.getFlexMillis();
                deadline = now + info.getIntervalMillis();
            } else {
                earliest = now + info.getMinLatencyMillis();
                deadline = info.hasLateConstraint() ? now + info.getMaxExecutionDelayMillis()
                        : Long.MAX_VALUE;
            }
        }

        boolean matches(String ns, int id) {
            return Objects.equals(namespace, ns) && info.getId() == id;
        }
    }

    /** The change of a job's trigger content URIs. */
    private final class TriggerObserver extends IContentObserver.Stub {
        private final Job mJob;

        TriggerObserver(Job job) {
            mJob = job;
        }

        @Override
        public void onChange(boolean selfUpdate, Uri uri, int userId) {
            onChangeEtc(selfUpdate, new Uri[] {uri}, 0, userId);
        }

        @Override
        public void onChangeEtc(boolean selfUpdate, Uri[] uris, int flags, int userId) {
            long now = SystemClock.elapsedRealtime();
            synchronized (JobSchedulerService.this) {
                // A change on its way while the job was replaced is the new one's.
                Job j = mJob;
                while (j.replacedBy != null) {
                    j = j.replacedBy;
                }
                if (j.trigger != null) {
                    for (Uri uri : uris) {
                        j.trigger.changed(now, uri, uri.getAuthority());
                    }
                }
            }
            // A burst of changes is looked at once.
            mHandler.removeCallbacks(mEvaluate);
            mHandler.post(mEvaluate);
        }
    }

    /** A job while it runs: its binding and the callback it reports to. */
    private final class Running extends IJobCallback.Stub {
        final Job job;
        final AppServices.Binding binding;
        IJobService service;
        JobParameters params;
        /** The id of the network the job was told, 0 for none. */
        int network;
        /** Stopped because a constraint is no longer met, not by a failure. */
        boolean constraintStop;
        /** Stops it when it runs too long; taken back when it ends. */
        Runnable timeout;
        final List<JobWorkItem> delivered = new ArrayList<>();

        Running(Job job, AppServices.Binding binding) {
            this.job = job;
            this.binding = binding;
        }

        private boolean mine(int jobId) {
            return Binder.getCallingUid() == job.uid && jobId == job.info.getId();
        }

        @Override
        public void acknowledgeStartMessage(int jobId, boolean ongoing) {
            if (mine(jobId) && !ongoing) {
                mHandler.post(() -> finish(this, false));
            }
        }

        @Override
        public void acknowledgeStopMessage(int jobId, boolean reschedule) {
            if (mine(jobId)) {
                mHandler.post(() -> finish(this, reschedule));
            }
        }

        @Override
        public JobWorkItem dequeueWork(int jobId) {
            if (!mine(jobId)) {
                return null;
            }
            synchronized (JobSchedulerService.this) {
                JobWorkItem w = job.work.poll();
                if (w != null) {
                    delivered.add(w);
                }
                return w;
            }
        }

        @Override
        public boolean completeWork(int jobId, int workId) {
            if (!mine(jobId)) {
                return false;
            }
            synchronized (JobSchedulerService.this) {
                return delivered.removeIf(w -> w.getWorkId() == workId);
            }
        }

        @Override
        public void jobFinished(int jobId, boolean reschedule) {
            if (mine(jobId)) {
                mHandler.post(() -> finish(this, reschedule));
            }
        }

        @Override
        public void acknowledgeGetTransferredDownloadBytesMessage(int jobId, int workId,
                long transferredBytes) {
        }

        @Override
        public void acknowledgeGetTransferredUploadBytesMessage(int jobId, int workId,
                long transferredBytes) {
        }

        @Override
        public void updateEstimatedNetworkBytes(int jobId, JobWorkItem item,
                long downloadBytes, long uploadBytes) {
        }

        @Override
        public void updateTransferredNetworkBytes(int jobId, JobWorkItem item,
                long transferredDownloadBytes, long transferredUploadBytes) {
        }

        @Override
        public void setNotification(int jobId, int notificationId,
                android.app.Notification notification, int jobEndNotificationPolicy) {
        }

        @Override
        public void handleAbandonedJob(int jobId) {
        }
    }

    private final Control mControl;
    private final Packages mPackages;
    private final AppServices mServices;
    private final ContentService mContent;
    private final Coverage mCoverage;
    private final Handler mHandler;
    private final List<Job> mJobs = new ArrayList<>();
    private final JobStore mStore;
    /** Packages whose process was asked for a job and has not attached yet. */
    private final java.util.Set<ProcessKey> mStarting = new java.util.HashSet<>();
    private volatile java.util.function.BiPredicate<ProcessKey, Long> mProcessStarter;
    private int mWorkIds;

    /** How often waiting power and storage constraints are looked at again. */
    private static final long DEVICE_STATE_POLL_MS = 60_000;
    private static final String RECEIVE_BOOT_COMPLETED =
            "android.permission.RECEIVE_BOOT_COMPLETED";

    public JobSchedulerService(Control control, Packages packages, AppServices services,
            ContentService content, JobStore store) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mPackages = packages;
        mServices = services;
        mContent = content;
        mStore = store;
        mCoverage = new Coverage(NAME, getClass(), IJobScheduler.Stub.class);
        HandlerThread t = new HandlerThread("andruna-jobs");
        t.start();
        mHandler = new Handler(t.getLooper());
        services.addAttachListener(p -> mHandler.post(() -> {
            synchronized (this) {
                mStarting.remove(p.key);
            }
            evaluate();
        }));
        restore();
        mHandler.post(this::evaluate);
        control.addNetworkListener(n -> mHandler.post(this::networkChanged));
    }

    /** The network {@code j} would use now; null when its constraint is not met. */
    private NetworkState networkFor(Job j) {
        List<NetworkState> n = mControl.networksFor(j.packageName);
        if (n.isEmpty() || !n.get(0).validated()) {
            return null;
        }
        android.net.NetworkRequest required = j.info.getRequiredNetwork();
        return required == null || required.networkCapabilities.satisfiedByNetworkCapabilities(
                ConnectivityService.capabilities(n.get(0))) ? n.get(0) : null;
    }

    /** Windows' network changed: jobs that need it stop, go on or start. */
    private void networkChanged() {
        List<Running> stop = new ArrayList<>();
        List<Running> moved = new ArrayList<>();
        long now = SystemClock.elapsedRealtime();
        synchronized (this) {
            for (Job j : mJobs) {
                Running r = j.running;
                if (r == null || r.params == null || r.constraintStop
                        || j.info.getRequiredNetwork() == null) {
                    continue;
                }
                NetworkState n = networkFor(j);
                if (n != null && n.id != r.network) {
                    r.network = n.id;
                    moved.add(r);
                } else if (n == null && now < j.deadline) {
                    r.constraintStop = true;
                    stop.add(r);
                }
            }
        }
        for (Running r : stop) {
            Slog.i(TAG, "stopping job " + r.job.info.getId() + " of " + r.job.packageName
                    + ": its network is gone");
            stop(r, JobParameters.STOP_REASON_CONSTRAINT_CONNECTIVITY);
        }
        for (Running r : moved) {
            r.params.setNetwork(new Network(r.network));
            try {
                r.service.onNetworkChanged(r.params);
            } catch (RemoteException e) {
                // The process is gone: the binding's end finishes the job.
            }
        }
        evaluate();
    }

    /**
     * How a process is started for a job: blocks until the process
     * attached (true) or did not come (false). It is also told the last
     * stop before the job was looked at ({@link PackageStops#now}).
     */
    void setProcessStarter(java.util.function.BiPredicate<ProcessKey, Long> starter) {
        mProcessStarter = starter;
    }

    /** Loads the persisted jobs of packages still installed with the same uid. */
    private void restore() {
        mPackages.awaitKnown();
        long nowElapsed = SystemClock.elapsedRealtime();
        long nowWall = System.currentTimeMillis();
        int n = 0;
        for (JobStore.Record r : mStore.load()) {
            if (mPackages.uid(r.packageName) != r.uid) {
                continue;
            }
            JobInfo info;
            Parcel p = Parcel.obtain();
            try {
                p.unmarshall(r.info, 0, r.info.length);
                p.setDataPosition(0);
                info = JobInfo.CREATOR.createFromParcel(p);
            } catch (RuntimeException e) {
                Slog.w(TAG, "a persisted job of " + r.packageName + " is unreadable", e);
                continue;
            } finally {
                p.recycle();
            }
            Job j = new Job(r.packageName, r.uid, r.namespace, info, nowElapsed);
            j.earliest = JobStore.toElapsed(r.earliestWallMs, nowElapsed, nowWall);
            j.deadline = JobStore.toElapsed(r.deadlineWallMs, nowElapsed, nowWall);
            j.failures = r.failures;
            addLocked(j);
            n++;
        }
        if (n > 0) {
            Slog.i(TAG, n + " persisted job(s) restored");
        }
    }

    /** Adds {@code j}, which hears of its trigger content URIs from now on. Locked. */
    private void addLocked(Job j) {
        mJobs.add(j);
        if (j.trigger == null) {
            return;
        }
        j.observer = new TriggerObserver(j);
        for (JobInfo.TriggerContentUri u : j.info.getTriggerContentUris()) {
            mContent.registerContentObserver(u.getUri(), (u.getFlags()
                    & JobInfo.TriggerContentUri.FLAG_NOTIFY_FOR_DESCENDANTS) != 0,
                    j.observer, Packages.USER, android.os.Build.VERSION.SDK_INT);
        }
    }

    /** Takes {@code j} out. Locked. */
    private void removeLocked(Job j) {
        mJobs.remove(j);
        if (j.observer != null) {
            mContent.unregisterContentObserver(j.observer);
            j.observer = null;
        }
    }

    /** Gives the store the persisted jobs (all of them) to write. Locked. */
    private void persistLocked() {
        long nowElapsed = SystemClock.elapsedRealtime();
        long nowWall = System.currentTimeMillis();
        List<JobStore.Record> out = new ArrayList<>();
        for (Job j : mJobs) {
            if (!j.info.isPersisted()) {
                continue;
            }
            Parcel p = Parcel.obtain();
            byte[] bytes;
            try {
                j.info.writeToParcel(p, 0);
                bytes = p.marshall();
            } finally {
                p.recycle();
            }
            out.add(new JobStore.Record(j.packageName, j.uid, j.namespace,
                    JobStore.toWall(j.earliest, nowElapsed, nowWall),
                    JobStore.toWall(j.deadline, nowElapsed, nowWall), j.failures, bytes));
        }
        mStore.save(out);
    }

    public Coverage coverage() {
        return mCoverage;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    /** The package of the calling uid (its first one). */
    private String callerPackage() {
        for (String name : mControl.packageNames()) {
            if (mPackages.uid(name) == Binder.getCallingUid()) {
                return name;
            }
        }
        throw new SecurityException("no package for uid " + Binder.getCallingUid());
    }

    private int add(String namespace, JobInfo job, JobWorkItem work) {
        String pkg = callerPackage();
        ComponentName service = job.getService();
        if (service == null || !pkg.equals(service.getPackageName())) {
            throw new IllegalArgumentException("the job's service is not in " + pkg);
        }
        ServiceInfo si = mPackages.serviceInfo(service, 0);
        if (si == null) {
            throw new IllegalArgumentException("no such service " + service);
        }
        if (!BIND_JOB_SERVICE.equals(si.permission)) {
            throw new IllegalArgumentException("Scheduled service " + service
                    + " does not require android.permission.BIND_JOB_SERVICE permission");
        }
        int uid = Binder.getCallingUid();
        if (job.isPersisted() && Permissions.check(RECEIVE_BOOT_COMPLETED, uid)
                != android.content.pm.PackageManager.PERMISSION_GRANTED) {
            throw new IllegalArgumentException("Error: requested job be persisted without"
                    + " holding RECEIVE_BOOT_COMPLETED permission.");
        }
        synchronized (this) {
            Job existing = null;
            for (Job j : mJobs) {
                if (j.uid == uid && j.matches(namespace, job.getId())) {
                    existing = j;
                }
            }
            Job j;
            if (work != null && existing != null && existing.info.equals(job)) {
                // enqueue adds work to the same job.
                j = existing;
            } else {
                long now = SystemClock.elapsedRealtime();
                j = new Job(pkg, uid, namespace, job, now);
                // Before the one it replaces goes: no change is missed.
                addLocked(j);
                if (existing != null) {
                    // Scheduling a job again replaces it; a running one is stopped.
                    if (j.trigger != null && existing.trigger != null) {
                        j.trigger.replaces(existing.trigger, now);
                    }
                    existing.replacedBy = j;
                    removeLocked(existing);
                    Running r = existing.running;
                    if (r != null) {
                        mHandler.post(() -> stop(r, JobParameters.STOP_REASON_CANCELLED_BY_APP));
                    }
                }
            }
            if (work != null) {
                work.setWorkId(++mWorkIds);
                j.work.add(work);
            }
            if (job.isPersisted() || (existing != null && existing.info.isPersisted())) {
                persistLocked();
            }
        }
        mHandler.post(this::evaluate);
        return JobScheduler.RESULT_SUCCESS;
    }

    @Override
    public int schedule(String namespace, JobInfo job) {
        return add(namespace, job, null);
    }

    @Override
    public int enqueue(String namespace, JobInfo job, JobWorkItem work) {
        return add(namespace, job, work);
    }

    @Override
    public void cancel(String namespace, int jobId) {
        int uid = Binder.getCallingUid();
        cancelWhere(j -> j.uid == uid && j.matches(namespace, jobId));
    }

    @Override
    public void cancelAll() {
        int uid = Binder.getCallingUid();
        cancelWhere(j -> j.uid == uid);
    }

    @Override
    public void cancelAllInNamespace(String namespace) {
        int uid = Binder.getCallingUid();
        cancelWhere(j -> j.uid == uid && Objects.equals(j.namespace, namespace));
    }

    /** {@code package-reset}: the package's jobs are cancelled. */
    public java.util.Map<String, Integer> forgetPackage(String packageName) {
        return java.util.Map.of("jobs", cancelWhere(j -> j.packageName.equals(packageName)));
    }

    /** Cancels the jobs that match; their number. */
    private int cancelWhere(java.util.function.Predicate<Job> which) {
        List<Running> stop = new ArrayList<>();
        int n = 0;
        synchronized (this) {
            for (Job j : new ArrayList<>(mJobs)) {
                if (which.test(j)) {
                    removeLocked(j);
                    n++;
                    if (j.running != null) {
                        stop.add(j.running);
                    }
                }
            }
            if (n > 0) {
                persistLocked();
            }
        }
        for (Running r : stop) {
            mHandler.post(() -> stop(r, JobParameters.STOP_REASON_CANCELLED_BY_APP));
        }
        return n;
    }

    @Override
    public synchronized ParceledListSlice<JobInfo> getAllPendingJobsInNamespace(
            String namespace) {
        int uid = Binder.getCallingUid();
        List<JobInfo> out = new ArrayList<>();
        for (Job j : mJobs) {
            if (j.uid == uid && Objects.equals(j.namespace, namespace)) {
                out.add(j.info);
            }
        }
        return new ParceledListSlice<>(out);
    }

    @Override
    public synchronized JobInfo getPendingJob(String namespace, int jobId) {
        int uid = Binder.getCallingUid();
        for (Job j : mJobs) {
            if (j.uid == uid && j.matches(namespace, jobId)) {
                return j.info;
            }
        }
        return null;
    }

    /** The caller's jobs of every namespace; those without one are under null. */
    @Override
    public synchronized Map<String, ParceledListSlice<JobInfo>> getAllPendingJobs() {
        int uid = Binder.getCallingUid();
        Map<String, List<JobInfo>> jobs = new HashMap<>();
        for (Job j : mJobs) {
            if (j.uid == uid) {
                jobs.computeIfAbsent(j.namespace, n -> new ArrayList<>()).add(j.info);
            }
        }
        Map<String, ParceledListSlice<JobInfo>> out = new HashMap<>();
        jobs.forEach((namespace, infos) -> out.put(namespace, new ParceledListSlice<>(infos)));
        return out;
    }

    /** The first of {@link #getPendingJobReasons}. */
    @Override
    public int getPendingJobReason(String namespace, int jobId) {
        return getPendingJobReasons(namespace, jobId)[0];
    }

    /** Everything the job waits for. */
    @Override
    public synchronized int[] getPendingJobReasons(String namespace, int jobId) {
        int uid = Binder.getCallingUid();
        for (Job j : mJobs) {
            if (j.uid == uid && j.matches(namespace, jobId)) {
                if (j.running != null) {
                    return new int[] {JobScheduler.PENDING_JOB_REASON_EXECUTING};
                }
                List<String> why = unmet(j, SystemClock.elapsedRealtime());
                return why.isEmpty() ? new int[] {JobScheduler.PENDING_JOB_REASON_UNDEFINED}
                        : why.stream().mapToInt(JobSchedulerService::reason).toArray();
            }
        }
        return new int[] {JobScheduler.PENDING_JOB_REASON_INVALID_JOB_ID};
    }

    /** Android's reason for one of {@link #unmet}'s. */
    private static int reason(String unmet) {
        switch (unmet) {
            case "latency":
                return JobScheduler.PENDING_JOB_REASON_CONSTRAINT_MINIMUM_LATENCY;
            case "network":
                return JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONNECTIVITY;
            case "charging":
                return JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CHARGING;
            case "battery":
                return JobScheduler.PENDING_JOB_REASON_CONSTRAINT_BATTERY_NOT_LOW;
            case "storage":
                return JobScheduler.PENDING_JOB_REASON_CONSTRAINT_STORAGE_NOT_LOW;
            case "content":
                return JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONTENT_TRIGGER;
            case "idle":
                return JobScheduler.PENDING_JOB_REASON_CONSTRAINT_DEVICE_IDLE;
            case "process":
                return JobScheduler.PENDING_JOB_REASON_APP;
            default:
                return JobScheduler.PENDING_JOB_REASON_UNDEFINED;
        }
    }

    @Override
    public synchronized List<JobInfo> getStartedJobs() {
        int uid = Binder.getCallingUid();
        List<JobInfo> out = new ArrayList<>();
        for (Job j : mJobs) {
            if (j.uid == uid && j.running != null) {
                out.add(j.info);
            }
        }
        return out;
    }

    @Override
    public boolean canRunUserInitiatedJobs(String packageName) {
        // User-initiated jobs need a notification the user sees; not yet.
        return false;
    }

    /**
     * What {@code j} still waits for, in the order it is looked at; empty
     * when it can run.
     */
    private List<String> unmet(Job j, long now) {
        List<String> out = new ArrayList<>();
        if (now < j.earliest) {
            out.add("latency");
        }
        if (now < j.deadline) {
            addUnmetConstraints(j, now, out);
        }
        // Ready but for its process: sysd is asked for it.
        if (out.isEmpty() && mServices.process(processOf(j)) == null) {
            out.add("process");
        }
        return out;
    }

    /** The process the job's service runs in (ADR 0262). */
    private ProcessKey processOf(Job j) {
        ServiceInfo si = mPackages.serviceInfo(j.info.getService(), 0);
        return si != null ? mPackages.process(si) : mPackages.mainProcess(j.packageName);
    }

    /**
     * Adds the device constraints of {@code j} that are not met. A
     * constraint whose state is not known counts as unmet; a job with a
     * deadline then runs at it.
     */
    private void addUnmetConstraints(Job j, long now, List<String> out) {
        JobInfo i = j.info;
        if (j.trigger != null && now < j.trigger.due()) {
            out.add("content");
        }
        if (i.getRequiredNetwork() != null && networkFor(j) == null) {
            out.add("network");
        }
        Control.PowerSpec power = mControl.power();
        if (i.isRequireCharging() && !JobConstraints.charging(power != null,
                power != null && power.ac)) {
            out.add("charging");
        }
        if (i.isRequireBatteryNotLow() && !JobConstraints.batteryNotLow(power != null,
                power != null && power.ac, power != null ? power.batteryPercent : -1)) {
            out.add("battery");
        }
        if (i.isRequireStorageNotLow()) {
            java.io.File data = android.os.Environment.getDataDirectory();
            if (!JobConstraints.storageNotLow(data.getUsableSpace(), data.getTotalSpace())) {
                out.add("storage");
            }
        }
        // Not known (Windows' idle state is not reported): such a job waits.
        if (i.isRequireDeviceIdle()) {
            out.add("idle");
        }
    }

    /** Starts the jobs that can run and plans the next look. */
    private void evaluate() {
        // First: what is asked for from here on may not be in what this look sees.
        mHandler.removeCallbacks(mEvaluate);
        long asked = mControl.stops().now();
        long now = SystemClock.elapsedRealtime();
        long next = Long.MAX_VALUE;
        List<Job> run = new ArrayList<>();
        List<ProcessKey> processes = new ArrayList<>();
        synchronized (this) {
            for (Job j : mJobs) {
                if (j.running != null) {
                    continue;
                }
                List<String> unmet = unmet(j, now);
                String why = unmet.isEmpty() ? null : unmet.get(0);
                if (why == null) {
                    run.add(j);
                } else if (why.equals("latency")) {
                    next = Math.min(next, j.earliest);
                } else if (why.equals("process")) {
                    ProcessKey key = processOf(j);
                    if (mStarting.add(key)) {
                        processes.add(key);
                    }
                } else {
                    if (j.deadline != Long.MAX_VALUE) {
                        next = Math.min(next, j.deadline);
                    }
                    if (why.equals("content")) {
                        next = Math.min(next, j.trigger.due());
                    } else if (!why.equals("network") && !why.equals("idle")) {
                        // Power and storage change without a call here.
                        next = Math.min(next, now + DEVICE_STATE_POLL_MS);
                    }
                }
            }
        }
        for (Job j : run) {
            start(j, now >= j.deadline);
        }
        java.util.function.BiPredicate<ProcessKey, Long> starter = mProcessStarter;
        for (ProcessKey key : processes) {
            if (starter == null) {
                synchronized (this) {
                    mStarting.remove(key);
                }
                continue;
            }
            // Off the job thread: the start waits for the process to attach;
            // the attach listener evaluates again.
            Thread t = new Thread(() -> {
                boolean ok = starter.test(key, asked);
                synchronized (this) {
                    mStarting.remove(key);
                }
                if (!ok && mControl.stops().jobsEndedSince(key.packageName, asked)) {
                    dropDue(key);
                    // A repeated one has its next time now.
                    mHandler.post(this::evaluate);
                } else if (!ok) {
                    Slog.w(TAG, "the process " + key + " did not start for its jobs");
                    // Tried again at the next look, not at once.
                    mHandler.postDelayed(this::evaluate, DEVICE_STATE_POLL_MS);
                }
            }, "job-process-start");
            t.setDaemon(true);
            t.start();
        }
        if (next != Long.MAX_VALUE) {
            // As a delay: the jobs' times are elapsed realtime, the
            // Handler's uptime, and the two differ once the PC has slept.
            mHandler.postDelayed(mEvaluate, Math.max(next - now, 10));
        }
    }

    /**
     * The package of {@code key} was stopped in a way that ends its jobs
     * while its process was to start for those that are due: they end as
     * those that run do
     * ({@link #died}), and do not bring the app back in a moment.
     */
    private synchronized void dropDue(ProcessKey key) {
        long now = SystemClock.elapsedRealtime();
        boolean persisted = false;
        for (Job j : new ArrayList<>(mJobs)) {
            if (j.running == null && key.equals(processOf(j))
                    && unmet(j, now).equals(List.of("process"))) {
                j.work.clear();
                persisted |= j.info.isPersisted();
                endLocked(j, now);
            }
        }
        if (persisted) {
            persistLocked();
        }
    }

    /** {@code j} is done: repeated (periodic) or removed. Locked. */
    private void endLocked(Job j, long now) {
        if (j.info.isPeriodic()) {
            j.failures = 0;
            j.earliest = now + j.info.getIntervalMillis() - j.info.getFlexMillis();
            j.deadline = now + j.info.getIntervalMillis();
        } else if (j.work.isEmpty()) {
            removeLocked(j);
        }
    }

    private final Runnable mEvaluate = this::evaluate;

    private void start(Job j, boolean deadlineExpired) {
        Intent intent = new Intent().setComponent(j.info.getService());
        final Running[] holder = new Running[1];
        try {
            AppServices.Binding b = mServices.bind(j.info.getService(), intent,
                    binder -> mHandler.post(() -> started(holder[0], binder, deadlineExpired)),
                    // A moment later: sysd says why it ended beside that.
                    () -> mHandler.postDelayed(() -> died(holder[0]), DIED_WAIT_MS));
            if (b == null) {
                return;
            }
            Running r = new Running(j, b);
            holder[0] = r;
            r.timeout = () -> {
                if (j.running == r) {
                    stop(r, JobParameters.STOP_REASON_TIMEOUT);
                }
            };
            synchronized (this) {
                if (mJobs.contains(j)) {
                    j.running = r;
                    if (j.trigger != null) {
                        j.trigger.started();
                    }
                }
            }
            if (j.running != r) {
                // Canceled or replaced since it was found due.
                mServices.unbind(b);
                return;
            }
            mHandler.postDelayed(r.timeout, MAX_RUN_MS);
        } catch (RemoteException e) {
            Slog.w(TAG, "cannot bind " + j.info.getService(), e);
        }
    }

    private void started(Running r, IBinder binder, boolean deadlineExpired) {
        if (r == null || r.job.running != r) {
            return;
        }
        if (binder == null) {
            Slog.w(TAG, r.job.info.getService() + " returned no binder");
            finish(r, false);
            return;
        }
        // As on Android, only a job that asks for a network is given one.
        NetworkState n = r.job.info.getRequiredNetwork() != null ? networkFor(r.job) : null;
        if (n == null && r.job.info.getRequiredNetwork() != null && !deadlineExpired) {
            // The network went while the app's process started.
            r.constraintStop = true;
            finish(r, true);
            return;
        }
        Network network = n != null ? new Network(n.id) : null;
        r.network = n != null ? n.id : 0;
        r.service = IJobService.Stub.asInterface(binder);
        Uri[] uris = null;
        String[] authorities = null;
        if (r.job.trigger != null) {
            synchronized (this) {
                List<Uri> u = r.job.trigger.toldUris();
                List<String> a = r.job.trigger.toldAuthorities();
                uris = u != null ? u.toArray(new Uri[0]) : null;
                authorities = a != null ? a.toArray(new String[0]) : null;
            }
        }
        r.params = new JobParameters(r, r.job.namespace, r.job.info.getId(),
                r.job.info.getExtras(), r.job.info.getTransientExtras(),
                r.job.info.getClipData(), r.job.info.getClipGrantFlags(), deadlineExpired,
                false /* isExpedited */, false /* isUserInitiated */,
                uris, authorities, network);
        Slog.i(TAG, "starting job " + r.job.info.getId() + " of " + r.job.packageName);
        try {
            r.service.startJob(r.params);
        } catch (RemoteException e) {
            finish(r, false);
        }
    }

    /**
     * The process of {@code r} ended before the job did: it runs again after
     * its back-off, as on Android (JobServiceContext.onServiceDisconnected),
     * unless the app was stopped or its data cleared.
     */
    private void died(Running r) {
        if (r == null || r.job.running != r) {
            return;
        }
        boolean again = mServices.jobsGoOn(r.binding.process);
        Slog.i(TAG, "the process of job " + r.job.info.getId() + " of " + r.job.packageName
                + " ended" + (again ? ": it is scheduled again" : ""));
        finish(r, again);
    }

    private void stop(Running r, int reason) {
        if (r.service != null && r.params != null) {
            r.params.setStopReason(reason, JobParameters.INTERNAL_STOP_REASON_UNKNOWN,
                    "stopped by the job scheduler");
            try {
                r.service.stopJob(r.params);
                return;
            } catch (RemoteException e) {
                // Gone: finished below.
            }
        }
        finish(r, false);
    }

    /** The job ended: unbound; rescheduled, repeated (periodic) or removed. */
    private void finish(Running r, boolean reschedule) {
        Job j = r.job;
        synchronized (this) {
            if (j.running != r) {
                return;
            }
            j.running = null;
            // It would keep the service's binder until it is due.
            mHandler.removeCallbacks(r.timeout);
            // Work delivered but not completed goes back to the queue.
            for (int i = r.delivered.size() - 1; i >= 0; i--) {
                j.work.addFirst(r.delivered.get(i));
            }
            long now = SystemClock.elapsedRealtime();
            if (reschedule && r.constraintStop) {
                // Not the job's failure: it runs again once the constraint
                // is met, without a back-off.
                j.earliest = now;
            } else if (reschedule) {
                j.failures++;
                long backoff = j.info.getInitialBackoffMillis();
                long delay = j.info.getBackoffPolicy() == JobInfo.BACKOFF_POLICY_LINEAR
                        ? backoff * j.failures : backoff << Math.min(j.failures - 1, 20);
                j.earliest = now + Math.min(delay, 5 * 60 * 60 * 1000L);
            } else {
                endLocked(j, now);
            }
            if (j.trigger != null && (reschedule || !j.work.isEmpty())) {
                j.trigger.again(now);
            }
            if (j.info.isPersisted()) {
                persistLocked();
            }
        }
        mServices.unbind(r.binding);
        mHandler.post(this::evaluate);
    }
}
