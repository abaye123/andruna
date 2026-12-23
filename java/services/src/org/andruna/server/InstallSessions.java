package org.andruna.server;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collection;
import java.util.HashSet;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.TreeSet;
import java.util.function.LongSupplier;
import java.util.zip.CRC32;

/**
 * The install sessions of all apps (ADR 0211): who owns each, what it
 * asks for, which are children of which, and how far each came. An app
 * acts on its own sessions only, and a committed one ends once.
 *
 * <p>They are kept in a {@link StateFile} across starts of the system
 * server, as Android keeps install_sessions.xml; their files are sysd's.
 * Each record has a checksum: a damaged one is told and left out with the
 * sessions it was one install with, and the others stay. A session older
 * than {@link #MAX_AGE_MS} is dropped at the start, with its children.
 *
 * <p>Plain Java, so the host tests run it.
 */
final class InstallSessions {
    /** PackageInstaller.SessionInfo.INVALID_ID. */
    static final int INVALID_ID = -1;
    /** Most open sessions of one app (sysd checks the same). */
    static final int MAX_SESSIONS = 8;
    /** Android's PackageInstallerService.MAX_AGE_MILLIS. */
    static final long MAX_AGE_MS = 3L * 24 * 60 * 60 * 1000;

    /** The file format's version. */
    static final int VERSION = 1;
    private static final int MAGIC = 0x494e5354; // "INST"
    /** Most splits a session removes: as many as it can have files (sysd). */
    static final int MAX_REMOVED = 64;

    /** What the app asked for (PackageInstaller.SessionParams), as far as it is used. */
    static final class Params {
        int mode;
        int installFlags;
        int installLocation;
        int installReason;
        int installScenario;
        long sizeBytes;
        String appPackageName;
        String appLabel;
        /** A PNG, or null. */
        byte[] appIcon;
        String originatingUri;
        int originatingUid;
        String referrerUri;
        boolean multiPackage;
        int packageSource;
        int requireUserAction;
        boolean enabledSettingPersistent;
    }

    /** One session. Its fields change under the lock of the {@link InstallSessions}. */
    static final class Entry {
        final int id;
        final String packageName;
        final int uid;
        final Params params;
        final long created;
        long updated;
        /** The files written, and the installed splits to leave out. */
        final Set<String> names = new LinkedHashSet<>();
        final Set<String> removed = new LinkedHashSet<>();
        int parent = INVALID_ID;
        final Set<Integer> children = new TreeSet<>();
        boolean sealed;
        boolean committed;
        /** It ended: installed, failed or abandoned. */
        boolean finished;

        // Not kept.
        float progress;
        /** Who gets the status; null after a restart, until it is committed again. */
        Object receiver;
        /** The user is asked, or the install runs. */
        boolean asking;

        Entry(int id, String packageName, int uid, Params params, long created) {
            this.id = id;
            this.packageName = packageName;
            this.uid = uid;
            this.params = params;
            this.created = created;
            this.updated = created;
        }
    }

    private final StateFile mFile;
    private final LongSupplier mClock;
    private final Map<Integer, Entry> mEntries = new TreeMap<>();

    /** The sessions kept in {@code file}; null keeps nothing. */
    InstallSessions(File file, LongSupplier clock) {
        this(new StateFile(file), clock);
    }

    InstallSessions(StateFile file, LongSupplier clock) {
        mFile = file;
        mClock = clock;
    }

    // --- one session ---------------------------------------------------------

    synchronized Entry create(int id, String packageName, int uid, Params params) {
        if (mEntries.containsKey(id)) {
            throw new IllegalStateException("session " + id + " exists");
        }
        int open = 0;
        for (Entry e : mEntries.values()) {
            if (e.uid == uid) {
                open++;
            }
        }
        if (open >= MAX_SESSIONS) {
            throw new IllegalStateException("Too many active sessions for UID " + uid);
        }
        Entry e = new Entry(id, packageName, uid, params, mClock.getAsLong());
        mEntries.put(id, e);
        save();
        return e;
    }

    synchronized boolean exists(int id) {
        return mEntries.containsKey(id);
    }

    /** Session {@code id}, or null. */
    synchronized Entry get(int id) {
        return mEntries.get(id);
    }

    /** All sessions, by id. */
    synchronized List<Entry> all() {
        return new ArrayList<>(mEntries.values());
    }

    private static void checkNotChild(Entry e, String what) {
        if (e.parent != INVALID_ID) {
            throw new IllegalStateException(what + " can't be called on a child session, id="
                    + e.id + " parentId=" + e.parent);
        }
    }

