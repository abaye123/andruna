package org.andruna.server;

import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.stream.Collectors;

/** {@link MediaSelection}: what apps select and sort by. */
public final class MediaSelectionTest {
    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    private static final List<Map<String, Object>> ROWS = List.of(
            Map.of("_id", 1L, "_display_name", "a.jpg", "media_type", 1, "date_added", 30L,
                    "bucket_id", -5L, "relative_path", "DCIM/Camera/"),
            Map.of("_id", 2L, "_display_name", "B_1.MP4", "media_type", 3, "date_added", 20L,
                    "duration", 61_000L, "bucket_id", -5L, "relative_path", "DCIM/Camera/"),
            Map.of("_id", 3L, "_display_name", "100%.mp3", "media_type", 2, "date_added", 10L,
                    "duration", 5_000L, "bucket_id", 7L, "relative_path", "Music/"),
            Map.of("_id", 10L, "_display_name", "it's", "media_type", 0, "date_added", 10L,
                    "bucket_id", 8L, "relative_path", "Download/"));

    private static String ids(String where, String... args) {
        MediaSelection s = MediaSelection.parse(where, args);
        return ROWS.stream().filter(r -> s == null || s.test(r::get))
                .map(r -> r.get("_id").toString()).collect(Collectors.joining(","));
    }

    private static void is(String want, String where, String... args) {
        String got = ids(where, args);
        check(got.equals(want), where + ": " + got + ", not " + want);
    }

    private static void refused(String where, String... args) {
        try {
            MediaSelection.parse(where, args);
        } catch (IllegalArgumentException e) {
            return;
        }
        throw new AssertionError("accepted: " + where);
    }

    private static String sorted(String order) {
        List<Map<String, Object>> rows = new ArrayList<>(ROWS);
        MediaSelection.Order o = MediaSelection.order(order);
        if (o.by != null) {
            rows.sort((a, b) -> o.by.compare(a::get, b::get));
        }
        return rows.stream().map(r -> r.get("_id").toString()).collect(Collectors.joining(","))
                + " " + o.limit + " " + o.offset;
    }

    /** Whether an app's text is answered or refused, on a small stack. */
    private static void small(String what, Runnable r) {
        Throwable[] failed = new Throwable[1];
        Thread t = new Thread(null, () -> {
            try {
                r.run();
            } catch (IllegalArgumentException e) {
                // Refused: as good.
            } catch (Throwable e) {
                failed[0] = e;
            }
        }, "small", 512 << 10);
        t.start();
        try {
            t.join();
        } catch (InterruptedException e) {
            throw new AssertionError(e);
        }
        if (failed[0] != null) {
            throw new AssertionError(what, failed[0]);
        }
    }

    /** No nesting and no chain uses up the stack: that would end the system server. */
    private static void depth() {
        for (int n : new int[] {30, 63, 64, 65, 3_000, 9_000}) {
            String[] deep = {"lower(".repeat(n) + "_display_name" + ")".repeat(n),
                    "ifnull(1,".repeat(n) + "1" + ")".repeat(n), "(".repeat(n) + "1" + ")".repeat(n),
                    "1" + "+1".repeat(n), "1" + "*1".repeat(n), "_id" + " IS NULL".repeat(n),
                    "_id" + " NOTNULL".repeat(n), "_id" + " IS TRUE".repeat(n),
                    "_id" + " = 1".repeat(n), "_id" + " NOT IN (1)".repeat(n),
                    "_id" + " LIKE 1".repeat(n), "_id" + " BETWEEN 0 AND 1".repeat(n),
                    "NOT ".repeat(n) + "_id", "- ".repeat(n) + "1",
                    "_id = 0" + " OR _id = 0".repeat(n), "_id = 1" + " AND _id = 1".repeat(n),
                    "(1" + "+1".repeat(n) + ")" + " IS NULL".repeat(n),
                    "_id IN (0" + ",0".repeat(n) + ")",
                    ("(1" + "+1".repeat(50) + "+").repeat(n / 50) + "1" + ")".repeat(n / 50)};
            for (String s : deep) {
                String what = n + " " + s.substring(0, Math.min(20, s.length()));
                small(what, () -> MediaSelection.parse(s, null).test(ROWS.get(0)::get));
                small("order " + what, () -> MediaSelection.order(s).by
                        .compare(ROWS.get(0)::get, ROWS.get(1)::get));
                small("limit " + what, () -> MediaSelection.order("_id LIMIT " + s));
            }
            small("columns", () -> MediaSelection.order("media_type" + ",media_type".repeat(n)).by
                    .compare(ROWS.get(0)::get, ROWS.get(0)::get));
        }
        // What apps really write is no problem: many items, many tests.
        is("1", "_id IN (1" + ",77".repeat(5_000) + ")");
        is("1", "_id = 1" + " OR _id = 77".repeat(2_000));
        refused("_id IN (1" + ",7".repeat(20_000) + ")");
        refused("_display_name = '" + "x".repeat(1 << 18) + "'");
    }

