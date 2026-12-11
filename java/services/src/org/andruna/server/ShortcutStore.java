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

/**
 * Apps' dynamic shortcuts kept across system server starts in the system
 * server's data, as Android's ShortcutService keeps them per user: for
 * each package its uid and its shortcuts in order, each as the parcel of a
 * ShortcutInfo (opaque here). The file is a {@link StateFile}. Plain Java, so the host tests run it.
 */
public final class ShortcutStore {
    static final int VERSION = 1;
    private static final int MAGIC = 0x53484354; // "SHCT"
    /** Android's limit per activity; a file with more is not trusted. */
    private static final int MAX_PER_PACKAGE = 64;
    private static final int MAX_BYTES = 1 << 20;

    /** One package's shortcuts. */
    public static final class Entry {
        public final int uid;
        public final List<byte[]> shortcuts;

        public Entry(int uid, List<byte[]> shortcuts) {
            this.uid = uid;
            this.shortcuts = shortcuts;
        }
    }

    private final StateFile mFile;

    /** The store in {@code file}; null keeps nothing. */
    public ShortcutStore(File file) {
        mFile = new StateFile(file);
    }

    /** The kept shortcuts by package; none when the file is missing or unreadable. */
    public Map<String, Entry> load() {
        Map<String, Entry> out = new LinkedHashMap<>();
        byte[] kept = mFile.read();
        if (kept == null) {
            return out;
        }
        try (DataInputStream in = new DataInputStream(new ByteArrayInputStream(kept))) {
            if (in.readInt() != MAGIC || in.readInt() != VERSION) {
                return out;
            }
            int packages = in.readInt();
            for (int p = 0; p < packages; p++) {
                String pkg = in.readUTF();
                int uid = in.readInt();
                int n = in.readInt();
                if (n < 0 || n > MAX_PER_PACKAGE) {
                    return new LinkedHashMap<>();
                }
                List<byte[]> list = new ArrayList<>();
                for (int i = 0; i < n; i++) {
                    int len = in.readInt();
                    if (len < 0 || len > MAX_BYTES) {
                        return new LinkedHashMap<>();
                    }
                    byte[] b = new byte[len];
                    in.readFully(b);
                    list.add(b);
                }
                out.put(pkg, new Entry(uid, list));
            }
        } catch (IOException e) {
            // A cut or unreadable file: none of it is trusted.
            return new LinkedHashMap<>();
        }
        return out;
    }

    /** Writes {@code entries} (every package's shortcuts) in place of the file's. */
    public void save(Map<String, Entry> entries) {
        mFile.write(() -> bytes(entries));
    }

    private static byte[] bytes(Map<String, Entry> entries) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (DataOutputStream out = new DataOutputStream(bytes)) {
            out.writeInt(MAGIC);
            out.writeInt(VERSION);
            int packages = 0;
            for (Entry e : entries.values()) {
                if (!e.shortcuts.isEmpty()) {
                    packages++;
                }
            }
            out.writeInt(packages);
            for (Map.Entry<String, Entry> e : entries.entrySet()) {
                List<byte[]> list = e.getValue().shortcuts;
                if (list.isEmpty()) {
                    continue;
                }
                out.writeUTF(e.getKey());
                out.writeInt(e.getValue().uid);
                out.writeInt(list.size());
                for (byte[] b : list) {
                    out.writeInt(b.length);
                    out.write(b);
                }
            }
        }
        return bytes.toByteArray();
    }
}
