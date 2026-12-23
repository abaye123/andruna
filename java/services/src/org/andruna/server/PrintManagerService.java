package org.andruna.server;

import android.app.ActivityManager;
import android.app.PendingIntent;
import android.content.ComponentName;
import android.content.IIntentSender;
import android.content.Intent;
import android.content.IntentSender;
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.RemoteException;
import android.os.SystemClock;
import android.os.UserHandle;
import android.print.AndrunaPrinting;
import android.print.IPrintDocumentAdapter;
import android.print.IPrintJobStateChangeListener;
import android.print.IPrintManager;
import android.print.IPrintServicesChangeListener;
import android.print.PageRange;
import android.print.PrintAttributes;
import android.print.PrintAttributes.Margins;
import android.print.PrintAttributes.MediaSize;
import android.print.PrintAttributes.Resolution;
import android.print.PrintDocumentInfo;
import android.print.PrintJobId;
import android.print.PrintJobInfo;
import android.print.PrintManager;
import android.printservice.PrintServiceInfo;
import android.printservice.recommendation.RecommendationInfo;
import android.util.Slog;

import org.andruna.server.gen.UnsupportedIPrintManager;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * {@code print} (ADR 0139, ADR 0242): Android's print manager with Windows'
 * printers behind it, and no print services.
 *
 * <p>{@code PrintManager.print} gives the app a job and a pending intent of
 * the system for the print dialog, as Android's does. When the app sends it
 * ({@link #start}), Windows' print dialog opens over the app's window, whose
 * activity pauses. With the paper the user chose the app's own process lays
 * the document out, writes its PDF and turns the pages into pixels
 * ({@link AndrunaPrinting}); it asks its {@link Session} for a file for each
 * page and sysd prints them. No PDF of an app's is read outside of the app.
 *
 * <p>Implemented: print, getPrintJobInfos, getPrintJobInfo, cancelPrintJob,
 * the job listeners, and getPrintServices and getPrintServiceRecommendations
 * (none). Other methods: Android's unsupported path.
 */
public final class PrintManagerService extends UnsupportedIPrintManager {
    public static final String NAME = "print";
    private static final String TAG = "AndrunaPrint";

    /** Android's print dialog, in the platform's package here. */
    private static final String ACTIVITY = "com.android.printspooler.ui.PrintActivity";
    /** The most jobs remembered for an app while it runs. */
    private static final int MAX_JOBS = 50;
    /** How long the app's activity stays paused for a document that is being written. */
    private static final long HOLD_MS = 20_000;
    /** How long a job waits for the app's next page before it is given up, as sysd's. */
    private static final long IDLE_MS = 15 * 60_000;

    private final Coverage mCoverage;
    private final Packages mPackages;
    private final IntentSenders mIntentSenders;
    /** Guarded by this object, as is what {@link Job} says. */
    private final Map<Integer, List<Job>> mJobs = new HashMap<>();
    private final Map<IBinder, Listener> mListeners = new HashMap<>();
    private int mNextNumber = 1;

    /** One print job of an app's. */
    final class Job implements IBinder.DeathRecipient {
        final int uid;
        final String packageName;
        /** sysd's number for it. */
        final int number;
        final IBinder adapter;
        final PrintJobInfo info;
        IntentSender dialog;
        boolean started;
        /** The app cancelled it. */
        volatile boolean canceled;
        /** {@link BrokerCodec#PRINT_FINISHED} and the like, once it is known. */
        private int mOutcome = -1;
        /** When the app last asked for something. */
        private long mAsked;
        /** The app is given a file for a page, or a page is being printed. */
        private boolean mBusy;
        /** Who waits for the page to be printed; null when none is asked for. */
        private IBinder mDraw;
        /** The app's binder that hears that the job is over. */
        private IBinder mWatch;

        Job(int uid, String packageName, int number, IBinder adapter, PrintJobInfo info) {
            this.uid = uid;
            this.packageName = packageName;
            this.number = number;
            this.adapter = adapter;
            this.info = info;
        }

        BrokerCodec.Caller caller() {
            return new BrokerCodec.Caller(uid, packageName);
        }

        /** The first outcome counts. */
        void over(int outcome) {
            synchronized (this) {
                if (mOutcome < 0) {
                    mOutcome = outcome;
                }
                notifyAll();
            }
        }

        /** {@code watch} hears when the job is over, or at once when it is. */
        void begin(IBinder watch) {
            synchronized (this) {
                if (mOutcome < 0) {
                    mWatch = watch;
                    return;
                }
            }
            tell(watch, AndrunaPrinting.OVER, false);
        }

        synchronized boolean isOver() {
            return mOutcome >= 0;
        }

        /**
         * The app asks for something: one thing at a time, so that it holds
         * no more than one thread of the system's. False when it may not.
         */
        synchronized boolean ask() {
            if (mOutcome >= 0 || mBusy) {
                return false;
            }
            mBusy = true;
            return true;
        }

        synchronized void answered() {
            mBusy = false;
            mAsked = SystemClock.uptimeMillis();
        }

        /** Has the job's own thread print the page; {@code tell} hears how it went. */
        void draw(IBinder tell) {
            synchronized (this) {
                if (mOutcome < 0) {
                    mDraw = tell;
                    notifyAll();
                    return;
                }
            }
            tell(tell, AndrunaPrinting.DRAWN, false);
        }

        /**
         * Prints the pages the app asks to print, until the job is over;
         * the outcome. An app that asks for nothing does not keep its
         * activity paused ({@code release}), nor the job open, for good.
         */
        int serve(Runnable release) throws InterruptedException {
            long began = SystemClock.uptimeMillis();
            boolean held = true;
            synchronized (this) {
                mAsked = began;
            }
            IBinder draw;
            while (true) {
                synchronized (this) {
                    while (mDraw == null && mOutcome < 0) {
                        long now = SystemClock.uptimeMillis();
                        if (now - mAsked >= IDLE_MS) {
                            Slog.w(TAG, packageName + " does not go on with print job " + number);
                            mOutcome = BrokerCodec.PRINT_FAILED;
                            break;
                        }
                        if (held && now - began >= HOLD_MS) {
                            break;
                        }
                        long left = mAsked + IDLE_MS - now;
                        wait(held ? Math.min(left, began + HOLD_MS - now) : left);
                    }
                    draw = mDraw;
                    mDraw = null;
                    if (mOutcome >= 0) {
                        break;
                    }
                }
                if (held && (draw != null
                        || SystemClock.uptimeMillis() - began >= HOLD_MS)) {
                    held = false;
                    release.run();
                }
                if (draw != null) {
                    boolean drawn = drawPage(this);
                    answered();
                    tell(draw, AndrunaPrinting.DRAWN, drawn);
                }
            }
            if (draw != null) {
                tell(draw, AndrunaPrinting.DRAWN, false);
            }
            IBinder watch;
            int outcome;
            synchronized (this) {
                watch = mWatch;
                outcome = mOutcome;
            }
            if (watch != null) {
                tell(watch, AndrunaPrinting.OVER, false);
            }
            return outcome;
        }

        /** The app's process ended: Android forgets its jobs too. */
        @Override
        public void binderDied() {
            over(BrokerCodec.PRINT_FAILED);
            forget(this);
        }
    }

    private static final class Listener {
        final IPrintJobStateChangeListener listener;
        final int uid;
        final int appId;

        Listener(IPrintJobStateChangeListener listener, int uid, int appId) {
            this.listener = listener;
            this.uid = uid;
            this.appId = appId;
        }
    }

    public PrintManagerService(Packages packages, IntentSenders intentSenders) {
        mCoverage = new Coverage(NAME, getClass(), IPrintManager.Stub.class);
        mPackages = packages;
        mIntentSenders = intentSenders;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    // --- the jobs ---------------------------------------------------------------

    @Override
    public Bundle print(String printJobName, IPrintDocumentAdapter printAdapter,
            PrintAttributes attributes, String packageName, int appId, int userId) {
        int uid = Binder.getCallingUid();
        if (packageName == null || mPackages.uid(packageName) != uid) {
            throw new SecurityException(packageName + " is not of uid " + uid);
        }
        if (printJobName == null || printJobName.isEmpty()) {
            throw new IllegalArgumentException("printJobName cannot be empty");
        }
        if (printAdapter == null) {
            throw new IllegalArgumentException("printAdapter cannot be null");
        }
        PrintJobInfo info = new PrintJobInfo();
        info.setId(new PrintJobId());
        info.setAppId(UserHandle.getAppId(uid));
        info.setLabel(printJobName);
        info.setAttributes(attributes != null ? attributes
                : new PrintAttributes.Builder().build());
        info.setState(PrintJobInfo.STATE_CREATED);
        info.setCopies(1);
        info.setCreationTime(System.currentTimeMillis());
        Job job;
        synchronized (this) {
            job = new Job(uid, packageName, mNextNumber++, printAdapter.asBinder(), info);
            List<Job> all = mJobs.computeIfAbsent(uid, k -> new ArrayList<>());
            if (all.size() >= MAX_JOBS && !all.removeIf(PrintManagerService::old)) {
                Slog.w(TAG, packageName + " has too many print jobs");
                return null;
            }
            all.add(job);
        }
        try {
            job.adapter.linkToDeath(job, 0);
        } catch (RemoteException e) {
            forget(job);
            return null;
        }
        long ident = Binder.clearCallingIdentity();
        try {
            Intent intent = new Intent(PrintManager.ACTION_PRINT_DIALOG)
                    .setComponent(new ComponentName(Packages.FRAMEWORK, ACTIVITY))
                    .setData(Uri.fromParts("printjob", info.getId().flattenToString(), null));
            IIntentSender sender = mIntentSenders.get(
                    ActivityManager.INTENT_SENDER_ACTIVITY, Packages.FRAMEWORK,
                    Process.SYSTEM_UID, 0, new Intent[] {intent},
                    PendingIntent.FLAG_ONE_SHOT | PendingIntent.FLAG_CANCEL_CURRENT
                            | PendingIntent.FLAG_IMMUTABLE);
            job.dialog = new IntentSender(sender);
        } finally {
            Binder.restoreCallingIdentity(ident);
        }
        Bundle result = new Bundle();
        result.putParcelable(PrintManager.EXTRA_PRINT_JOB, info(job));
        result.putParcelable(PrintManager.EXTRA_PRINT_DIALOG_INTENT, job.dialog);
        return result;
    }

    private static boolean old(Job j) {
        int state = j.info.getState();
        return state == PrintJobInfo.STATE_COMPLETED || state == PrintJobInfo.STATE_CANCELED
                || state == PrintJobInfo.STATE_FAILED;
    }

    private synchronized void forget(Job job) {
        List<Job> all = mJobs.get(job.uid);
        if (all != null) {
            all.remove(job);
            if (all.isEmpty()) {
                mJobs.remove(job.uid);
            }
        }
    }

    private synchronized PrintJobInfo info(Job job) {
        return new PrintJobInfo(job.info);
    }

    /** The app id {@code appId} may see for the caller: its own, or any for the system. */
    private static boolean sees(int uid, int appId, int jobUid) {
        if (uid != Process.SYSTEM_UID) {
            return jobUid == uid;
        }
        return appId == PrintManager.APP_ID_ANY || UserHandle.getAppId(jobUid) == appId;
    }

    @Override
    public List<PrintJobInfo> getPrintJobInfos(int appId, int userId) {
        int uid = Binder.getCallingUid();
        List<PrintJobInfo> out = new ArrayList<>();
        synchronized (this) {
            for (List<Job> all : mJobs.values()) {
                for (Job j : all) {
                    if (sees(uid, appId, j.uid)) {
                        out.add(new PrintJobInfo(j.info));
                    }
                }
            }
        }
        return out;
    }

    private synchronized Job find(PrintJobId id, int uid, int appId) {
        for (List<Job> all : mJobs.values()) {
            for (Job j : all) {
                if (j.info.getId().equals(id) && sees(uid, appId, j.uid)) {
                    return j;
                }
            }
        }
        return null;
    }

    @Override
    public PrintJobInfo getPrintJobInfo(PrintJobId printJobId, int appId, int userId) {
        Job j = printJobId != null ? find(printJobId, Binder.getCallingUid(), appId) : null;
        return j != null ? info(j) : null;
    }

    /** The document is given up, also while the app is still writing it. */
    @Override
    public void cancelPrintJob(PrintJobId printJobId, int appId, int userId) {
        Job j = printJobId != null ? find(printJobId, Binder.getCallingUid(), appId) : null;
        if (j == null) {
            return;
        }
        boolean atOnce;
        synchronized (this) {
            // One whose dialog has not opened ends here.
            atOnce = !j.started;
            j.started = true;
            j.canceled = true;
            j.info.setCancelling(true);
            atOnce |= j.info.getState() == PrintJobInfo.STATE_FAILED;
        }
        if (atOnce) {
            state(j, PrintJobInfo.STATE_CANCELED);
        } else {
            j.over(BrokerCodec.PRINT_CANCELED);
        }
    }

    private void state(Job job, int state) {
        List<IPrintJobStateChangeListener> tell = new ArrayList<>();
        PrintJobId id;
        synchronized (this) {
            int now = job.info.getState();
            // The end is the end; Android lets an app cancel what failed.
            if (now == state || old(job) && !(now == PrintJobInfo.STATE_FAILED
                    && state == PrintJobInfo.STATE_CANCELED)) {
                return;
            }
            job.info.setState(state);
            id = job.info.getId();
            for (Listener l : mListeners.values()) {
                if (sees(l.uid, l.appId, job.uid)) {
                    tell.add(l.listener);
                }
            }
        }
        Slog.i(TAG, "print job " + job.number + " of " + job.packageName + ": "
                + PrintJobInfo.stateToString(state));
        for (IPrintJobStateChangeListener l : tell) {
            try {
                l.onPrintJobStateChanged(id);
            } catch (RemoteException e) {
                // Its process ended; the listener goes with it.
            }
        }
    }

    @Override
    public void addPrintJobStateChangeListener(IPrintJobStateChangeListener listener, int appId,
            int userId) {
        IBinder b = listener.asBinder();
        int uid = Binder.getCallingUid();
        synchronized (this) {
            if (mListeners.putIfAbsent(b, new Listener(listener, uid, appId)) != null) {
                return;
            }
        }
        try {
            b.linkToDeath(() -> removeListener(b), 0);
        } catch (RemoteException e) {
            removeListener(b);
        }
    }

    private synchronized void removeListener(IBinder b) {
        mListeners.remove(b);
    }

    @Override
    public void removePrintJobStateChangeListener(IPrintJobStateChangeListener listener,
            int userId) {
        removeListener(listener.asBinder());
    }

    // --- printing ---------------------------------------------------------------

    /**
     * The job whose dialog the system's pending intent {@code intent} opens
     * for the app {@code asker}, once; null for any other intent.
     */
    Job claim(Intent intent, int asker) {
        if (!asks(intent) || intent.getData() == null) {
            return null;
        }
        String id = intent.getData().getSchemeSpecificPart();
        synchronized (this) {
            for (Job j : mJobs.getOrDefault(asker, List.of())) {
                if (!j.started && j.info.getId().flattenToString().equals(id)) {
                    j.started = true;
                    return j;
                }
            }
        }
        return null;
    }

    /** The dialog of the claimed {@code job} could not open. */
    void notStarted(Job job) {
        state(job, PrintJobInfo.STATE_CANCELED);
    }

    static boolean asks(Intent intent) {
        return intent != null && PrintManager.ACTION_PRINT_DIALOG.equals(intent.getAction())
                && intent.getComponent() != null
                && ACTIVITY.equals(intent.getComponent().getClassName())
                && Packages.FRAMEWORK.equals(intent.getComponent().getPackageName());
    }

    /**
     * Prints {@code job} on a thread of its own. {@code release} lets the
     * activity behind the dialog go on: once the document is written, or
     * nothing will be.
     */
    void start(Job job, Runnable release) {
        Runnable once = new Runnable() {
            private boolean mDone;

            @Override
            public void run() {
                synchronized (this) {
                    if (mDone) {
                        return;
                    }
                    mDone = true;
                }
                release.run();
            }
        };
        Thread t = new Thread(() -> {
            try {
                run(job, once);
            } catch (IOException | RemoteException | RuntimeException e) {
                Slog.w(TAG, "print job " + job.number + " of " + job.packageName + ": "
                        + e.getMessage());
                state(job, PrintJobInfo.STATE_FAILED);
            } catch (InterruptedException e) {
                state(job, PrintJobInfo.STATE_FAILED);
            } finally {
                once.run();
            }
        }, "andruna-print-" + job.number);
        t.setDaemon(true);
        t.start();
    }

    private void run(Job job, Runnable release)
            throws IOException, RemoteException, InterruptedException {
        PrintAttributes asked = info(job).getAttributes();
        BrokerCodec.Message open = BrokerCodec.call(BrokerCodec.PRINT_OPEN, job.caller());
        open.request = job.number;
        open.title = job.info.getLabel();
        MediaSize size = asked.getMediaSize();
        if (size != null) {
            // UNKNOWN_PORTRAIT and UNKNOWN_LANDSCAPE, 1 mil by the largest
            // number, are no paper but say how it is to lie.
            open.width = size.getWidthMils();
            open.height = size.getHeightMils();
        }
        open.flag = asked.getColorMode() == PrintAttributes.COLOR_MODE_MONOCHROME;
        // No time limit: the user decides.
        BrokerCodec.Message r;
        try {
            r = broker().call(open, 0);
        } catch (IOException | RuntimeException e) {
            unused(job);
            throw e;
        }
        if (r.kind != BrokerCodec.PRINT_SETUP) {
            unused(job);
            state(job, PrintJobInfo.STATE_CANCELED);
            return;
        }
        int outcome = BrokerCodec.PRINT_FAILED;
        try {
            BrokerCodec.PrintSetup setup = r.print;
            PrintAttributes attributes = attributes(setup);
            synchronized (this) {
                // Not the printer's name: the app never learns it.
                job.info.setAttributes(attributes);
            }
            if (job.isOver()) {
                // Cancelled, or its process ended, while the dialog was open.
                unused(job);
                outcome = job.serve(release);
                return;
            }
            Parcel data = Parcel.obtain();
            try {
                data.writeInterfaceToken(AndrunaPrinting.DESCRIPTOR);
                data.writeStrongBinder(new Session(job, release));
                attributes.writeToParcel(data, 0);
                data.writeInt(setup.pixelWidth);
                data.writeInt(setup.pixelHeight);
                data.writeIntArray(setup.ranges);
                if (!job.adapter.transact(AndrunaPrinting.PRINT, data, null,
                        IBinder.FLAG_ONEWAY)) {
                    throw new IOException("the app's adapter does not print");
                }
            } finally {
                data.recycle();
            }
            outcome = job.serve(release);
        } finally {
            BrokerCodec.Message end = BrokerCodec.call(BrokerCodec.PRINT_END, job.caller());
            end.request = job.number;
            end.outcome = outcome;
            // The spooler takes what it needs to take over the document.
            broker().call(end, 0);
            state(job, outcome == BrokerCodec.PRINT_FINISHED ? PrintJobInfo.STATE_COMPLETED
                    : outcome == BrokerCodec.PRINT_CANCELED ? PrintJobInfo.STATE_CANCELED
                    : PrintJobInfo.STATE_FAILED);
        }
    }

    /** Has sysd print the page the app wrote last, on the job's own thread. */
    private boolean drawPage(Job job) {
        state(job, PrintJobInfo.STATE_STARTED);
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.PRINT_DRAW, job.caller());
        m.request = job.number;
        try {
            // No time limit: the printer may ask the user for a file.
            BrokerCodec.Message r = broker().call(m, 0);
            boolean drawn = r.kind == BrokerCodec.PRINT_DRAWN && r.flag;
            if (!drawn) {
                job.over(r.kind == BrokerCodec.PRINT_DRAWN ? BrokerCodec.PRINT_CANCELED
                        : BrokerCodec.PRINT_FAILED);
            }
            return drawn;
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "a page of " + job.packageName + ": " + e.getMessage());
            job.over(BrokerCodec.PRINT_FAILED);
            return false;
        }
    }

    private static void tell(IBinder waiting, int what, boolean drawn) {
        Parcel data = Parcel.obtain();
        try {
            data.writeInterfaceToken(AndrunaPrinting.DESCRIPTOR);
            data.writeInt(drawn ? 1 : 0);
            waiting.transact(what, data, null, IBinder.FLAG_ONEWAY);
        } catch (RemoteException e) {
            // Its process ended.
        } finally {
            data.recycle();
        }
    }

    /** Nothing is printed: the app hears that it began and ended, as on Android. */
    private static void unused(Job job) {
        IPrintDocumentAdapter a = IPrintDocumentAdapter.Stub.asInterface(job.adapter);
        try {
            a.start();
            a.finish();
        } catch (RemoteException e) {
            // Its process ended.
        }
    }

    /** What the user chose, as Android tells it to the app. */
    static PrintAttributes attributes(BrokerCodec.PrintSetup s) {
        return new PrintAttributes.Builder()
                .setMediaSize(mediaSize(s.width, s.height))
                .setResolution(new Resolution("windows", s.dpi + " dpi", s.dpi, s.dpi))
                .setMinMargins(new Margins(s.left, s.top, s.right, s.bottom))
                .setColorMode(s.color ? PrintAttributes.COLOR_MODE_COLOR
                        : PrintAttributes.COLOR_MODE_MONOCHROME)
                .build();
    }

    /** Android's name for the paper when it has one: it is told by its size. */
    static MediaSize mediaSize(int width, int height) {
        boolean landscape = width > height;
        int w = Math.min(width, height);
        int h = Math.max(width, height);
        MediaSize best = null;
        int off = PAPER_TOLERANCE_MILS * 2 + 1;
        for (MediaSize m : MediaSize.getAllPredefinedSizes()) {
            MediaSize p = m.asPortrait();
            int dw = Math.abs(p.getWidthMils() - w);
            int dh = Math.abs(p.getHeightMils() - h);
            if (dw <= PAPER_TOLERANCE_MILS && dh <= PAPER_TOLERANCE_MILS && dw + dh < off) {
                off = dw + dh;
                best = p;
            }
        }
        if (best == null) {
            return new MediaSize("windows_" + width + "x" + height, "windows",
                    Math.max(width, 1), Math.max(height, 1));
        }
        return landscape ? best.asLandscape() : best;
    }

    /** Half a millimetre: the drivers round. */
    private static final int PAPER_TOLERANCE_MILS = 20;

    /** What the app's process asks while it prints one job. */
    private final class Session extends Binder {
        private final Job mJob;
        private final Runnable mRelease;

        Session(Job job, Runnable release) {
            mJob = job;
            mRelease = release;
        }

        @Override
        protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            if (Binder.getCallingUid() != mJob.uid) {
                return false;
            }
            switch (code) {
                case AndrunaPrinting.BEGIN -> {
                    data.enforceInterface(AndrunaPrinting.DESCRIPTOR);
                    IBinder watch = data.readStrongBinder();
                    if (watch != null) {
                        mJob.begin(watch);
                    }
                }
                case AndrunaPrinting.WRITTEN -> {
                    data.enforceInterface(AndrunaPrinting.DESCRIPTOR);
                    PrintDocumentInfo info = data.readInt() != 0
                            ? PrintDocumentInfo.CREATOR.createFromParcel(data) : null;
                    PageRange[] pages = data.createTypedArray(PageRange.CREATOR);
                    if (!mJob.ask()) {
                        reply.writeNoException();
                        return true;
                    }
                    mJob.answered();
                    synchronized (PrintManagerService.this) {
                        mJob.info.setDocumentInfo(info);
                        mJob.info.setPages(pages);
                    }
                    state(mJob, PrintJobInfo.STATE_QUEUED);
                    mRelease.run();
                    reply.writeNoException();
                }
                case AndrunaPrinting.PAGE -> {
                    data.enforceInterface(AndrunaPrinting.DESCRIPTOR);
                    ParcelFileDescriptor page = null;
                    if (mJob.ask()) {
                        try {
                            page = page();
                        } catch (IOException | RuntimeException e) {
                            Slog.w(TAG, "a page of " + mJob.packageName + ": " + e.getMessage());
                            mJob.over(BrokerCodec.PRINT_FAILED);
                        } finally {
                            mJob.answered();
                        }
                    }
                    reply.writeNoException();
                    if (page == null) {
                        reply.writeInt(0);
                    } else {
                        reply.writeInt(1);
                        page.writeToParcel(reply,
                                android.os.Parcelable.PARCELABLE_WRITE_RETURN_VALUE);
                    }
                }
                case AndrunaPrinting.DRAW -> {
                    data.enforceInterface(AndrunaPrinting.DESCRIPTOR);
                    IBinder tell = data.readStrongBinder();
                    if (tell == null) {
                        return true;
                    }
                    if (mJob.ask()) {
                        mJob.draw(tell);
                    } else {
                        tell(tell, AndrunaPrinting.DRAWN, false);
                    }
                }
                case AndrunaPrinting.END -> {
                    data.enforceInterface(AndrunaPrinting.DESCRIPTOR);
                    int outcome = data.readInt();
                    mJob.over(mJob.canceled ? BrokerCodec.PRINT_CANCELED
                            : outcome == BrokerCodec.PRINT_FINISHED
                                    || outcome == BrokerCodec.PRINT_CANCELED ? outcome
                            : BrokerCodec.PRINT_FAILED);
                }
                default -> {
                    return super.onTransact(code, data, reply, flags);
                }
            }
            return true;
        }

        /** The file for the next page. */
        private ParcelFileDescriptor page() throws IOException {
            BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.PRINT_PAGE, mJob.caller());
            m.request = mJob.number;
            BrokerCodec.Message r = broker().call(m, Broker.CALL_TIMEOUT_MS);
            if (r.kind != BrokerCodec.HANDLE) {
                throw new IOException("sysd answered " + r.kind + " to a page");
            }
            return Broker.adopt(r, "w");
        }
    }

    private static Broker broker() throws IOException {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        return b;
    }

    // --- print services: none ---------------------------------------------------

    @Override
    public List<PrintServiceInfo> getPrintServices(int selectionFlags, int userId) {
        return List.of();
    }

    @Override
    public List<RecommendationInfo> getPrintServiceRecommendations(int userId) {
        return List.of();
    }

    @Override
    public void addPrintServicesChangeListener(IPrintServicesChangeListener listener,
            int userId) {
    }

    @Override
    public void removePrintServicesChangeListener(IPrintServicesChangeListener listener,
            int userId) {
    }
}
