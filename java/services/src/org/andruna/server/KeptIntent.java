package org.andruna.server;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;

/**
 * What a pending intent sends, as a file keeps it across system server
 * starts ({@link AlarmStore}, {@link NotificationStore}): its creator (an
 * app may use another app's), type, request code, flags and intents, these
 * as parcel bytes (opaque here). {@link IntentSenders#keep} and
 * {@link IntentSenders#restore} convert it. Plain Java, so the host tests
 * run it.
 */
final class KeptIntent {
    /** More than an intent can have crossed Binder with. */
    static final int MAX_BYTES = 1 << 20;

    final String packageName;
    final int uid;
    final int type;
    final int requestCode;
    final int flags;
    final byte[] intents;
    /** The {@link IntentSenders.Sender} made of it in this run; not kept. */
    Object sender;

    KeptIntent(String packageName, int uid, int type, int requestCode, int flags,
            byte[] intents) {
        this.packageName = packageName;
        this.uid = uid;
        this.type = type;
        this.requestCode = requestCode;
        this.flags = flags;
        this.intents = intents;
    }

    /** Whether it can be kept: a larger one would cost all the others. */
    boolean fits() {
        return intents.length <= MAX_BYTES;
    }

    static KeptIntent read(DataInputStream in) throws IOException {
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
        return new KeptIntent(packageName, uid, type, code, flags, b);
    }

    void write(DataOutputStream out) throws IOException {
        out.writeUTF(packageName);
        out.writeInt(uid);
        out.writeInt(type);
        out.writeInt(requestCode);
        out.writeInt(flags);
        out.writeInt(intents.length);
        out.write(intents);
    }
}