    public static void main(String[] args) {
        is("1,2,3,10", null);
        is("1,2,3,10", " ");
        is("1,2", "media_type=? OR media_type=?", "1", "3");
        is("1,2", "(media_type = 1 OR media_type = 3) AND _size IS NULL");
        is("2", "media_type=1 AND date_added>25 AND _id=9 OR _id=2");
        is("1,2", "bucket_id=? AND (media_type IN (1, 3))", "-5");
        is("1,2", "bucket_id = -5");
        is("3,10", "NOT bucket_id = -5");
        is("2,3", "duration >= 5000");
        is("2,3", "duration IS NOT NULL");
        is("1,10", "duration ISNULL");
        // What is not known is neither so nor not so.
        is("2", "NOT duration = 5000");
        is("2", "duration != 5000");
        is("1,2", "relative_path LIKE ?", "dcim/%");
        is("2", "_display_name LIKE '%.mp4'");
        is("3", "_display_name LIKE '%\\%%' ESCAPE '\\'");
        is("2", "_display_name LIKE 'b\\_1%' ESCAPE '\\'");
        is("1,3,10", "_display_name NOT LIKE 'b%'");
        is("1", "_display_name GLOB 'a*'");
        is("", "_display_name GLOB 'A*'");
        is("10", "_display_name = 'it''s'");
        is("10", "_display_name = ?", "it's");
        is("2,3", "_id BETWEEN 2 AND ?", "3");
        is("1,10", "_id NOT BETWEEN 2 AND 3");
        is("10", "_id > ?", "9");
        is("1,2", "\"files\".\"bucket_id\"=-5");
        is("1,2", "files.bucket_id=-5");
        is("1,2,3,10", "1=1");
        is("", "0");
        is("2,10", "_id % 2 = 0");
        is("1", "date_added * 1000 >= 30000");
        is("1", "lower(_display_name) = 'a.jpg'");
        is("3", "ifnull(duration, 0) = 5000");
        is("1,3", "_id IN (?2, ?1)", "3", "1");
        is("", "_id IN ()");
        is("1,2,3,10", "media_type != ?", "none");
        is("1", "_display_name GLOB '[a-c].*'");
        is("2,10", "_display_name GLOB '[^a0-9]*'");
        is("1,10", "_display_name NOT GLOB '*[0-9]*'");
        is("", "_display_name GLOB '[a*'");
        is("1,2", "bucket_id = -5 AND TRUE");
        is("1,2,3,10", "_id IS TRUE");
        is("", "_id IS NOT TRUE");
        is("10", "media_type IS NOT TRUE");
        is("1,10", "duration IS NOT TRUE");
        is("", "_id = '1d'");
        // A name that is no column: refused, and quoted a text, as by SQLite.
        java.util.function.Predicate<String> known = List.of("_id", "_display_name")::contains;
        // In backticks and brackets it is a name in any case.
        for (String s : new String[] {"no_such IS NULL", "_id=1 OR no_such=1", "a.no_such=1",
                "`no_such` = 'no_such'", "[no_such] IS NOT NULL", "`_size` != 0"}) {
            try {
                MediaSelection.parse(s, null, known, false);
                throw new AssertionError("accepted: " + s);
            } catch (IllegalArgumentException e) {
                // As it should.
            }
        }
        MediaSelection quoted = MediaSelection.parse("_display_name IS NOT \"a.jpg\"", null, known,
                false);
        check(!quoted.test(ROWS.get(0)::get) && quoted.test(ROWS.get(1)::get), "a quoted text");
        check(MediaSelection.parse("`_id` = [_id] AND \"_id\" = 1", null, known, true)
                .test(ROWS.get(0)::get), "quoted names of columns");
        // What changes items takes no name for a text: it could match each row.
        for (String s : new String[] {"\"no_such\" = 'no_such'", "_id != \"no_such\""}) {
            try {
                MediaSelection.parse(s, null, known, true);
                throw new AssertionError("accepted: " + s);
            } catch (IllegalArgumentException e) {
                // As it should.
            }
        }
        MediaSelection uses = MediaSelection.parse("lower(files._SIZE) > 0", null);
        check(uses.uses("_size") && !uses.uses("_id"), "the columns it uses");
        for (String s : new String[] {"_id = ", "_id = ?", "(_id = 1", "_id = 1)", "'open",
                "_id IN (SELECT _id FROM files)", "1) UNION SELECT * FROM x --", "_id = 1; DROP",
                "1) GROUP BY (bucket_id", "EXISTS (SELECT 1)", "a b", "_id = 0x10", "AND",
                "load_extension('x')", "(".repeat(5000), "-".repeat(5000) + "1",
                "CASE WHEN 1 THEN 1 END", "_id = ?99999999999"}) {
            refused(s);
        }
        depth();
        // An expensive pattern is no way to stop the store.
        long start = System.nanoTime();
        check(!MediaSelection.matches("a".repeat(20_000), "%a".repeat(100) + "b", '%', '_', -1,
                true), "no match");
        check(System.nanoTime() - start < 20_000_000_000L, "in time");

        check(sorted(null).equals("1,2,3,10 -1 0"), "as they come");
        check(sorted("date_added DESC, _id DESC").equals("1,2,10,3 -1 0"), "two columns");
        check(sorted("_display_name COLLATE NOCASE ASC").equals("3,1,2,10 -1 0"), "no case");
        check(sorted("_display_name").equals("3,2,1,10 -1 0"), "as written");
        check(sorted("duration").startsWith("1,10,3,2"), "nothing first");
        check(sorted("_id DESC LIMIT 2").equals("10,3,2,1 2 0"), "a limit");
        check(sorted("_id LIMIT 2 OFFSET 1").endsWith(" 2 1"), "an offset");
        check(sorted("_id limit 1, 2").endsWith(" 2 1"), "an offset before");
        check(sorted("lower(_display_name) asc").equals("3,1,2,10 -1 0"), "a function");
        System.out.println("MediaSelectionTest: ok");
    }
}
