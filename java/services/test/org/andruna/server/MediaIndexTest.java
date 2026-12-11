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
        System.out.println("MediaIndexTest: ok");
    }
}
