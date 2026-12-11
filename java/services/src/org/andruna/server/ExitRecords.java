package org.andruna.server;

import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.function.IntUnaryOperator;

/**
 * Why app processes ended, as Android's AppExitInfoTracker keeps it for
 * {@code getHistoricalProcessExitReasons} (ADR 0142, ADR 0187).
 *
 * <p>An end is seen twice: the process's binder dies, and sysd reports the
 * exit with its cause ({@code process-exit}). The two come in either order;
 * the record is written when both are there, or {@link #PAIR_MS} after the
 * first. A cause that comes later still completes the record. Processes
 * are matched by start sequence, never by pid, which Windows uses again.
 *
 * <p>What sysd reports is mapped as Android records the same end. Where the
 * system server had the process ended ({@link #killing}), the reason it
 * gave then is the record's.
 *
 * <p>The last {@link #MAX_PER_PACKAGE} records of each package are kept in a
 * file of the system server's data, written whole to a temporary file and
 * renamed. Plain Java, so the host tests run it.
 */
public final class ExitRecords {
    /** AppExitInfoTracker keeps this many records per package. */
    public static final int MAX_PER_PACKAGE = 16;
    /** How long a record waits for the other report of the same end. */
    public static final long PAIR_MS = 2_000;
    /** How long {@link #flush} waits for the file. */
    private static final long FLUSH_MS = 5_000;
    /** Ends whose record is written, kept for a cause that comes late. */
    private static final int MAX_DONE = 64;
    /** The longest description kept. */
    static final int MAX_DESCRIPTION = 1024;

    // ApplicationExitInfo.REASON_* and SUBREASON_*.
    public static final int REASON_UNKNOWN = 0;
    public static final int REASON_EXIT_SELF = 1;
    public static final int REASON_SIGNALED = 2;
    public static final int REASON_CRASH = 4;
    public static final int REASON_CRASH_NATIVE = 5;
    public static final int REASON_INITIALIZATION_FAILURE = 7;
    public static final int REASON_PERMISSION_CHANGE = 8;
    public static final int REASON_USER_REQUESTED = 10;
    public static final int REASON_OTHER = 13;
    public static final int REASON_PACKAGE_STATE_CHANGE = 15;
    public static final int SUBREASON_UNKNOWN = 0;
    public static final int SUBREASON_TRIM_EMPTY = 4;
    public static final int SUBREASON_FORCE_STOP = 21;
    public static final int SUBREASON_REMOVE_TASK = 22;
    /** {@code RunningAppProcessInfo.IMPORTANCE_GONE}. */
    public static final int IMPORTANCE_GONE = 1000;
    private static final int SIGKILL = 9;

    private static final int MAGIC = 0x45584954; // "EXIT"
    private static final int VERSION = 1;
    /** A file with more packages is not trusted. */
    private static final int MAX_PACKAGES = 10_000;

    /** One end of a process. */
    public static final class Record {
        public final String packageName;
        public final String processName;
        public final int pid;
        public final int uid;
        public final int importance;
        /** Wall clock, milliseconds. */
        public final long timestamp;
        public int reason = REASON_UNKNOWN;
        public int subReason = SUBREASON_UNKNOWN;
        public int status;
        /** May be null. */
        public String description;

        Record(String packageName, String processName, int pid, int uid, int importance,
                long timestamp) {
            this.packageName = packageName;
            this.processName = processName;
            this.pid = pid;
            this.uid = uid;
            this.importance = importance;
            this.timestamp = timestamp;
        }

        private void set(int reason, int subReason, int status, String description) {
            this.reason = reason;
            this.subReason = subReason;
            this.status = status;
            this.description = description != null && description.length() > MAX_DESCRIPTION
                    ? description.substring(0, MAX_DESCRIPTION) : description;
        }

        @Override
        public String toString() {
            return packageName + " pid=" + pid + " reason=" + reason + "/" + subReason
                    + " status=" + status + " importance=" + importance + " " + description;
        }
    }

    /** What sysd reported: {@code process-exit}'s code, cause and text. */
    private static final class Cause {
        final int code;
        final String word;
        final String text;

        Cause(int code, String word, String text) {
            this.code = code;
            this.word = word;
            this.text = text;
        }
    }

    /** The reason the system server gave when it had a process ended. */
    private static final class Kill {
        final int reason;
        final int subReason;
        final String description;

        Kill(int reason, int subReason, String description) {
            this.reason = reason;
            this.subReason = subReason;
            this.description = description;
        }
    }

    /** An attached process, until its record is written. */
    private static final class Proc {
        final long seq;
        final String packageName;
        final String processName;
        final int pid;
        final int uid;
        /** Its importance before it ended, once known. */
        Integer importance;
        boolean crashed;
        Kill kill;
        boolean dead;
        Cause cause;
        /** When the first report of its end came; 0 while it runs. */
        long ended;
        ScheduledFuture<?> timer;

