package org.andruna.downloads;

import android.app.DownloadManager;
import android.content.Context;
import android.database.Cursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;

import java.io.File;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.zip.CRC32;

/**
 * Downloads whose server cuts the connection, answers 503 or has another
 * version, for crates/andruna-sysd/tests/download_resume.rs (ADR 0220).
 *
 * <p>The first run asks for each and says "state NAME STATUS REASON" for
 * each change ("bad" has a name Windows does not take); it removes "gone" while that waits, and says "waiting" once
 * the others wait or ended and "slow" got data. The test then ends the
 * system server. The run after that says "end NAME STATUS REASON BYTES
 * TOTAL CRC" and "broadcasts NAME COUNT" when all ended, then "ready".
 */
final class Resume extends Thread {
    private static final String[] NAMES = {"cut", "changed", "busy", "noetag", "gone", "slow",
            "bad"};
    /** Longer than a second broadcast would take. */
    private static final long QUIET_MS = 3_000;

    private final Context mContext;
    private final DownloadManager mDm;
    private final String mServer;
    private final Map<String, Long> mIds = new LinkedHashMap<>();
    private final Map<String, String> mStates = new LinkedHashMap<>();

    Resume(Context context, DownloadManager dm, String server) {
        mContext = context;
        mDm = dm;
        mServer = server;
    }

    @Override
    public void run() {
        try {
            File ids = new File(mContext.getFilesDir(), "ids.txt");
            if (ids.exists()) {
                for (String l : Files.readAllLines(ids.toPath())) {
                    String[] w = l.split(" ");
                    mIds.put(w[0], Long.parseLong(w[1]));
                }
                second();
            } else {
                StringBuilder b = new StringBuilder();
                for (String name : NAMES) {
                    DownloadManager.Request r =
                            new DownloadManager.Request(Uri.parse(mServer + "/" + name));
                    if (name.equals("bad")) {
                        r.setDestinationInExternalFilesDir(mContext, "Download", "a:b.bin");
                    }
                    long id = mDm.enqueue(r);
                    mIds.put(name, id);
                    b.append(name).append(' ').append(id).append('\n');
                }
                Files.write(ids.toPath(), b.toString().getBytes(StandardCharsets.UTF_8));
                first();
            }
        } catch (Exception e) {
            MainActivity.say("failed " + e);
        }
    }

    /** Status, reason, bytes and total of {@code name}; null when it is gone. */
    private long[] row(String name) {
        try (Cursor c = mDm.query(new DownloadManager.Query().setFilterById(mIds.get(name)))) {
            if (c == null || !c.moveToFirst()) {
                return null;
            }
            return new long[] {
                c.getLong(c.getColumnIndexOrThrow(DownloadManager.COLUMN_STATUS)),
                c.getLong(c.getColumnIndexOrThrow(DownloadManager.COLUMN_REASON)),
                c.getLong(c.getColumnIndexOrThrow(DownloadManager.COLUMN_BYTES_DOWNLOADED_SO_FAR)),
                c.getLong(c.getColumnIndexOrThrow(DownloadManager.COLUMN_TOTAL_SIZE_BYTES)),
            };
        }
    }

    private void first() throws Exception {
        int settled;
        do {
            Thread.sleep(100);
            settled = 0;
            for (String name : NAMES) {
                if (!mIds.containsKey(name)) {
                    settled++;
                    continue;
                }
                long[] r = row(name);
                if (r == null) {
                    MainActivity.say("failed " + name + " has no row");
                    return;
                }
                String state = r[0] + " " + r[1];
                if (!state.equals(mStates.put(name, state))) {
                    MainActivity.say("state " + name + " " + state);
                }
                boolean waits = r[0] == DownloadManager.STATUS_PAUSED;
                if (name.equals("gone") && waits) {
                    int removed = mDm.remove(mIds.get(name));
                    MainActivity.say("removed " + removed + " left="
                            + (row(name) == null ? 0 : 1));
                    mIds.remove(name);
                }
                if (name.equals("slow") ? r[2] > 20_000
                        : waits || r[0] == DownloadManager.STATUS_FAILED) {
                    settled++;
                }
            }
        } while (settled < NAMES.length);
        MainActivity.say("waiting");
    }

    private void second() throws Exception {
        int left;
        do {
            Thread.sleep(200);
            left = 0;
            for (String name : NAMES) {
                long[] r = row(name);
                if (r != null && r[0] != DownloadManager.STATUS_SUCCESSFUL
                        && r[0] != DownloadManager.STATUS_FAILED) {
                    left++;
                }
            }
        } while (left > 0);
        Thread.sleep(QUIET_MS);
        for (String name : NAMES) {
            long[] r = row(name);
            MainActivity.say("end " + name + (r == null ? " none" : " " + r[0] + " " + r[1] + " "
                    + r[2] + " " + r[3] + " " + (r[0] == DownloadManager.STATUS_SUCCESSFUL
                            ? Long.toHexString(crc(mIds.get(name))) : "-")));
            MainActivity.say("broadcasts " + name + " "
                    + Completed.count(mContext, mIds.get(name)));
        }
        MainActivity.say("ready");
    }

    private long crc(long id) throws Exception {
        CRC32 crc = new CRC32();
        try (InputStream in = new ParcelFileDescriptor.AutoCloseInputStream(
                mDm.openDownloadedFile(id))) {
            byte[] b = new byte[64 * 1024];
            for (int n; (n = in.read(b)) > 0;) {
                crc.update(b, 0, n);
            }
        }
        return crc.getValue();
    }
}
