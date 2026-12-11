package org.andruna.server;

import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * What the notification service keeps of each package across system server
 * starts, in the system server's data, as Android keeps
 * notification_policy.xml: its channels and groups with the user's choices
 * (each as the XML Android writes, opaque here), the package it lets post
 * for it, and which of its notifications Windows still shows. The file is
 * written whole to a temporary file and renamed. Plain Java, so the host
 * test runs it.
 */
final class NotificationStore {
    private static final int MAGIC = 0x4e4f5446; // "NOTF"
    static final int VERSION = 1;
    /** Larger counts and sizes are not trusted. */
    private static final int MAX_COUNT = 1 << 16;
    private static final int MAX_BYTES = 1 << 20;

    /** A notification Windows shows. */
    static final class Shown {
        final String tag;
        final int id;
        final String channel;
        /** It tells of something that goes on in the app's process. */
        final boolean ongoing;

        Shown(String tag, int id, String channel, boolean ongoing) {
            this.tag = tag;
            this.id = id;
            this.channel = channel;
            this.ongoing = ongoing;
        }
    }

    /** One package. */
    static final class App {
        /** The package that may post for it, or null. */
        String delegate;
        final List<byte[]> channels = new ArrayList<>();
        final List<byte[]> groups = new ArrayList<>();
        final List<Shown> shown = new ArrayList<>();

        boolean isEmpty() {
            return delegate == null && channels.isEmpty() && groups.isEmpty() && shown.isEmpty();
        }
    }

    private final File mFile;

    /** The store in {@code file}; null keeps nothing. */
    NotificationStore(File file) {
        mFile = file;
    }

    /** What was kept, by package; nothing when the file is missing or unreadable. */
    Map<String, App> load() {
        Map<String, App> out = new LinkedHashMap<>();
        if (mFile == null) {
            return out;
        }
        File file = mFile;
        if (!file.isFile()) {
            // save() ended between removing the old file and renaming the
            // new one (Windows-backed directories): the new one is whole,
            // since it was synced before.
            file = new File(mFile.getPath() + ".new");
            if (!file.isFile()) {
                return out;
            }
        }
        try (DataInputStream in = new DataInputStream(new FileInputStream(file))) {
            if (in.readInt() != MAGIC || in.readInt() != VERSION) {
                return out;
            }
            int packages = count(in);
            for (int i = 0; i < packages; i++) {
                String pkg = in.readUTF();
                App a = new App();
                a.delegate = string(in);
                blobs(in, a.channels);
                blobs(in, a.groups);
                int shown = count(in);
                for (int k = 0; k < shown; k++) {
                    a.shown.add(new Shown(string(in), in.readInt(), string(in), in.readBoolean()));
                }
                out.put(pkg, a);
            }
        } catch (IOException e) {
            // A cut file: none of it is trusted.
            return new LinkedHashMap<>();
        }
        return out;
    }

    private static int count(DataInputStream in) throws IOException {
        int n = in.readInt();
        if (n < 0 || n > MAX_COUNT) {
            throw new IOException("count " + n);
        }
        return n;
    }

    private static String string(DataInputStream in) throws IOException {
        return in.readBoolean() ? in.readUTF() : null;
    }

    private static void blobs(DataInputStream in, List<byte[]> out) throws IOException {
        int n = count(in);
        for (int i = 0; i < n; i++) {
            int len = in.readInt();
            if (len < 0 || len > MAX_BYTES) {
                throw new IOException("length " + len);
            }
            byte[] b = new byte[len];
            in.readFully(b);
            out.add(b);
        }
    }

    /** Writes {@code apps} in place of what was kept. */
    void save(Map<String, App> apps) throws IOException {
        if (mFile == null) {
            return;
        }
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (DataOutputStream out = new DataOutputStream(bytes)) {
            out.writeInt(MAGIC);
            out.writeInt(VERSION);
            out.writeInt((int) apps.values().stream().filter(a -> !a.isEmpty()).count());
            for (Map.Entry<String, App> e : apps.entrySet()) {
                App a = e.getValue();
                if (a.isEmpty()) {
                    continue;
                }
                out.writeUTF(e.getKey());
                write(out, a.delegate);
                write(out, a.channels);
                write(out, a.groups);
                out.writeInt(a.shown.size());
                for (Shown s : a.shown) {
                    write(out, s.tag);
                    out.writeInt(s.id);
                    write(out, s.channel);
                    out.writeBoolean(s.ongoing);
                }
            }
        }
        File dir = mFile.getParentFile();
        if (dir != null) {
            dir.mkdirs();
        }
        File tmp = new File(mFile.getPath() + ".new");
        try (FileOutputStream f = new FileOutputStream(tmp)) {
            f.write(bytes.toByteArray());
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

    private static void write(DataOutputStream out, String s) throws IOException {
        // writeUTF takes at most 65535 bytes; such a tag is an app's mistake
        // and its notification is only not remembered by its full name.
        out.writeBoolean(s != null);
        if (s != null) {
            out.writeUTF(s.length() <= 16384 ? s : s.substring(0, 16384));
        }
    }

    private static void write(DataOutputStream out, List<byte[]> blobs) throws IOException {
        out.writeInt(blobs.size());
        for (byte[] b : blobs) {
            out.writeInt(b.length);
            out.write(b);
        }
    }
}