    /** {@code e} can still change; {@code what} is what the app calls. */
    synchronized void checkOpen(Entry e, String what) {
        if (e.finished) {
            throw new SecurityException(what + " not allowed after the session ended");
        }
        if (e.sealed || e.committed) {
            throw new SecurityException(what + " not allowed after sealing");
        }
    }

    private void changed(Entry e) {
        e.updated = mClock.getAsLong();
        save();
    }

    /** File {@code name} was staged. */
    synchronized void wrote(Entry e, String name) {
        if (e.names.add(name)) {
            changed(e);
        }
    }

    synchronized void removeSplit(Entry e, String split) {
        if (e.params.appPackageName == null || e.params.appPackageName.isEmpty()) {
            throw new IllegalStateException("Must specify package name to remove a split");
        }
        checkOpen(e, "removeSplit");
        if (split == null || split.isEmpty() || split.length() > 200
                || !split.matches("[A-Za-z0-9._-]+")) {
            throw new IllegalArgumentException("Invalid marker: " + split + ".removed");
        }
        if (!e.removed.contains(split) && e.removed.size() >= MAX_REMOVED) {
            throw new IllegalStateException("Too many splits to remove");
        }
        if (e.removed.add(split)) {
            changed(e);
        }
    }

    synchronized void setLabel(Entry e, String label) {
        e.params.appLabel = label;
        changed(e);
    }

    synchronized void setIcon(Entry e, byte[] png) {
        e.params.appIcon = png;
        changed(e);
    }

    // --- several apps --------------------------------------------------------

    synchronized void addChild(Entry parent, int childId) {
        if (!parent.params.multiPackage) {
            throw new IllegalStateException("Single-session " + parent.id + " can't have child.");
        }
        Entry child = mEntries.get(childId);
        // Another app's session is told as one that is not there.
        if (child == null || child.uid != parent.uid) {
            throw new IllegalStateException("Unable to add child session " + childId
                    + " as it does not exist.");
        }
        if (child.params.multiPackage) {
            throw new IllegalStateException("Multi-session " + childId + " can't be a child.");
        }
        if (child.parent != INVALID_ID && child.parent != parent.id
                || child.sealed || child.committed || child.finished) {
            throw new IllegalStateException("Unable to add child session " + childId
                    + " as it is in an invalid state.");
        }
        checkOpen(parent, "addChildSessionId");
        if (parent.children.add(childId)) {
            child.parent = parent.id;
            changed(parent);
        }
    }

    synchronized void removeChild(Entry parent, int childId) {
        checkOpen(parent, "removeChildSessionId");
        if (parent.children.remove(childId)) {
            Entry child = mEntries.get(childId);
            if (child != null) {
                child.parent = INVALID_ID;
            }
            changed(parent);
        }
    }

    /** The sessions whose files {@code e} installs: itself, or its children. */
    synchronized List<Entry> parts(Entry e) {
        if (!e.params.multiPackage) {
            return List.of(e);
        }
        List<Entry> out = new ArrayList<>();
        for (int id : e.children) {
            out.add(mEntries.get(id));
        }
        return out;
    }

    // --- the end of a session ------------------------------------------------

    synchronized void seal(Entry e) {
        checkNotChild(e, "seal");
        if (e.finished) {
            throw new SecurityException("seal not allowed after the session ended");
        }
        sealAll(e);
        changed(e);
    }

    private void sealAll(Entry e) {
        e.sealed = true;
        for (int id : e.children) {
            mEntries.get(id).sealed = true;
        }
    }

    /**
     * The app commits {@code e}: true when {@code receiver} is told of it
     * from now on. False for a second commit, which Android ignores. One of
     * an earlier run, whose receiver ended with the system server, can be
     * committed again.
     */
    synchronized boolean commit(Entry e, Object receiver) {
        checkNotChild(e, "commit");
        if (e.finished) {
            throw new SecurityException("commit not allowed after the session ended");
        }
        if (e.committed && e.receiver != null) {
            return false;
        }
        e.receiver = receiver;
        e.committed = true;
        sealAll(e);
        changed(e);
        return true;
    }

    /**
     * The app {@code uid} starts the confirmation of session {@code id}:
     * the session, once, or null when there is none to confirm.
     */
    synchronized Entry confirming(int id, int uid) {
        Entry e = mEntries.get(id);
        if (e == null || e.uid != uid || !e.committed || e.receiver == null || e.finished
                || e.asking || e.parent != INVALID_ID) {
            return null;
        }
        e.asking = true;
        return e;
    }

    /**
     * The app gives {@code e} up: it ends as {@link #end} says, or, while
     * the user is asked or the install runs, not now but with that answer.
     */
    synchronized List<Entry> abandon(Entry e) {
        checkNotChild(e, "abandon");
        return e.asking ? List.of() : end(e);
    }

