package org.andruna.server;

import java.io.File;

/**
 * {@link DownloadRetry} and what {@link DownloadRows} keeps of a download
 * that is tried again, across runs (ADR 0220). Run by {@code python
 * java/services/build.py --test}; its argument is a directory of the host
 * test output.
 */
public final class DownloadRetryTest {
    private static final int RETRY = DownloadRows.STATUS_WAITING_TO_RETRY;
    private static final int NETWORK = DownloadRows.STATUS_WAITING_FOR_NETWORK;
    private static final int WIFI = DownloadRows.STATUS_QUEUED_FOR_WIFI;

    private static void check(boolean ok, String what) {
        if (!ok) {
            throw new AssertionError(what);
        }
    }

    private static DownloadRows.Row row(int status, int failed, int retryAfter) {
        DownloadRows.Row r = new DownloadRows.Row(1, 10_001, "com.example.store");
        r.uri = "https://example.org/a";
        r.status = status;
        r.failed = failed;
        r.retryAfter = retryAfter;
        r.lastModified = 1_000_000;
        return r;
    }

    private static NetworkState network(boolean metered, boolean roaming) {
        return NetworkState.parse(new String[] {"network", "1", "100", "internet",
                metered ? "metered" : "unmetered", roaming ? "roaming" : "home", "wifi", "wlan0",
                "1500", "10.0.0.2/24", "10.0.0.1", "10.0.0.1", "-"}).get(0);
    }

    private static BrokerCodec.Message event(int status, long bytes, String path, String etag,
            int failed) {
        BrokerCodec.Message m = new BrokerCodec.Message();
        m.status = status;
        m.bytes = bytes;
        m.total = 100;
        m.path = path;
        m.mimeType = "";
        m.uri = "";
        m.etag = etag;
        m.failed = failed;
        return m;
    }

    private static void delays() {
        long at = 1_000_000;
        long[] want = {30_000, 60_000, 120_000, 240_000};
        for (int i = 0; i < want.length; i++) {
            DownloadRows.Row r = row(RETRY, i + 1, 0);
            check(DownloadRetry.latency(r, at, 0) == want[i], "delay " + (i + 1));
            check(DownloadRetry.latency(r, at, 1) == want[i] * 3 / 2, "fuzz " + (i + 1));
            // Part of it passed, also in another run; all of it; the clock was set back.
            check(DownloadRetry.latency(r, at + 10_000, 0) == want[i] - 10_000, "rest");
            check(DownloadRetry.latency(r, at + 1_000_000, 0) == 0, "due");
            check(DownloadRetry.latency(r, 0, 0) == want[i], "clock set back");
        }
        check(DownloadRetry.latency(row(RETRY, 3, 45), at, 0) == 45_000, "Retry-After");
        check(DownloadRetry.latency(row(RETRY, 1, 86_400), at, 1) == 129_600_000L, "a day");
        check(DownloadRetry.latency(row(RETRY, 0, 0), at, 1) == 0, "no failure");
        for (int s : new int[] {190, 192, NETWORK, WIFI}) {
            check(DownloadRetry.latency(row(s, 4, 60), at, 1) == 0, "no delay for " + s);
        }
    }

    private static void networks() {
        DownloadRows.Row any = row(RETRY, 1, 0);
        DownloadRows.Row notMetered = row(RETRY, 1, 0);
        notMetered.allowMetered = false;
        DownloadRows.Row wifi = row(RETRY, 1, 0);
        wifi.allowedNetworkTypes = 2;
        DownloadRows.Row home = row(RETRY, 1, 0);
        home.allowRoaming = false;
        for (DownloadRows.Row r : new DownloadRows.Row[] {any, notMetered, wifi, home}) {
            check(!DownloadRetry.allows(r, null), "no network");
            check(DownloadRetry.allows(r, network(false, false)), "a plain network");
            check(DownloadRetry.waiting(r, RETRY, true) == RETRY, "with a network");
            check(DownloadRetry.waiting(r, 404, false) == 404, "an end stays");
        }
        check(DownloadRetry.allows(any, network(true, true)), "any network");
        check(!DownloadRetry.allows(notMetered, network(true, false))
                && !DownloadRetry.allows(wifi, network(true, false))
                && DownloadRetry.allows(home, network(true, false)), "metered");
        check(!DownloadRetry.allows(home, network(false, true))
                && DownloadRetry.allows(wifi, network(false, true)), "roaming");
        check(DownloadRetry.waiting(any, RETRY, false) == NETWORK
                && DownloadRetry.waiting(home, NETWORK, true) == NETWORK, "for a network");
        check(DownloadRetry.waiting(notMetered, RETRY, false) == WIFI
                && DownloadRetry.waiting(wifi, NETWORK, true) == WIFI, "for Wi-Fi");
    }