        Proc(long seq, String packageName, String processName, int pid, int uid) {
            this.seq = seq;
            this.packageName = packageName;
            this.processName = processName;
            this.pid = pid;
            this.uid = uid;
        }
    }

    /** A process whose record was written. */
    private static final class Done {
        final Proc proc;
        /** Null when its package was forgotten. */
        final Record record;

        Done(Proc proc, Record record) {
            this.proc = proc;
            this.record = record;
        }
    }

    private final File mFile;
    private final long mPairMs;
    private final IntUnaryOperator mImportance;
    private final Map<Long, Proc> mProcs = new HashMap<>();
    private final Map<Long, Done> mDone = new LinkedHashMap<>() {
        @Override
        protected boolean removeEldestEntry(Map.Entry<Long, Done> e) {
            return size() > MAX_DONE;
        }
    };
    /** Each package's records, oldest first. */
    private final Map<String, List<Record>> mRecords;
    /** Serializes the writes of the file; taken before the records' lock. */
    private final Object mWrite = new Object();
    private final ScheduledExecutorService mThread = Executors.newSingleThreadScheduledExecutor(
            r -> {
                Thread t = new Thread(r, "exit-records");
                t.setDaemon(true);
                return t;
            });

    /**
     * Records kept in {@code file} (null: in memory only), read from it
     * now. {@code importance} answers the importance of a running (or just
     * ended) process by pid; it is called without this class's lock.
     */
    public ExitRecords(File file, IntUnaryOperator importance) {
        this(file, importance, PAIR_MS);
    }

    ExitRecords(File file, IntUnaryOperator importance, long pairMs) {
        mFile = file;
        mImportance = importance;
        mPairMs = pairMs;
        mRecords = load();
    }

    /** A process attached: the launch {@code seq} of {@code packageName}. */
    public synchronized void attached(long seq, String packageName, String processName, int pid,
            int uid) {
        if (!mDone.containsKey(seq)) {
            mProcs.put(seq, new Proc(seq, packageName, processName, pid, uid));
        }
    }

    /** The running process {@code pid} reported that it crashed; it ends now. */
    public void crashed(int pid) {
        int importance = mImportance.applyAsInt(pid);
        synchronized (this) {
            Proc p = running(pid);
            if (p != null) {
                p.crashed = true;
                p.importance = importance;
            }
        }
    }

    /** The system server has sysd end the running process {@code pid}, for this reason. */
    public void killing(int pid, int reason, int subReason, String description) {
        int importance = mImportance.applyAsInt(pid);
        synchronized (this) {
            Proc p = running(pid);
            if (p != null && p.kill == null) {
                p.kill = new Kill(reason, subReason, description);
                p.importance = importance;
            }
        }
    }

    private Proc running(int pid) {
        for (Proc p : mProcs.values()) {
            if (p.pid == pid && p.ended == 0) {
                return p;
            }
        }
        return null;
    }

    /** The binder of the process {@code seq}, pid {@code pid}, died. */
    public void died(long seq, int pid) {
        int importance = mImportance.applyAsInt(pid);
        synchronized (this) {
            Proc p = mProcs.get(seq);
            if (p == null || p.dead) {
                return;
            }
            p.dead = true;
            ended(p, importance);
        }
    }

    /**
     * sysd's {@code process-exit}: the process {@code seq} of
     * {@code packageName} ended with {@code code} for {@code cause}.
     * {@code uid} is the package's, for a process that never attached.
     */
    public void exited(String packageName, int pid, long seq, int code, String cause, String text,
            int uid) {
        int importance = mImportance.applyAsInt(pid);
        synchronized (this) {
            Cause c = new Cause(code, cause, text == null || text.isEmpty() ? null : text);
            Done done = mDone.get(seq);
            if (done != null) {
                // The record did not wait this long; it is completed now.
                if (done.record != null && done.proc.cause == null) {
                    done.proc.cause = c;
                    describe(done.proc, done.record);
                    saveSoon();
                }
                return;
            }
            Proc p = mProcs.get(seq);
            if (p == null) {
                // It ended before it attached: no binder will die.
                p = new Proc(seq, packageName, packageName, pid, uid);
                p.dead = true;
                p.importance = IMPORTANCE_GONE;
            }
            p.cause = c;
            ended(p, importance);
        }
    }