    /**
     * {@code e} ended, and its children with it: they are forgotten.
     * Returns those that ended now, none when it had ended before.
     */
    synchronized List<Entry> end(Entry e) {
        List<Entry> out = new ArrayList<>();
        if (mEntries.remove(e.id) != null) {
            e.finished = true;
            out.add(e);
            for (int id : e.children) {
                Entry c = mEntries.remove(id);
                if (c != null) {
                    c.finished = true;
                    out.add(c);
                }
            }
            Entry parent = mEntries.get(e.parent);
            if (parent != null) {
                parent.children.remove(e.id);
            }
            save();
        }
        return out;
    }

    /** The app {@code packageName} is gone: so are its sessions, which are returned. */
    synchronized List<Entry> forget(String packageName) {
        List<Entry> out = new ArrayList<>();
        for (Entry e : all()) {
            if (e.packageName.equals(packageName)) {
                out.addAll(end(e));
            }
        }
        return out;
    }

    /**
     * Of the sessions {@code asked}, sysd still has the app and the files
     * of {@code live} only: the others are dropped and returned, each with
     * the sessions it was one install with.
     */
    synchronized List<Entry> retain(Collection<Entry> asked, Set<Integer> live) {
        List<Entry> out = new ArrayList<>();
        for (Entry e : asked) {
            if (!live.contains(e.id) && mEntries.get(e.id) == e) {
                Entry parent = mEntries.get(e.parent);
                out.addAll(end(parent != null ? parent : e));
            }
        }
        return out;
    }

    // --- across starts ---------------------------------------------------------

    private void save() {
        mFile.write(this::encode);
    }

    /** Waits until the sessions are on disk (tests). */
    void sync() throws IOException {
        mFile.sync();
    }

    private byte[] encode() throws IOException {
        List<byte[]> records = new ArrayList<>();
        synchronized (this) {
            for (Entry e : mEntries.values()) {
                records.add(encode(e));
            }
        }
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        DataOutputStream out = new DataOutputStream(bytes);
        out.writeInt(MAGIC);
        out.writeInt(VERSION);
        out.writeInt(records.size());
        for (byte[] r : records) {
            out.writeInt(r.length);
            out.writeInt(checksum(r));
            out.write(r);
        }
        return bytes.toByteArray();
    }

    private static int checksum(byte[] b) {
        CRC32 c = new CRC32();
        c.update(b);
        return (int) c.getValue();
    }

