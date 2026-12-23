package org.andruna.server;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.io.IOException;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Supplier;

/**
 * What the notification service keeps of each package across system server
 * starts, in the system server's data, as Android keeps
 * notification_policy.xml: its channels and groups with the user's choices
 * (each as the XML Android writes, opaque here), the package it lets post
 * for it, and which of its notifications Windows still shows, with what a
 * click on them sends. The file is a {@link StateFile}. Plain Java, so the host
 * test runs it.
 */
final class NotificationStore {
    private static final int MAGIC = 0x4e4f5446; // "NOTF"
    /** 2 added what a click and a press send; 1 is still read. */
    static final int VERSION = 2;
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
        /** A click takes it away. */
        boolean autoCancel;
        /** What a click sends, or null. */
        KeptIntent content;
        /** Its buttons. */
        final List<Press> presses = new ArrayList<>();

        Shown(String tag, int id, String channel, boolean ongoing) {
            this.tag = tag;
            this.id = id;
            this.channel = channel;
            this.ongoing = ongoing;
        }
    }

    /** A button Windows shows (ADR 0207). */
    static final class Press {
        final int index;
        /** The key it was shown with. */
        final int key;
        /** It is not sent while the session is locked. */
        final boolean unlocked;
        /** The key of the input a typed text goes to, or null without one. */
        final String input;
        final KeptIntent intent;

        Press(int index, int key, boolean unlocked, String input, KeptIntent intent) {
            this.index = index;
            this.key = key;
            this.unlocked = unlocked;
            this.input = input;
            this.intent = intent;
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

    private final StateFile mFile;

    /** The store in {@code file}; null keeps nothing. */
    NotificationStore(File file) {
        mFile = new StateFile(file);
    }

    /** What was kept, by package; nothing when the file is missing or unreadable. */
    Map<String, App> load() {
        Map<String, App> out = new LinkedHashMap<>();
        byte[] kept = mFile.read();
        if (kept == null) {
            return out;
        }
        try (DataInputStream in = new DataInputStream(new ByteArrayInputStream(kept))) {
            if (in.readInt() != MAGIC) {
                return out;
            }
            int version = in.readInt();
            if (version < 1 || version > VERSION) {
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
                    Shown s = new Shown(string(in), in.readInt(), string(in), in.readBoolean());
                    if (version >= 2) {
                        s.autoCancel = in.readBoolean();
                        s.content = in.readBoolean() ? KeptIntent.read(in) : null;
                        int presses = count(in);
                        for (int p = 0; p < presses; p++) {
                            s.presses.add(new Press(in.readInt(), in.readInt(), in.readBoolean(),
                                    string(in), KeptIntent.read(in)));
                        }
                    }
                    a.shown.add(s);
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

    /**
     * What the intents of one package's notifications may take together:
     * the whole file is written at every change.
     */
    static final int MAX_INTENTS = 256 << 10;

    /**
     * Leaves out the intents of the oldest of {@code shown} (they come
     * first) beyond {@link #MAX_INTENTS}: a click on those opens the app.
     */
    static void limit(List<Shown> shown) {
        long all = 0;
        for (int i = shown.size() - 1; i >= 0; i--) {
            Shown s = shown.get(i);
            long size = s.content != null ? s.content.intents.length : 0;
            for (Press p : s.presses) {
                size += p.intent.intents.length;
            }
            all += size;
            if (all > MAX_INTENTS) {
                s.content = null;
                s.presses.clear();
            }
        }
    }

    /** What {@code apps} answers when the file is written replaces what was kept. */
    void save(Supplier<Map<String, App>> apps) {
        mFile.write(() -> bytes(apps.get()));
    }

    private static byte[] bytes(Map<String, App> apps) throws IOException {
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
                    out.writeBoolean(s.autoCancel);
                    out.writeBoolean(s.content != null);
                    if (s.content != null) {
                        s.content.write(out);
                    }
                    out.writeInt(s.presses.size());
                    for (Press p : s.presses) {
                        out.writeInt(p.index);
                        out.writeInt(p.key);
                        out.writeBoolean(p.unlocked);
                        write(out, p.input);
                        p.intent.write(out);
                    }
                }
            }
        }
        return bytes.toByteArray();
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