    /** One report of {@code p}'s end is there: the record now, or when the other is. */
    private void ended(Proc p, int importance) {
        if (p.ended == 0) {
            p.ended = System.currentTimeMillis();
        }
        if (p.importance == null) {
            p.importance = importance;
        }
        if (p.dead && p.cause != null) {
            finish(p);
        } else {
            p.timer = mThread.schedule(() -> {
                synchronized (this) {
                    if (mProcs.get(p.seq) == p) {
                        finish(p);
                    }
                }
            }, mPairMs, TimeUnit.MILLISECONDS);
        }
    }

    private void finish(Proc p) {
        if (p.timer != null) {
            p.timer.cancel(false);
        }
        mProcs.remove(p.seq);
        Record r = new Record(p.packageName, p.processName, p.pid, p.uid, p.importance, p.ended);
        describe(p, r);
        mDone.put(p.seq, new Done(p, r));
        List<Record> l = mRecords.computeIfAbsent(p.packageName, k -> new ArrayList<>());
        l.add(r);
        while (l.size() > MAX_PER_PACKAGE) {
            l.remove(0);
        }
        saveSoon();
    }

    /** Fills the reason of {@code r} from what is known of {@code p}. */
    private static void describe(Proc p, Record r) {
        Cause c = p.cause;
        String word = c != null ? c.word : "";
        if (p.crashed || word.equals("crash")) {
            // Android describes it as "crash"; sysd's report says which.
            r.set(REASON_CRASH, SUBREASON_UNKNOWN, 0,
                    word.equals("crash") && c.text != null ? c.text : "crash");
            return;
        }
        if (p.kill != null && (c == null || word.equals("requested"))) {
            r.set(p.kill.reason, p.kill.subReason, 0, p.kill.description);
            return;
        }
        switch (word) {
            case "exit":
                r.set(REASON_EXIT_SELF, SUBREASON_UNKNOWN, c.code, null);
                break;
            case "signal":
                r.set(REASON_SIGNALED, SUBREASON_UNKNOWN, c.code, null);
                break;
            case "killed":
                // TerminateProcess is Windows' SIGKILL.
                r.set(REASON_SIGNALED, SUBREASON_UNKNOWN, SIGKILL, null);
                break;
            case "crash-native":
                r.set(REASON_CRASH_NATIVE, SUBREASON_UNKNOWN, c.code, c.text);
                break;
            case "start-failed":
                r.set(REASON_INITIALIZATION_FAILURE, SUBREASON_UNKNOWN, 0, c.text);
                break;
            case "window-closed":
                r.set(REASON_USER_REQUESTED, SUBREASON_REMOVE_TASK, 0, "remove task");
                break;
            case "data-cleared":
                r.set(REASON_USER_REQUESTED, SUBREASON_FORCE_STOP, 0,
                        "stop " + p.packageName + " due to clear data");
                break;
            case "permission-revoked":
                // As PermissionManagerService ends it.
                r.set(REASON_PERMISSION_CHANGE, SUBREASON_UNKNOWN, 0, "permissions revoked");
                break;
            case "stopped":
                r.set(REASON_USER_REQUESTED, SUBREASON_FORCE_STOP, 0, "stop " + p.packageName);
                break;
            case "replaced":
                r.set(REASON_OTHER, SUBREASON_UNKNOWN, 0,
                        "replaced by a process with a window");
                break;
            case "shutdown":
                r.set(REASON_OTHER, SUBREASON_UNKNOWN, 0, "the system stopped");
                break;
            case "requested":
                // Asked for by a system server that ended since.
                r.set(REASON_OTHER, SUBREASON_UNKNOWN, 0, "stopped by the system");
                break;
            default:
                r.set(REASON_UNKNOWN, SUBREASON_UNKNOWN, 0, null);
                break;
        }
    }

    /**
     * The records of {@code uid}, newest first: of {@code packageName} (null:
     * every package of the uid), of {@code pid} when not 0, at most
     * {@code max} when not 0.
     */
    public synchronized List<Record> query(int uid, String packageName, int pid, int max) {
        // sysd said how these ended; their binder's death is on its way.
        for (Proc p : new ArrayList<>(mProcs.values())) {
            if (p.uid == uid && p.cause != null) {
                finish(p);
            }
        }
        List<Record> out = new ArrayList<>();
        for (List<Record> l : mRecords.values()) {
            for (Record r : l) {
                if (r.uid == uid && (packageName == null || packageName.equals(r.packageName))
                        && (pid <= 0 || r.pid == pid)) {
                    out.add(r);
                }
            }
        }
        // The sort is stable: of the same time, the later record comes first.
        Collections.reverse(out);
        out.sort((a, b) -> Long.compare(b.timestamp, a.timestamp));
        return max > 0 && out.size() > max ? new ArrayList<>(out.subList(0, max)) : out;
    }

