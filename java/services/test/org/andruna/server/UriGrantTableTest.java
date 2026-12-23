package org.andruna.server;

import java.io.File;
import java.util.Arrays;
import java.util.List;

/**
 * Host test of UriGrantTable: how long grants of content addresses last,
 * what they cover and who takes them back. The argument is a directory for
 * its file.
 */
public final class UriGrantTableTest {
    private static final int READ = UriGrantTable.READ;
    private static final int WRITE = UriGrantTable.WRITE;
    private static final int PERSISTABLE = UriGrantTable.PERSISTABLE;
    private static final int PREFIX = UriGrantTable.PREFIX;
    private static final String SRC = "org.example.owner";
    private static final String DST = "org.example.client";
    private static final int SRC_UID = 10001;
    private static final int DST_UID = 10002;

    private static int sChecks;

    private static void check(boolean ok, String what) {
        sChecks++;
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    private static UriGrantTable.Address at(String authority, String... path) {
        return new UriGrantTable.Address("content://" + authority + "/" + String.join("/", path),
                authority, Arrays.asList(path));
    }

    /** What a system server finds that starts now. */
    private static UriGrantTable read(File file) {
        check(StateWriter.SYSTEM.flushFiles(30_000), "written");
        return new UriGrantTable(file);
    }

    private static final UriGrantTable.Address PHOTO = at("owner.files", "photos", "a b.jpg");
    private static final UriGrantTable.Address PHOTOS = at("owner.files", "photos");

    private static void grant(UriGrantTable t, UriGrantTable.Address a, int flags, Object owner,
            int pid) {
        t.grant(SRC, SRC_UID, SRC, DST, DST_UID, a, flags, owner, pid);
    }

    private static boolean has(UriGrantTable t, UriGrantTable.Address a, int mode) {
        return t.find(DST_UID, a, mode) != null;
    }

    private static void owners() {
        UriGrantTable t = new UriGrantTable(null);
        Object first = new Object();
        Object second = new Object();
        grant(t, PHOTO, READ, first, 7);
        check(has(t, PHOTO, READ), "the receiving activity reads");
        check(!has(t, PHOTO, WRITE) && !has(t, PHOTO, READ | WRITE), "it does not write");
        check(!has(t, at("owner.files", "photos", "b.jpg"), READ), "only that address");
        check(t.find(10003, PHOTO, READ) == null, "only that app");
        check(t.holdsAny(DST_UID, List.of("owner.files")), "it may open the provider");
        check(!t.holdsAny(DST_UID, List.of("other")), "not another one");
        // It passes the address on to its next activity and finishes.
        t.grant(SRC, DST_UID, DST, DST, DST_UID, PHOTO, READ, second, 7);
        t.end(first);
        check(has(t, PHOTO, READ), "the second activity keeps it");
        check(t.find(DST_UID, PHOTO, READ).granterUid == SRC_UID, "still by the owner's access");
        t.end(first);
        t.end(second);
        check(!has(t, PHOTO, READ) && t.size() == 0, "gone with the last one");
        // With the process.
        grant(t, PHOTO, READ | WRITE, first, 7);
        grant(t, PHOTOS, READ, second, 8);
        t.processDied(7);
        check(!has(t, PHOTO, READ) && has(t, PHOTOS, READ), "the process's only");
        // A grant without an owner outlives both.
        grant(t, PHOTO, READ, null, 0);
        grant(t, PHOTO, WRITE, first, 9);
        t.processDied(9);
        check(has(t, PHOTO, READ) && !has(t, PHOTO, WRITE), "grantUriPermission stays");
    }

    /** An owner lets go of one address (a drop's permissions) and keeps the others. */
    private static void oneAddressOfAnOwner() {
        UriGrantTable t = new UriGrantTable(null);
        Object activity = new Object();
        UriGrantTable.Address a = new UriGrantTable.Address("content://d/1", "d", List.of("1"));
        UriGrantTable.Address b = new UriGrantTable.Address("content://d/2", "d", List.of("2"));
        for (UriGrantTable.Address x : List.of(a, b)) {
            t.grant("s", 1000, "android", "com.example.b", 10002, x, UriGrantTable.READ,
                    activity, 7);
        }
        t.end(activity, a);
        check(t.find(10002, a, UriGrantTable.READ) == null, "the released address is gone");
        check(t.find(10002, b, UriGrantTable.READ) != null, "the other address stays");
        check(t.find(10002, b, UriGrantTable.WRITE) == null, "it is not writable");
        t.end(activity, a);
        t.end(activity);
        check(t.find(10002, b, UriGrantTable.READ) == null, "it ends with its owner");
    }

    private static void prefixes() {
        UriGrantTable t = new UriGrantTable(null);
        grant(t, PHOTOS, READ | PREFIX, null, 0);
        check(has(t, PHOTOS, READ) && has(t, PHOTO, READ), "it and what is below");
        check(!has(t, at("owner.files", "photos2"), READ), "whole segments");
        check(!has(t, at("owner.files"), READ), "not above");
        check(!has(t, at("other.files", "photos", "x"), READ), "not another provider");
        check(has(t, PHOTOS, READ | PREFIX), "the prefix can be given on");
        check(!has(t, PHOTO, WRITE), "its mode only");
    }

    private static void revoking() {
        UriGrantTable t = new UriGrantTable(null);
        Object activity = new Object();
        grant(t, PHOTO, READ | WRITE, null, 0);
        t.revoke(null, SRC_UID, PHOTO, WRITE, true);
        check(has(t, PHOTO, READ) && !has(t, PHOTO, WRITE), "one mode");
        t.revoke(null, SRC_UID, at("owner.files"), READ, true);
        check(!has(t, PHOTO, READ), "from above");
        // For one package: what an activity received stays, as on Android.
        grant(t, PHOTO, READ, null, 0);
        grant(t, PHOTO, READ, activity, 7);
        t.revoke(DST, SRC_UID, PHOTO, READ, true);
        check(has(t, PHOTO, READ), "the activity's");
        t.revoke("org.example.third", SRC_UID, PHOTO, READ, true);
        t.revoke(null, SRC_UID, PHOTO, READ, true);
        check(!has(t, PHOTO, READ), "everything");
        t.end(activity);
        // Somebody without the access revokes only its own.
        grant(t, PHOTO, READ, null, 0);
        t.revoke(null, 10003, PHOTO, READ, false);
        check(has(t, PHOTO, READ), "not a stranger");
        t.revoke(null, DST_UID, PHOTO, READ, false);
        check(!has(t, PHOTO, READ), "its own");
    }

    private static void persisted(File file) {
        UriGrantTable t = read(file);
        Object activity = new Object();
        grant(t, PHOTO, READ, activity, 7);
        check(!t.persist(DST_UID, PHOTO, READ, true, 1), "not offered as persistable");
        grant(t, PHOTO, READ | PERSISTABLE, activity, 7);
        check(!t.persist(DST_UID, PHOTO, READ | WRITE, true, 1), "only what was offered");
        check(has(t, PHOTO, READ | PERSISTABLE), "it can be given on as persistable");
        check(t.persist(DST_UID, PHOTO, READ, true, 5), "taken");
        grant(t, PHOTOS, READ | PREFIX | PERSISTABLE, null, 0);
        check(t.persist(DST_UID, PHOTOS, READ, true, 6), "a prefix is taken");
        t.processDied(7);
        check(has(t, PHOTO, READ), "outlives the activity");

        t = read(file);
        check(t.size() == 2 && has(t, PHOTO, READ), "outlives the system server");
        check(has(t, at("owner.files", "photos", "new.jpg"), READ), "the prefix too");
        List<UriGrantTable.Grant> in = t.persisted(DST, true);
        check(in.size() == 2 && t.persisted(SRC, false).size() == 2
                && t.persisted(SRC, true).isEmpty(), "listed for both sides");
        for (UriGrantTable.Grant g : in) {
            check(g.persisted() == READ && g.persistedMs() == (g.prefix ? 6 : 5), "as taken");
        }
        check(t.persist(DST_UID, PHOTO, READ, false, 0), "released");
        check(!t.persist(DST_UID, PHOTO, READ, true, 0), "and gone with it");
        t.revoke(null, SRC_UID, PHOTOS, READ, true);
        check(read(file).size() == 0, "revoking reaches the file");

        for (int i = 0; i < UriGrantTable.MAX_PERSISTED + 2; i++) {
            UriGrantTable.Address a = at("owner.files", "many", "" + i);
            grant(t, a, READ | PERSISTABLE, activity, 7);
            check(t.persist(DST_UID, a, READ, true, i), "taken " + i);
        }
        t.end(activity);
        check(t.size() == UriGrantTable.MAX_PERSISTED, "the limit");
        check(!has(t, at("owner.files", "many", "1"), READ), "the oldest go");
        check(has(t, at("owner.files", "many", "2"), READ), "the others stay");
    }

    private static void packages(File file) {
        UriGrantTable t = read(file);
        check(t.size() == UriGrantTable.MAX_PERSISTED, "kept");
        check(t.forget("org.example.third") == 0, "nothing of it");
        check(t.forget(DST) == UriGrantTable.MAX_PERSISTED, "the receiver is removed");
        grant(t, PHOTO, READ, new Object(), 7);
        check(t.forget(SRC) == 1 && t.size() == 0, "the provider is removed");
        check(read(file).size() == 0, "also in the file");
    }

    public static void main(String[] args) {
        File dir = new File(args[0]);
        dir.mkdirs();
        File file = new File(dir, "uri-grants.txt");
        owners();
        oneAddressOfAnOwner();
        prefixes();
        revoking();
        persisted(file);
        packages(file);
        System.out.println("UriGrantTableTest: " + sChecks + " checks passed");
    }
}
