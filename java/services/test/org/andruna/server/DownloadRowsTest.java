package org.andruna.server;

import java.io.File;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Function;

/**
 * {@link DownloadRows} across runs and {@link DownloadQuery} with the
 * selections DownloadManager writes (ADR 0220). Run by {@code python
 * java/services/build.py --test}; its argument is a directory of the host
 * test output.
 */
public final class DownloadRowsTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    private static void written() {
        try {
            check(StateWriter.SYSTEM.flush(30_000)
                    && StateWriter.SYSTEM.settler().await(60_000), "written");
        } catch (InterruptedException e) {
            throw new AssertionError(e);
        }
    }

    private static List<Long> ids(List<DownloadRows.Row> rows, String selection, String[] args,
            String order) {
        DownloadQuery.Selection s = DownloadQuery.parse(selection, args);
        List<DownloadRows.Row> hit = new ArrayList<>();
        for (DownloadRows.Row r : rows) {
            if (s.matches(r::value)) {
                hit.add(r);
            }
        }
        java.util.Comparator<Function<String, Object>> c = DownloadQuery.order(order);
        hit.sort((a, b) -> c.compare(a::value, b::value));
        List<Long> out = new ArrayList<>();
        for (DownloadRows.Row r : hit) {
            out.add(r.id);
        }
        return out;
    }

    private static boolean refused(String selection) {
        try {
            DownloadQuery.parse(selection, new String[0]);
            return false;
        } catch (IllegalArgumentException e) {
            return true;
        }
    }

    public static void main(String[] args) {
        File dir = new File(args[0]);
        dir.mkdirs();
        File file = new File(dir, "downloads.txt");
        file.delete();

        DownloadRows x = new DownloadRows(file);
        DownloadRows.Row a = x.create(10_001, "com.example.store");
        a.uri = "https://example.org/a.apk";
        a.headers.add("Cookie: s=1");
        a.headers.add("X-א: b");
        a.destination = DownloadRows.DESTINATION_FILE_URI;
        a.hint = "file:///sdcard/Download/a.apk";
        a.title = "אפליקציה one";
        a.visibility = 1;
        a.area = 0;
        a.path = "Download/a-1.apk";
        a.status = DownloadRows.STATUS_SUCCESS;
        a.currentBytes = 5_000_000_000L;
        a.totalBytes = 5_000_000_000L;
        a.mimeType = "application/vnd.android.package-archive";
        a.lastModified = 300;
        x.put(a);
        DownloadRows.Row b = x.create(10_001, "com.example.store");
        b.uri = "https://example.org/b";
        b.title = "two";
        b.status = 404;
        b.lastModified = 200;
        b.allowMetered = false;
        x.put(b);
        DownloadRows.Row c = x.create(10_002, "com.other");
        c.uri = "http://example.org/c";
        c.status = DownloadRows.STATUS_RUNNING;
        c.lastModified = 100;
        c.visibleInDownloadsUi = false;
        c.etag = "\"v 1\"";
        c.failed = 3;
        c.retryAfter = 120;
        c.announce = true;
        x.put(c);
        written();

        // Across runs.
        DownloadRows y = new DownloadRows(file);
        List<DownloadRows.Row> rows = y.all();
        check(rows.size() == 3, "three rows: " + rows.size());
        check(DownloadRows.lines(rows).equals(DownloadRows.lines(x.all())), "the same rows");
        DownloadRows.Row a2 = y.get(a.id);
        check(a2.headers.size() == 2 && a2.headers.get(1).equals("X-א: b"), "headers");
        check(a2.data().equals("/sdcard/Download/a-1.apk"), "data " + a2.data());
        check(y.get(b.id).data() == null && !y.get(b.id).allowMetered, "b");
        DownloadRows.Row c2 = y.get(c.id);
        c2.path = "c.bin";
        check(c2.etag.equals("\"v 1\"") && c2.failed == 3 && c2.retryAfter == 120
                && c2.announce, "what a retry needs");
        check(a2.etag == null && a2.failed == 0 && !a2.announce, "nothing to retry");
        // A line written before downloads were resumed.
        String line = DownloadRows.lines(List.of(c2)).get(0);
        String[] w = line.split(" ", -1);
        DownloadRows.Row before = DownloadRows.parse(
                String.join(" ", java.util.Arrays.copyOf(w, 25)));
        check(before.uri.equals(c2.uri) && before.lastModified == 100 && before.etag == null
                && before.failed == 0 && !before.announce, "an old line");
        try {
            DownloadRows.parse(String.join(" ", java.util.Arrays.copyOf(w, 27)));
            check(false, "a cut line is read");
        } catch (IllegalArgumentException e) {
            // Refused.
        }
        check(c2.data().equals(DownloadRows.CACHE_DIR + "c.bin"), "cache data " + c2.data());
        check(y.create(1, "p").id == 4, "ids go on");
        check(a2.value("local_filename").equals(a2.value("_data"))
                && a2.value("total_size").equals(5_000_000_000L)
                && a2.value("media_type").equals(a2.mimeType)
                && a2.value("reason").equals("placeholder"), "DownloadManager's names");

        // DownloadManager.Query's selections.
        check(ids(rows, "(_id = ? OR _id = ? ) AND deleted != '1'",
                new String[] {"1", "3"}, "lastmod DESC").equals(List.of(1L, 3L)), "by ids");
        check(ids(rows, "(status='192' OR (status>='400' AND status<'600')) AND deleted != '1'",
                null, "lastmod ASC").equals(List.of(3L, 2L)), "running or failed");
        check(ids(rows, "status='200' AND is_visible_in_downloads_ui != '0'", null, null)
                .equals(List.of(1L)), "successful");
        check(ids(rows, "title LIKE ?", new String[] {"%ONE%"}, null).equals(List.of(1L)),
                "title like");
        check(ids(rows, "is_visible_in_downloads_ui != '0'", null, "_id DESC")
                .equals(List.of(2L, 1L)), "visible");
        check(ids(rows, "_id IN (1, 2) AND NOT status = 404", null, null).equals(List.of(1L)),
                "in, not");
        check(ids(rows, "hint IS NULL", null, "_id").equals(List.of(2L, 3L)), "is null");
        check(ids(rows, null, null, "total_bytes DESC, _id ASC").equals(List.of(1L, 2L, 3L)),
                "two keys");
        check(refused("status = ") && refused("status === 1") && refused("x; DROP TABLE")
                && refused("(status = 1") && refused("status = ?"), "syntax errors");
        check(DownloadQuery.like("Café", "caf_") && !DownloadQuery.like("ab", "a"), "like");

        // Forgetting a package.
        check(y.forget("com.other").size() == 1 && y.all().size() == 2, "forget");
        check(y.remove(1) && !y.remove(1), "remove");
        written();
        check(new DownloadRows(file).all().size() == 1, "kept");
        check(DownloadRows.completed(404) && DownloadRows.completed(200)
                && !DownloadRows.completed(198) && DownloadRows.unfinished(190)
                && DownloadRows.unfinished(194) && DownloadRows.waiting(196)
                && !DownloadRows.waiting(192) && !DownloadRows.unfinished(489), "statuses");
        System.out.println("DownloadRowsTest: ok");
    }
}
