package org.andruna.server;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.EOFException;
import java.io.File;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;

/**
 * The persisted jobs (JobInfo.isPersisted), kept across system server
 * starts in the system server's data, as Android's JobStore keeps
 * jobs.xml. Each record holds the job's owner, its namespace, its run
 * window in wall-clock time and the JobInfo as its parcel bytes (opaque
 * here). The file is a {@link StateFile}. Plain
 * Java, so the host tests run it.
 */
public final class JobStore {
    /** The file format's version. */
    static final int VERSION = 1;
    private static final int MAGIC = 0x4a4f4253; // "JOBS"

    /** One persisted job. */
    public static final class Record {
        public final String packageName;
        public final int uid;
        /** The job's namespace, or null. */
        public final String namespace;
        /** When the job may run first, wall-clock milliseconds. */
        public final long earliestWallMs;
        /** Its deadline, wall-clock milliseconds; Long.MAX_VALUE for none. */
        public final long deadlineWallMs;
        public final int failures;
        /** The JobInfo's parcel. */
        public final byte[] info;

        public Record(String packageName, int uid, String namespace, long earliestWallMs,
                long deadlineWallMs, int failures, byte[] info) {
            this.packageName = packageName;
            this.uid = uid;
            this.namespace = namespace;
            this.earliestWallMs = earliestWallMs;
            this.deadlineWallMs = deadlineWallMs;
            this.failures = failures;
            this.info = info;
        }
    }

    private final StateFile mFile;

    /** The store in {@code file}; null keeps nothing (tests of other parts). */
    public JobStore(File file) {
        mFile = new StateFile(file);
    }

    /** The persisted jobs; none when the file is missing or unreadable. */
    public List<Record> load() {
        List<Record> out = new ArrayList<>();
        byte[] kept = mFile.read();
        if (kept == null) {
            return out;
        }
        try (DataInputStream in = new DataInputStream(new ByteArrayInputStream(kept))) {
            if (in.readInt() != MAGIC || in.readInt() != VERSION) {
                return out;
            }
            int n = in.readInt();
            for (int i = 0; i < n; i++) {
                String pkg = in.readUTF();
                int uid = in.readInt();
                String ns = in.readBoolean() ? in.readUTF() : null;
                long earliest = in.readLong();
                long deadline = in.readLong();
                int failures = in.readInt();
                int len = in.readInt();
                if (len < 0 || len > (1 << 20)) {
                    return new ArrayList<>();
                }
                byte[] info = new byte[len];
                in.readFully(info);
                out.add(new Record(pkg, uid, ns, earliest, deadline, failures, info));
            }
        } catch (EOFException e) {
            // A cut file: none of it is trusted.
            return new ArrayList<>();
        } catch (IOException e) {
            return new ArrayList<>();
        }
        return out;
    }

    /** Writes {@code records} (all persisted jobs) in place of the file's. */
    public void save(List<Record> records) {
        mFile.write(() -> bytes(records));
    }

    private static byte[] bytes(List<Record> records) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (DataOutputStream out = new DataOutputStream(bytes)) {
            out.writeInt(MAGIC);
            out.writeInt(VERSION);
            out.writeInt(records.size());
            for (Record r : records) {
                out.writeUTF(r.packageName);
                out.writeInt(r.uid);
                out.writeBoolean(r.namespace != null);
                if (r.namespace != null) {
                    out.writeUTF(r.namespace);
                }
                out.writeLong(r.earliestWallMs);
                out.writeLong(r.deadlineWallMs);
                out.writeInt(r.failures);
                out.writeInt(r.info.length);
                out.write(r.info);
            }
        }
        return bytes.toByteArray();
    }

    /** Converts an elapsed-realtime instant to wall-clock time (MAX_VALUE stays). */
    public static long toWall(long elapsed, long nowElapsed, long nowWall) {
        return elapsed == Long.MAX_VALUE ? Long.MAX_VALUE : nowWall + (elapsed - nowElapsed);
    }

    /** Converts a wall-clock instant to elapsed realtime (MAX_VALUE stays). */
    public static long toElapsed(long wall, long nowElapsed, long nowWall) {
        return wall == Long.MAX_VALUE ? Long.MAX_VALUE : nowElapsed + (wall - nowWall);
    }
}