    /**
     * Forgets {@code packageName}'s records (it was uninstalled), also of
     * its processes that are ending now; the number dropped.
     */
    public synchronized int forgetPackage(String packageName) {
        for (Iterator<Proc> it = mProcs.values().iterator(); it.hasNext();) {
            Proc p = it.next();
            if (p.packageName.equals(packageName)) {
                if (p.timer != null) {
                    p.timer.cancel(false);
                }
                it.remove();
                mDone.put(p.seq, new Done(p, null));
            }
        }
        mDone.replaceAll((seq, d) -> d.proc.packageName.equals(packageName)
                ? new Done(d.proc, null) : d);
        List<Record> l = mRecords.remove(packageName);
        if (l != null) {
            saveSoon();
        }
        return l != null ? l.size() : 0;
    }

    /**
     * The system server ends: writes the record of every process whose end
     * was reported, and the file, before it returns.
     */
    public void flush() {
        synchronized (this) {
            for (Proc p : new ArrayList<>(mProcs.values())) {
                if (p.ended != 0) {
                    finish(p);
                }
            }
        }
        try {
            // After the writes already asked for, so none is left.
            mThread.submit(this::save).get(FLUSH_MS, TimeUnit.MILLISECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        } catch (ExecutionException | TimeoutException e) {
            System.err.println("cannot write " + mFile + ": " + e);
        }
    }

    private void saveSoon() {
        if (mFile != null) {
            mThread.execute(this::save);
        }
    }

    private Map<String, List<Record>> load() {
        Map<String, List<Record>> out = new LinkedHashMap<>();
        if (mFile == null) {
            return out;
        }
        File file = mFile;
        if (!file.isFile()) {
            // save() ended between removing the old file and renaming the
            // new one, which was synced before.
            file = new File(mFile.getPath() + ".new");
            if (!file.isFile()) {
                return out;
            }
        }
        try (DataInputStream in = new DataInputStream(
                new BufferedInputStream(new FileInputStream(file)))) {
            if (in.readInt() != MAGIC || in.readInt() != VERSION) {
                return out;
            }
            int packages = in.readInt();
            if (packages < 0 || packages > MAX_PACKAGES) {
                return out;
            }
            for (int i = 0; i < packages; i++) {
                String pkg = in.readUTF();
                int n = in.readInt();
                if (n < 0 || n > MAX_PER_PACKAGE) {
                    return new LinkedHashMap<>();
                }
                List<Record> l = new ArrayList<>();
                for (int j = 0; j < n; j++) {
                    Record r = new Record(pkg, in.readUTF(), in.readInt(), in.readInt(),
                            in.readInt(), in.readLong());
                    int reason = in.readInt();
                    int subReason = in.readInt();
                    int status = in.readInt();
                    r.set(reason, subReason, status, in.readBoolean() ? in.readUTF() : null);
                    l.add(r);
                }
                out.put(pkg, l);
            }
        } catch (IOException e) {
            // A cut or unreadable file: none of it is trusted.
            return new LinkedHashMap<>();
        }
        return out;
    }

    private void save() {
        if (mFile == null) {
            return;
        }
        synchronized (mWrite) {
            try {
                write(bytes());
            } catch (IOException e) {
                System.err.println("cannot write " + mFile + ": " + e);
            }
        }
    }

    private synchronized byte[] bytes() throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (DataOutputStream out = new DataOutputStream(bytes)) {
            out.writeInt(MAGIC);
            out.writeInt(VERSION);
            out.writeInt(mRecords.size());
            for (Map.Entry<String, List<Record>> e : mRecords.entrySet()) {
                out.writeUTF(e.getKey());
                out.writeInt(e.getValue().size());
                for (Record r : e.getValue()) {
                    out.writeUTF(r.processName);
                    out.writeInt(r.pid);
                    out.writeInt(r.uid);
                    out.writeInt(r.importance);
                    out.writeLong(r.timestamp);
                    out.writeInt(r.reason);
                    out.writeInt(r.subReason);
                    out.writeInt(r.status);
                    out.writeBoolean(r.description != null);
                    if (r.description != null) {
                        out.writeUTF(r.description);
                    }
                }
            }
        }
        return bytes.toByteArray();
    }

    private void write(byte[] bytes) throws IOException {
        File dir = mFile.getParentFile();
        if (dir != null) {
            dir.mkdirs();
        }
        File tmp = new File(mFile.getPath() + ".new");
        try (FileOutputStream f = new FileOutputStream(tmp)) {
            f.write(bytes);
            f.getFD().sync();
        }
        if (!tmp.renameTo(mFile)) {
            // Windows-backed directories refuse a rename over a file.
            mFile.delete();
            if (!tmp.renameTo(mFile)) {
                throw new IOException("cannot replace " + mFile);
            }
        }
    }
}
