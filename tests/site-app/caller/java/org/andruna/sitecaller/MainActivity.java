package org.andruna.sitecaller;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.net.Uri;
import android.os.Bundle;
import android.util.Log;

/**
 * An app that opens links to another app's websites, for
 * crates/andruna-sysd/tests/site_links.rs. It says whenever it changes
 * which of the links the other app would open, and opens the first one
 * whenever that app takes it anew; a link that is the browser's is never
 * opened here.
 */
public class MainActivity extends Activity {
    private static final String SITE = "org.andruna.site";
    private static final String[] LINKS = {
            "https://shop.andruna.test/item?id=1",
            "https://a.wild.andruna.test/",
            "https://refused.andruna.test/",
            "https://offline.andruna.test/",
            "https://plain.andruna.test/",
            "https://shop.andruna.test.evil.test/",
    };
    private static boolean sWatches;

    private static void say(String s) {
        Log.w("SiteCaller", "sitecaller: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (!sWatches) {
            sWatches = true;
            new Thread(this::watch).start();
        }
    }

    private void watch() {
        String last = "";
        boolean took = false;
        try {
            while (true) {
                StringBuilder now = new StringBuilder("app");
                for (String l : LINKS) {
                    now.append(takes(l) ? " 1" : " 0");
                }
                if (!now.toString().equals(last)) {
                    last = now.toString();
                    say(last);
                }
                boolean takes = takes(LINKS[0]);
                if (takes && !took) {
                    startActivity(view(LINKS[0]).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
                }
                took = takes;
                Thread.sleep(200);
            }
        } catch (Exception e) {
            say("failed " + e);
        }
    }

    private static Intent view(String uri) {
        return new Intent(Intent.ACTION_VIEW, Uri.parse(uri));
    }

    private boolean takes(String uri) {
        ResolveInfo r = getPackageManager().resolveActivity(view(uri),
                PackageManager.MATCH_DEFAULT_ONLY);
        return r != null && SITE.equals(r.activityInfo.packageName);
    }
}
