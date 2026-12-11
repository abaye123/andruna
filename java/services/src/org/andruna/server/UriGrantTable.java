package org.andruna.server;

import java.io.File;
import java.io.IOException;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.IdentityHashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * Who was granted which content address (ADR 0196), as Android's
 * UriGrantsManagerService keeps it: per receiving uid and address, the
 * modes given
 * <ul>
 * <li>to an owner (the activity or the service start that received the
 * intent): they end with it ({@link #end}, {@link #processDied});</li>
 * <li>without one (Context.grantUriPermission): they end when they are
 * revoked, or with either package;</li>
 * <li>as persistable, and of those the ones the receiver took: these are
 * written to a file and outlive the system server.</li>
 * </ul>
 * A prefix grant covers the addresses below it. Plain Java, so the host
 * tests run it; {@link UriGrants} decides what may be granted.
 */
final class UriGrantTable {
    /** The modes, with the values of Intent.FLAG_GRANT_*. */
    static final int READ = 0x1;
    static final int WRITE = 0x2;
    static final int PERSISTABLE = 0x40;
    static final int PREFIX = 0x80;
    private static final int MODES = READ | WRITE;

    /** A uid keeps this many persisted grants (Android's limit); the oldest go. */
    static final int MAX_PERSISTED = 512;

    /** A content address: its text, and what a prefix is compared by. */
    static final class Address {
        final String uri;
        final String authority;
        final List<String> path;

        Address(String uri, String authority, List<String> path) {
            this.uri = uri;
            this.authority = authority;
            this.path = List.copyOf(path);
        }

        /** Whether {@code prefix} is this address or above it (Uri.isPathPrefixMatch). */
        boolean isUnder(Address prefix) {
            return Objects.equals(authority, prefix.authority)
                    && path.size() >= prefix.path.size()
                    && path.subList(0, prefix.path.size()).equals(prefix.path);
        }
    }

    /** One address a uid was granted. */
    static final class Grant {
        /** The provider's package. */
        final String sourcePkg;
        final String targetPkg;
        final int targetUid;
        final Address address;
        final boolean prefix;
        /** The package that granted it last: access goes through its own. */
        String granterPkg;
        int granterUid;
        private final Map<Object, Integer> mOwners = new IdentityHashMap<>();
        private int mGlobal;
        private int mPersistable;
        private int mPersisted;
        private long mPersistedMs;

        Grant(String sourcePkg, String targetPkg, int targetUid, Address address,
                boolean prefix) {
            this.sourcePkg = sourcePkg;
            this.targetPkg = targetPkg;
            this.targetUid = targetUid;
            this.address = address;
            this.prefix = prefix;
        }

        private int owned() {
            int m = 0;
            for (int o : mOwners.values()) {
                m |= o;
            }
            return m;
        }

        int modes() {
            return owned() | mGlobal | mPersisted;
        }

        int persisted() {
            return mPersisted;
        }

        long persistedMs() {
            return mPersistedMs;
        }

        /**
         * Whether it gives {@code mode}. As UriPermission.getStrength: what
         * was offered as persistable counts while the grant exists.
         */
        private boolean gives(int mode) {
            int m = mode & MODES;
            if ((mode & PERSISTABLE) != 0) {
                return (mPersistable & m) == m;
            }
            return (modes() & m) == m;
        }

        private boolean empty() {
            return modes() == 0;
        }
    }

    /** An owner's process: its grants end with it at the latest. */
    private final Map<Object, Integer> mOwnerPids = new IdentityHashMap<>();
    private final Map<Integer, Map<String, Grant>> mGrants = new HashMap<>();
    private final File mFile;

    /** {@code file} keeps the persisted grants; null keeps none. */
    UriGrantTable(File file) {
        mFile = file;
        load();
    }

    private static String key(Address a, boolean prefix) {
        return (prefix ? "p " : "= ") + a.uri;
    }

    /**
     * Gives {@code targetPkg} ({@code targetUid}) the {@code flags} of an
     * intent or a grantUriPermission for {@code address} of
     * {@code sourcePkg}'s provider; until {@code owner} (in the process
     * {@code pid}) ends, or with no owner until revoked.
     */
    synchronized void grant(String sourcePkg, int granterUid, String granterPkg,
            String targetPkg, int targetUid, Address address, int flags, Object owner, int pid) {
        int modes = flags & MODES;
        if (modes == 0) {
            return;
        }
        boolean prefix = (flags & PREFIX) != 0;
        Map<String, Grant> of = mGrants.computeIfAbsent(targetUid, k -> new HashMap<>());
        Grant g = of.computeIfAbsent(key(address, prefix),
                k -> new Grant(sourcePkg, targetPkg, targetUid, address, prefix));
        if (granterUid != targetUid || g.granterPkg == null) {
            // An app that passes an address on to itself stays with the
            // access it was given.
            g.granterUid = granterUid;
            g.granterPkg = granterPkg;
        }
        if ((flags & PERSISTABLE) != 0) {
            g.mPersistable |= modes;
        }
        if (owner == null) {
            g.mGlobal |= modes;
        } else {
            g.mOwners.merge(owner, modes, (a, b) -> a | b);
            mOwnerPids.put(owner, pid);
        }
    }

    /** The activity or service start {@code owner} ended. */
    synchronized void end(Object owner) {
        if (mOwnerPids.remove(owner) == null) {
            return;
        }
        for (Map<String, Grant> of : mGrants.values()) {
            for (Grant g : of.values()) {
                g.mOwners.remove(owner);
            }
        }
        clean();
    }

    /** The process {@code pid} ended, and the owners in it. */
    synchronized void processDied(int pid) {
        List<Object> gone = new ArrayList<>();
        mOwnerPids.forEach((o, p) -> {
            if (p == pid) {
                gone.add(o);
            }
        });
        for (Object o : gone) {
            end(o);
        }
    }

    /** The grant that gives {@code uid} the {@code mode} of {@code address}, or null. */
    synchronized Grant find(int uid, Address address, int mode) {
        Map<String, Grant> of = mGrants.get(uid);
        if (of == null) {
            return null;
        }
        Grant exact = of.get(key(address, (mode & PREFIX) != 0));
        if (exact != null && exact.gives(mode)) {
            return exact;
        }
        for (Grant g : of.values()) {
            if (g.prefix && address.isUnder(g.address) && g.gives(mode)) {
                return g;
            }
        }
        return null;
    }

    /** Whether {@code uid} holds a grant of any of {@code authorities}. */
    synchronized boolean holdsAny(int uid, List<String> authorities) {
        Map<String, Grant> of = mGrants.get(uid);
        if (of == null) {
            return false;
        }
        for (Grant g : of.values()) {
            if (authorities.contains(g.address.authority)) {
                return true;
            }
        }
        return false;
    }

    /**
     * Takes back {@code flags} of {@code address} and what is below it. A
     * caller that {@code holds} the provider's access revokes everybody's
     * grants ({@code targetPkg} limits it to one package, and then spares
     * what an activity or service received); another caller revokes only
     * what it was granted itself without an owner. As
     * UriGrantsManagerService.revokeUriPermissionLocked.
     */
    synchronized void revoke(String targetPkg, int callerUid, Address address, int flags,
            boolean holds) {
        int modes = flags & MODES;
        boolean persistedChanged = false;
        for (Map.Entry<Integer, Map<String, Grant>> e : mGrants.entrySet()) {
            if (!holds && e.getKey() != callerUid) {
                continue;
            }
            for (Grant g : e.getValue().values()) {
                if ((targetPkg != null && !targetPkg.equals(g.targetPkg))
                        || !g.address.isUnder(address)) {
                    continue;
                }
                persistedChanged |= (g.mPersisted & modes) != 0;
                g.mGlobal &= ~modes;
                g.mPersistable &= ~modes;
                g.mPersisted &= ~modes;
                if (holds && targetPkg == null) {
                    g.mOwners.replaceAll((o, m) -> m & ~modes);
                    g.mOwners.values().removeIf(m -> m == 0);
                }
            }
        }
        clean();
        if (persistedChanged) {
            save();
        }
    }

    /**
     * {@code uid} takes ({@code take}) or releases the persistable modes
     * {@code flags} of {@code address}; false when it was offered none, as
     * an exact or a prefix grant.
     */
    synchronized boolean persist(int uid, Address address, int flags, boolean take, long nowMs) {
        int modes = flags & MODES;
        Map<String, Grant> of = mGrants.getOrDefault(uid, Map.of());
        boolean found = false;
        boolean changed = false;
        for (boolean prefix : new boolean[] {false, true}) {
            Grant g = of.get(key(address, prefix));
            if (g == null || (g.mPersistable & modes) != modes) {
                continue;
            }
            found = true;
            int before = g.mPersisted;
            g.mPersisted = take ? before | modes : before & ~modes;
            if (take) {
                g.mPersistedMs = nowMs;
            }
            changed |= g.mPersisted != before;
        }
        if (take && found) {
            trim(of);
        }
        if (changed) {
            clean();
            save();
        }
        return found;
    }

    private static void trim(Map<String, Grant> of) {
        List<Grant> p = new ArrayList<>();
        for (Grant g : of.values()) {
            if (g.mPersisted != 0) {
                p.add(g);
            }
        }
        p.sort((a, b) -> Long.compare(a.mPersistedMs, b.mPersistedMs));
        for (int i = 0; i < p.size() - MAX_PERSISTED; i++) {
            p.get(i).mPersisted = 0;
        }
    }

    /**
     * The persisted grants {@code pkg} was given ({@code incoming}) or that
     * others were given of its providers.
     */
    synchronized List<Grant> persisted(String pkg, boolean incoming) {
        List<Grant> out = new ArrayList<>();
        for (Map<String, Grant> of : mGrants.values()) {
            for (Grant g : of.values()) {
                if (g.mPersisted != 0 && pkg.equals(incoming ? g.targetPkg : g.sourcePkg)) {
                    out.add(g);
                }
            }
        }
        return out;
    }

    /** {@code pkg} is removed or reset: what it gave and was given goes. The number. */
    synchronized int forget(String pkg) {
        int n = 0;
        boolean persistedChanged = false;
        for (Map<String, Grant> of : mGrants.values()) {
            for (Iterator<Grant> it = of.values().iterator(); it.hasNext();) {
                Grant g = it.next();
                if (pkg.equals(g.sourcePkg) || pkg.equals(g.targetPkg)) {
                    persistedChanged |= g.mPersisted != 0;
                    it.remove();
                    n++;
                }
            }
        }
        clean();
        if (persistedChanged) {
            save();
        }
        return n;
    }

    /** The number of grants (tests). */
    synchronized int size() {
        int n = 0;
        for (Map<String, Grant> of : mGrants.values()) {
            n += of.size();
        }
        return n;
    }

    private void clean() {
        for (Map<String, Grant> of : mGrants.values()) {
            of.values().removeIf(Grant::empty);
        }
        mGrants.values().removeIf(Map::isEmpty);
    }

    // One line per persisted grant, its words percent-encoded:
    // <source> <target> <uid> <modes> <ms> <prefix> <uri> <authority> [segment...]

    private static String word(String s) {
        return URLEncoder.encode(s, StandardCharsets.UTF_8);
    }

    private static String unword(String s) {
        return URLDecoder.decode(s, StandardCharsets.UTF_8);
    }

    private void save() {
        if (mFile == null) {
            return;
        }
        StringBuilder b = new StringBuilder();
        for (Map<String, Grant> of : mGrants.values()) {
            for (Grant g : of.values()) {
                if (g.mPersisted == 0) {
                    continue;
                }
                b.append(word(g.sourcePkg)).append(' ').append(word(g.targetPkg)).append(' ')
                        .append(g.targetUid).append(' ').append(g.mPersisted).append(' ')
                        .append(g.mPersistedMs).append(' ').append(g.prefix).append(' ')
                        .append(word(g.address.uri)).append(' ')
                        .append(word(g.address.authority));
                for (String s : g.address.path) {
                    b.append(' ').append(word(s));
                }
                b.append('\n');
            }
        }
        File tmp = new File(mFile.getPath() + ".tmp");
        try {
            Files.write(tmp.toPath(), b.toString().getBytes(StandardCharsets.UTF_8));
            Files.move(tmp.toPath(), mFile.toPath(), StandardCopyOption.REPLACE_EXISTING);
        } catch (IOException e) {
            System.err.println("AndrunaUriGrants: " + mFile + " was not written: " + e);
        }
    }

    private void load() {
        if (mFile == null || !mFile.isFile()) {
            return;
        }
        List<String> lines;
        try {
            lines = Files.readAllLines(mFile.toPath(), StandardCharsets.UTF_8);
        } catch (IOException e) {
            System.err.println("AndrunaUriGrants: " + mFile + " was not read: " + e);
            return;
        }
        for (String line : lines) {
            String[] w = line.split(" ");
            try {
                int uid = Integer.parseInt(w[2]);
                int modes = Integer.parseInt(w[3]) & MODES;
                List<String> path = new ArrayList<>();
                for (int i = 8; i < w.length; i++) {
                    path.add(unword(w[i]));
                }
                Address a = new Address(unword(w[6]), unword(w[7]), path);
                Grant g = new Grant(unword(w[0]), unword(w[1]), uid, a,
                        Boolean.parseBoolean(w[5]));
                g.mPersistable = modes;
                g.mPersisted = modes;
                g.mPersistedMs = Long.parseLong(w[4]);
                if (modes != 0) {
                    mGrants.computeIfAbsent(uid, k -> new HashMap<>())
                            .put(key(a, g.prefix), g);
                }
            } catch (RuntimeException e) {
                System.err.println("AndrunaUriGrants: a damaged line is skipped");
            }
        }
    }
}