    private static byte[] encode(Entry e) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        DataOutputStream out = new DataOutputStream(bytes);
        out.writeInt(e.id);
        str(out, e.packageName);
        out.writeInt(e.uid);
        out.writeLong(e.created);
        out.writeLong(e.updated);
        out.writeInt(e.parent);
        out.writeInt(e.children.size());
        for (int c : e.children) {
            out.writeInt(c);
        }
        out.writeBoolean(e.sealed);
        out.writeBoolean(e.committed);
        strs(out, e.names);
        strs(out, e.removed);
        Params p = e.params;
        out.writeInt(p.mode);
        out.writeInt(p.installFlags);
        out.writeInt(p.installLocation);
        out.writeInt(p.installReason);
        out.writeInt(p.installScenario);
        out.writeLong(p.sizeBytes);
        str(out, p.appPackageName);
        str(out, p.appLabel);
        blob(out, p.appIcon);
        str(out, p.originatingUri);
        out.writeInt(p.originatingUid);
        str(out, p.referrerUri);
        out.writeBoolean(p.multiPackage);
        out.writeInt(p.packageSource);
        out.writeInt(p.requireUserAction);
        out.writeBoolean(p.enabledSettingPersistent);
        return bytes.toByteArray();
    }

    private static Entry decode(byte[] record) throws IOException {
        DataInputStream in = new DataInputStream(new ByteArrayInputStream(record));
        int id = in.readInt();
        String packageName = str(in);
        int uid = in.readInt();
        long created = in.readLong();
        Params p = new Params();
        Entry e = new Entry(id, packageName, uid, p, created);
        e.updated = in.readLong();
        e.parent = in.readInt();
        for (int n = count(in, 4); n > 0; n--) {
            e.children.add(in.readInt());
        }
        e.sealed = in.readBoolean();
        e.committed = in.readBoolean();
        strs(in, e.names);
        strs(in, e.removed);
        p.mode = in.readInt();
        p.installFlags = in.readInt();
        p.installLocation = in.readInt();
        p.installReason = in.readInt();
        p.installScenario = in.readInt();
        p.sizeBytes = in.readLong();
        p.appPackageName = str(in);
        p.appLabel = str(in);
        p.appIcon = blob(in);
        p.originatingUri = str(in);
        p.originatingUid = in.readInt();
        p.referrerUri = str(in);
        p.multiPackage = in.readBoolean();
        p.packageSource = in.readInt();
        p.requireUserAction = in.readInt();
        p.enabledSettingPersistent = in.readBoolean();
        if (id <= 0 || packageName == null || in.available() != 0) {
            throw new IOException("not a session");
        }
        return e;
    }

    private static void blob(DataOutputStream out, byte[] b) throws IOException {
        out.writeInt(b != null ? b.length : -1);
        if (b != null) {
            out.write(b);
        }
    }

    private static byte[] blob(DataInputStream in) throws IOException {
        int n = in.readInt();
        if (n == -1) {
            return null;
        }
        if (n < 0 || n > in.available()) {
            throw new IOException("a length of " + n);
        }
        return in.readNBytes(n);
    }

    private static void str(DataOutputStream out, String s) throws IOException {
        blob(out, s != null ? s.getBytes(StandardCharsets.UTF_8) : null);
    }

    private static String str(DataInputStream in) throws IOException {
        byte[] b = blob(in);
        return b != null ? new String(b, StandardCharsets.UTF_8) : null;
    }

    private static int count(DataInputStream in, int min) throws IOException {
        int n = in.readInt();
        if (n < 0 || n > in.available() / min) {
            throw new IOException("a count of " + n);
        }
        return n;
    }

    private static void strs(DataOutputStream out, Set<String> all) throws IOException {
        out.writeInt(all.size());
        for (String s : all) {
            str(out, s);
        }
    }

    private static void strs(DataInputStream in, Set<String> to) throws IOException {
        for (int n = count(in, 4); n > 0; n--) {
            to.add(str(in));
        }
    }

    /**
     * Takes the sessions kept by the last system server; returns what was
     * left out and why, a line each, for the log. Fails when there is a
     * file that cannot be read now: then nothing is known, and no session
     * may be made, which would write over it.
     */
    synchronized List<String> load() throws IOException {
        List<String> told = new ArrayList<>();
        byte[] kept = mFile.readOrFail();
        if (kept == null) {
            return told;
        }
        Map<Integer, Entry> read = new TreeMap<>();
        try (DataInputStream in = new DataInputStream(new ByteArrayInputStream(kept))) {
            if (in.readInt() != MAGIC) {
                throw new IOException("not a file of sessions");
            }
            int version = in.readInt();
            if (version != VERSION) {
                throw new IOException("format version " + version);
            }
            int n = in.readInt();
            for (int i = 0; i < n; i++) {
                int length = in.readInt();
                int sum = in.readInt();
                if (length < 0 || length > in.available()) {
                    throw new IOException("cut at session " + (i + 1) + " of " + n);
                }
                byte[] record = in.readNBytes(length);
                try {
                    if (checksum(record) != sum) {
                        throw new IOException("wrong checksum");
                    }
                    Entry e = decode(record);
                    if (read.putIfAbsent(e.id, e) != null) {
                        throw new IOException("session " + e.id + " again");
                    }
                } catch (IOException e) {
                    told.add("session " + (i + 1) + " of " + n + " is damaged: "
                            + e.getMessage());
                }
            }
        } catch (IOException e) {
            told.add("the kept sessions are damaged: " + e.getMessage());
        }
        long now = mClock.getAsLong();
        Set<Integer> gone = new HashSet<>();
        for (Entry e : read.values()) {
            Entry parent = read.get(e.parent);
            boolean whole = e.parent == INVALID_ID
                    || parent != null && parent.children.contains(e.id);
            for (int c : e.children) {
                Entry child = read.get(c);
                whole &= child != null && child.parent == e.id && child.children.isEmpty();
            }
            if (!whole) {
                // Fewer apps than asked for would be installed.
                told.add("session " + e.id + " of " + e.packageName
                        + " is dropped: a session of the same install is lost");
            } else if (e.parent == INVALID_ID && now - e.created >= MAX_AGE_MS) {
                told.add("session " + e.id + " of " + e.packageName + " expired");
            } else {
                continue;
            }
            gone.add(e.id);
            gone.addAll(e.children);
        }
        read.keySet().removeAll(gone);
        // A child whose parent went for another child's sake.
        read.values().removeIf(e -> e.parent != INVALID_ID && !read.containsKey(e.parent));
        for (Entry e : read.values()) {
            mEntries.putIfAbsent(e.id, e);
        }
        if (!told.isEmpty()) {
            save();
        }
        return told;
    }
}
