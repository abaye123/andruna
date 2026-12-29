package org.andruna.answers;

import android.content.ContentProviderClient;
import android.os.SystemClock;

/**
 * Created before {@link FirstProvider}, as its initOrder is higher, and uses
 * it while it is created, as an app's settings provider is used by others of
 * its process.
 */
public class SecondProvider extends FirstProvider {
    static volatile String first = "not asked";

    @Override
    public boolean onCreate() {
        long start = SystemClock.elapsedRealtime();
        try (ContentProviderClient c = getContext().getContentResolver()
                .acquireContentProviderClient("org.andruna.answers.first")) {
            first = c == null ? "none"
                    : c.getLocalContentProvider() == null ? "another process's" : "own";
        }
        if (SystemClock.elapsedRealtime() - start > 10_000) {
            first += ", late";
        }
        return true;
    }
}
