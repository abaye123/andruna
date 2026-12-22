package org.andruna.server;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;

/**
 * The PendingIntent alarms, kept across system server starts in the system
 * server's data (ADR 0234): Andruna stops when no app needs it, which on a
 * phone is sleep, not a reboot, so the alarms stay. Each record holds the
 * alarm with its time on the wall clock and what its pending intent sends,
 * the intents as parcel bytes (opaque here). The file is a
 * {@link StateFile}. Plain Java, so the host tests run it.
 */
final class AlarmStore {
    /** The file format's version. */
    static final int VERSION = 1;
    private static final int MAGIC = 0x414c524d; // "ALRM"
    /** More than an intent can have crossed Binder with. */
    private static final int MAX_BYTES = 1 << 20;

    /**
     * A pending intent: its creator (an app may set an alarm with another
     * app's), type, request code, flags and intents.
     */
    static final class Sent {
        final String packageName;
        final int uid;
        final int type;
        final int requestCode;
        final int flags;
        final byte[] intents;

        Sent(String packageName, int uid, int type, int requestCode, int flags, byte[] intents) {
            this.packageName = packageName;
            this.uid = uid;
            this.type = type;
            this.requestCode = requestCode;
            this.flags = flags;
            this.intents = intents;
        }
    }

    /** One alarm. */
    static final class Record {
        final String packageName;
        final int uid;
        /** AlarmManager's type. */
        final int type;
        /** When it is due, wall-clock milliseconds, whatever its type. */
        final long wallMs;
        final long interval;
        /** {@link AlarmQueue.Start}'s ordinal. */
        final int start;
        final Sent operation;
        /** setAlarmClock's time, or -1 for another alarm. */
        final long clockMs;
        /** setAlarmClock's intent to show the alarm, or null. */
        final Sent show;

        Record(String packageName, int uid, int type, long wallMs, long interval, int start,
                Sent operation, long clockMs, Sent show) {
            this.packageName = packageName;
            this.uid = uid;
            this.type = type;
            this.wallMs = wallMs;
            this.interval = interval;
            this.start = start;
            this.operation = operation;
            this.clockMs = clockMs;
            this.show = show;
        }
    }

    private final StateFile mFile;

    /** The store in {@code file}; null keeps nothing. */
    AlarmStore(File file) {
        mFile = new StateFile(file);
    }

    AlarmStore(File file, StateWriter writer) {
        mFile = new StateFile(file, writer);
    }

    /** The kept alarms; none when the file is missing or cut. */
    List<Record> load() {
        byte[] kept = mFile.read();
        if (kept == null) {
            return new ArrayList<>();
        }
        List<Record> out = new ArrayList<>();
        try (DataInputStream in = new DataInputStream(new ByteArrayInputStream(kept))) {
            if (in.readInt() != MAGIC || in.readInt() != VERSION) {
                return out;
            }
            int n = in.readInt();
            for (int i = 0; i < n; i++) {
                out.add(new Record(in.readUTF(), in.readInt(), in.readInt(), in.readLong(),
                        in.readLong(), in.readInt(), sent(in), in.readLong(),
                        in.readBoolean() ? sent(in) : null));
            }
        } catch (IOException e) {
            // A cut file: none of it is trusted.
            System.err.println("cannot read the kept alarms: " + e);
            return new ArrayList<>();
        }
        return out;
    }

    /** What the file gets, asked for on the writer's thread. */
    interface Alarms {
        List<Record> get();
    }

    /** The alarms changed: the file gets what {@code alarms} gives then. */
    void save(Alarms alarms) {
        mFile.write(() -> bytes(alarms.get()));
    }

    private static Sent sent(DataInputStream in) throws IOException {
        String packageName = in.readUTF();
        int uid = in.readInt();
        int type = in.readInt();
        int code = in.readInt();
        int flags = in.readInt();
        int len = in.readInt();
        if (len < 0 || len > MAX_BYTES) {
            throw new IOException("an intent of " + len + " bytes");
        }
        byte[] b = new byte[len];
        in.readFully(b);
        return new Sent(packageName, uid, type, code, flags, b);
    }

    private static void write(DataOutputStream out, Sent s) throws IOException {
        out.writeUTF(s.packageName);
        out.writeInt(s.uid);
        out.writeInt(s.type);
        out.writeInt(s.requestCode);
        out.writeInt(s.flags);
        out.writeInt(s.intents.length);
        out.write(s.intents);
    }

    /** Whether {@code s} can be kept: a larger one would cost all the others. */
    static boolean fits(Sent s) {
        return s.intents.length <= MAX_BYTES;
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
                out.writeInt(r.type);
                out.writeLong(r.wallMs);
                out.writeLong(r.interval);
                out.writeInt(r.start);
                write(out, r.operation);
                out.writeLong(r.clockMs);
                out.writeBoolean(r.show != null);
                if (r.show != null) {
                    write(out, r.show);
                }
            }
        }
        return bytes.toByteArray();
    }
}