    private static void events() {
        DownloadRows.Row r = row(DownloadRows.STATUS_PENDING, 2, 0);
        check(r.apply(event(192, 0, "", "", 2), 192, 1, 10_000), "running is kept");
        check(r.apply(event(192, 0, "a.bin", "\"v1\"", 2), 192, 2, 10_100), "the file is kept");
        check(!r.apply(event(192, 10, "a.bin", "\"v1\"", 2), 192, 3, 11_100)
                && r.currentBytes == 10, "progress is shown, not kept");
        check(r.apply(event(192, 20, "a.bin", "\"v1\"", 2), 192, 4, 12_100), "then kept");
        BrokerCodec.Message m = event(194, 30, "a.bin", "\"v1\"", 1);
        m.retryAfter = 60;
        m.uri = "https://example.org/moved";
        m.mimeType = "text/plain";
        check(r.apply(m, 194, 5, 12_200) && !r.announce && r.failed == 1 && r.retryAfter == 60
                && r.uri.equals(m.uri) && r.mimeType.equals("text/plain")
                && r.lastModified == 5, "a retry");
        // A 503's delay stays, as in Android's row.
        check(r.apply(event(194, 30, "a.bin", "\"v1\"", 2), 194, 6, 12_300)
                && r.retryAfter == 60 && r.uri.equals(m.uri), "another retry");
        check(r.apply(event(200, 100, "a.bin", "\"v1\"", 2), 200, 7, 12_400) && r.announce
                && r.mimeType.equals("text/plain"), "the end is announced");
        check(r.apply(event(198, 0, "", "", 2), 198, 8, 12_500) && !r.announce && r.path == null
                && r.etag == null, "no space is not");
    }

    private static void files() {
        DownloadRows.Row a = row(200, 0, 0);
        DownloadRows.Row b = row(200, 0, 0);
        check(!a.sameFile(b), "no files");
        a.path = "Download/a.apk";
        check(!a.sameFile(b) && !b.sameFile(a), "one file");
        b.path = "download/A.apk";
        check(a.sameFile(b), "the same file");
        b.area = a.area + 1;
        check(!a.sameFile(b), "another area");
    }

    /** The count, the bytes and the broadcast that is due survive a restart. */
    private static void restarts(File dir) throws Exception {
        File file = new File(dir, "retry.txt");
        file.delete();
        DownloadRows x = new DownloadRows(file);
        for (int i = 0; i < 3; i++) {
            DownloadRows.Row r = x.create(10_001, "com.example.store");
            r.uri = "https://example.org/" + i;
            r.apply(event(i == 0 ? 194 : i == 1 ? 192 : 489, 10 * i, "f" + i, "e" + i, i + 1),
                    i == 0 ? 194 : i == 1 ? 192 : 489, 1_000, 10_000);
            x.put(r);
        }
        x.sync();
        DownloadRows y = new DownloadRows(file);
        check(y.all().size() == 3, "all rows");
        for (DownloadRows.Row r : y.all()) {
            int i = (int) r.id - 1;
            check(r.failed == i + 1 && r.currentBytes == 10 * i && r.path.equals("f" + i)
                    && r.etag.equals("e" + i) && r.announce == (i == 2), "row " + r.id);
        }
        check(DownloadRetry.latency(y.get(1), 21_000, 0) == 10_000, "the rest of the delay");
        // Sent: not again in a later run.
        y.get(3).announce = false;
        y.put(y.get(3));
        y.sync();
        check(!new DownloadRows(file).get(3).announce, "announced once");
        check(StateWriter.SYSTEM.flushFiles(60_000), "written");
    }

    public static void main(String[] args) throws Exception {
        File dir = new File(args[0]);
        dir.mkdirs();
        delays();
        networks();
        events();
        files();
        restarts(dir);
        System.out.println("DownloadRetryTest: ok");
    }
}
