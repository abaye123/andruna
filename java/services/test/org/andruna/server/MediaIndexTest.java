package org.andruna.server;

import java.io.File;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.StandardOpenOption;

/** {@link MediaIndex}: the items across runs. */
public final class MediaIndexTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    private static MediaIndex.Row add(MediaIndex x, String pkg, String name) {
        MediaIndex.Row r = x.create(10_001, pkg);
        r.relativePath = "DCIM/My Camera/";
        r.displayName = name;
        r.mimeType = "image/jpeg";
        r.mediaType = 1;
        r.dateAdded = 100;
        r.dateModified = 200;
        r.size = 5_000_000_000L;
        x.put(r);
        return r;
    }

    /** Has the file itself brought up to date: the test reads and changes it. */
    private static void written() {
        try {
            check(StateWriter.SYSTEM.flush(30_000)
                    && StateWriter.SYSTEM.settler().await(60_000), "written");
        } catch (InterruptedException e) {
            throw new AssertionError(e);
        }
    }

    private static MediaWire.Item file(String folder, String path, String owner, int uid,
            long size) {
        MediaWire.Item i = new MediaWire.Item();
        i.folder = folder;
        i.path = path;
        i.owner = owner;
        i.ownerUid = uid;
        i.kind = 1;
        i.mimeType = "image/jpeg";
        i.size = size;
        i.modifiedMs = 200_000;
        return i;
    }

    private static MediaWire.Response items(long upto, boolean reset, boolean more,
            MediaWire.Item... items) {
        MediaWire.Response r = new MediaWire.Response();
        r.kind = MediaWire.ITEMS;
        r.session = 9;
        r.upto = upto;
        r.reset = reset;
        r.more = more;
        r.items = java.util.List.of(items);
        r.removed = new java.util.ArrayList<>();
        return r;
    }

    private static MediaIndex.Row at(MediaIndex x, String folder, String path) {
        MediaIndex.Row found = null;
        for (MediaIndex.Row r : x.rows()) {
            if (r.folder.equals(folder) && r.path().equals(path)) {
                check(found == null, "one item for " + folder + "/" + path);
                found = r;
            }
        }
        return found;
    }

    /** sysd's index (ADR 0256): one item for each file, whoever told of it first. */
    private static void merges(File file) throws IOException {
        Files.deleteIfExists(file.toPath());
        MediaIndex x = new MediaIndex(file);
        MediaIndex.Row own = add(x, "a.b", "one.jpg");
        MediaIndex.Row pending = add(x, "a.b", "pending.jpg");
        pending.pending = true;
        pending.folder = "App";
        MediaIndex.Row priv = add(x, "a.b", "private.jpg");
        String dir = "DCIM/My Camera/";
        MediaWire.Item one = file("App", dir + "one.jpg", "a.b", 10_001, 5);
        MediaWire.Item two = file("App", dir + "two.jpg", "a.b", 10_001, 6);
        // Another app has a file at the same path.
        MediaWire.Item other = file("Other", dir + "one.jpg", "c.d", 10_002, 7);
        MediaWire.Item nobody = file("Mine", "Pictures/x.jpg", "", 0, 8);
        x.merge(items(2, true, true, one, two));
        check(x.session() == 9 && x.upto() == 2, "where the next part begins");
        x.merge(items(4, false, false, other, nobody));
        check(x.rows().size() == 6, "a file each: " + x.rows().size());
        check(at(x, "App", dir + "one.jpg") == own && own.size == 5, "the app's item stays");
        MediaIndex.Row theirs = at(x, "Other", dir + "one.jpg");
        check(theirs.uid == 10_002 && theirs.id != own.id, "the other app's is another");
        MediaIndex.Row free = at(x, "Mine", "Pictures/x.jpg");
        check(free.uid == -1 && free.packageName.isEmpty(), "nobody's");
        check(x.get(pending.id) != null && x.get(priv.id) != null, "not known to sysd yet");
        long two2 = at(x, "App", dir + "two.jpg").id;

        // The same again changes nothing.
        long generation = x.generation();
        x.merge(items(4, true, false, one, two, other, nobody));
        check(x.generation() == generation && x.rows().size() == 6, "nothing new");

        // One gone, one with another owner.
        MediaWire.Response r = items(6, false, false, file("Other", dir + "one.jpg", "", 0, 7));
        r.removed.add(new String[] {"App", dir + "two.jpg"});
        r.removed.add(new String[] {"App", "no/such.jpg"});
        x.merge(r);
        // The app may still know better: only its own, and to be looked at.
        check(x.get(two2).folder.isEmpty() && x.get(two2).dirty && theirs.uid == -1,
                "gone, and nobody's");

        // Across a run the ids stay, also of files that nobody owns.
        written();
        x = new MediaIndex(file);
        check(x.session() == 0 && x.upto() == 0, "a new run asks for everything");
        x.merge(items(5, true, false, one, file("Other", dir + "one.jpg", "", 0, 7), nobody));
        check(at(x, "Mine", "Pictures/x.jpg").id == free.id
                && at(x, "Other", dir + "one.jpg").id == theirs.id
                && at(x, "App", dir + "one.jpg").id == own.id, "the same ids");

        // The app goes: what is in the user's folders stays, without it.
        check(x.forget("a.b") == 3, "its private items go");
        check(x.get(own.id).uid == -1 && x.session() == 0, "its files stay");
        x.merge(items(1, true, false));
        check(x.rows().isEmpty(), "no files, no items");

        // An index that lost sight of an app's file, and finds it again: the
        // same item with what the app said of it.
        x.merge(items(2, true, false, one));
        MediaIndex.Row r1 = at(x, "App", dir + "one.jpg");
        r1.favorite = true;
        x.merge(items(3, true, false));
        check(x.get(r1.id) == r1 && r1.folder.isEmpty(), "kept");
        x.merge(items(4, true, false, one));
        check(at(x, "App", dir + "one.jpg") == r1 && r1.favorite && !r1.dirty, "found again");

        // The app writes; the index still tells the size from before.
        r1.written = true;
        r1.dirty = true;
        r1.size = 5_000_000;
        x.merge(items(5, false, false, file("App", dir + "one.jpg", "a.b", 10_001, 0)));
        check(r1.size == 5_000_000 && r1.dirty, "an old size is not taken");

        // Below .nomedia, and not any more.
        MediaWire.Item hidden = file("App", dir + "one.jpg", "a.b", 10_001, 1);
        hidden.kind = 0;
        x.merge(items(6, false, false, hidden));
        check(r1.mediaType == 0, "no media");
        x.merge(items(7, false, false, file("App", dir + "one.jpg", "a.b", 10_001, 1)));
        check(r1.mediaType == 1, "media again");

        // Deleted here before the index saw it: what it tells is checked.
        x.gone(r1);
        x.remove(r1.id);
        check(!x.change(r1) && x.get(r1.id) == null, "a removed item does not come back");
        x.merge(items(8, false, false, file("App", dir + "one.jpg", "a.b", 10_001, 2)));
        check(at(x, "App", dir + "one.jpg").dirty, "to be looked at");
    }

    /**
     * The files an app deletes by their paths leave no rows behind; what the
     * index only does not see stays.
     */
    private static void lost(File file) throws IOException {
        Files.deleteIfExists(file.toPath());
        MediaIndex x = new MediaIndex(file);
        int n = 1_000;
        MediaWire.Item[] files = new MediaWire.Item[n];
        for (int i = 0; i < n; i++) {
            files[i] = file("App", "DCIM/" + i + ".jpg", "a.b", 10_001, i);
        }
        x.merge(items(n, true, false, files));
        check(x.lost(5).isEmpty(), "nothing is lost");
        MediaIndex.Row pending = at(x, "App", "DCIM/7.jpg");
        pending.pending = true;
        MediaWire.Response gone = items(2 * n, false, false);
        for (MediaWire.Item i : files) {
            gone.removed.add(new String[] {i.folder, i.path});
        }
        x.merge(gone);
        check(x.rows().size() == n, "not before sysd was asked");
        // It is known across a run which ones are to be looked for.
        written();
        x = new MediaIndex(file);
        check(x.lost(n + 1).size() == n && x.lost(3).size() == 3, "still to be looked for");
        // One is there, for the next one sysd cannot say.
        MediaIndex.Row there = x.lost(1).get(0);
        x.looked(there, there.path(), true);
        MediaIndex.Row away = x.lost(1).get(0);
        x.looked(away, away.path(), null);
        x.looked(x.lost(1).get(0), "DCIM/before-it-was-renamed.jpg", false);
        check(x.lost(1).get(0) != away && x.lost(n).size() == n - 1
                && x.rows().size() == n, "behind the others");
        while (x.lost(1).get(0) != away) {
            for (MediaIndex.Row r : x.lost(100)) {
                if (r != away) {
                    x.looked(r, r.path(), false);
                }
            }
        }
        check(x.rows().size() == 3 && x.get(there.id) == there && x.get(away.id) == away
                && x.get(pending.id).pending, "gone but for these: " + x.rows().size());
        x.looked(there, there.path(), false);
        check(x.get(there.id) == there, "only a lost one");
        // Found again by the index: not looked for any more.
        x.merge(items(3 * n, false, false, files[1]));
        check(x.lost(1).isEmpty() && x.get(away.id) == away && away.folder.equals("App"), "found");

        // Without an answer they do not pile up without an end.
        x = new MediaIndex(null);
        int most = MediaIndex.MAX_LOST;
        for (int round = 0; round < 3; round++) {
            files = new MediaWire.Item[most / 2];
            for (int i = 0; i < files.length; i++) {
                files[i] = file("App", "DCIM/" + round + "-" + i + ".jpg", "a.b", 10_001, i);
            }
            x.merge(items(1, true, false, files));
            x.merge(items(2, true, false));
        }
        check(x.rows().size() == most && x.lost(1).get(0).displayName.equals("1-0.jpg"),
                "the oldest went: " + x.rows().size());
    }

    public static void main(String[] args) throws IOException {
        File dir = new File(args[0]);
        Files.createDirectories(dir.toPath());
        File file = new File(dir, "media-index.txt");
        Files.deleteIfExists(file.toPath());

        MediaIndex x = new MediaIndex(file);
        MediaIndex.Row one = add(x, "a.b", "תמונה = 1 %.jpg");
        MediaIndex.Row two = add(x, "a.b", "two.jpg");
        add(x, "c.d", "three.jpg");
        one.favorite = true;
        one.pending = true;
        one.extra.put("description", "a b\nc=d");
        one.extra.put("datetaken", 1234L);
        x.put(one);
        check(x.remove(two.id) && !x.remove(two.id), "removed once");
        long generation = x.generation();
        check(generation == 5, "a generation for each change");

        written();
        x = new MediaIndex(file);
        check(x.generation() == generation, "the generation goes on");
        check(x.rows().size() == 2 && x.get(two.id) == null, "a removed item stays removed");
        MediaIndex.Row r = x.get(one.id);
        check(r.path().equals("DCIM/My Camera/תמונה = 1 %.jpg"), r.path());
        check(r.uid == 10_001 && r.packageName.equals("a.b") && r.mediaType == 1
                && r.mimeType.equals("image/jpeg") && r.size == 5_000_000_000L
                && r.dateAdded == 100 && r.dateModified == 200, "its columns");
        check(r.favorite && r.pending && !r.trashed, "its flags");
        check("a b\nc=d".equals(r.extra.get("description"))
                && Long.valueOf(1234).equals(r.extra.get("datetaken")), "the app's columns");
        check(r.generationAdded == 1 && r.generationModified == 4, "its generations");
        check(r.dirty, "its file is looked at again");

        // An id is not given again, also after the last item is gone.
        MediaIndex.Row last = add(x, "a.b", "last.jpg");
        x.remove(last.id);
        check(x.forget("c.d") == 1 && x.forget("c.d") == 0, "a package is forgotten");
        written();
        byte[] kept = Files.readAllBytes(file.toPath());
        x = new MediaIndex(file);
        check(x.rows().size() == 1, "and stays forgotten");
        check(x.create(1, "a.b").id > last.id, "a new id");

        // The process ended before its last items were written: the next
        // one gives other ids.
        long lost = 0;
        for (int i = 0; i < 100; i++) {
            lost = add(x, "a.b", i + ".jpg").id;
        }
        written();
        Files.write(file.toPath(), kept);
        x = new MediaIndex(file);
        check(x.rows().size() == 1, "the items before");
        long next = x.create(1, "a.b").id;
        check(next == last.id + MediaIndex.SPARE + 1 || next > last.id, "ids go on");
        check(lost - last.id < 2 * MediaIndex.SPARE, "ids are not wasted");

        // A line that is no item does not spoil the others.
        Files.writeString(file.toPath(), "row 99 10001 a.b 1 0 1 2 3 4 5 DCIM%2F\n",
                StandardOpenOption.APPEND);
        x = new MediaIndex(file);
        check(x.rows().size() == 1 && x.get(99) == null, "a broken line is no item");
        merges(new File(dir, "media-merge.txt"));
        lost(new File(dir, "media-lost.txt"));
        System.out.println("MediaIndexTest: ok");
    }
}
