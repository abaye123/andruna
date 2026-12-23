package org.andruna.site;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.verify.domain.DomainVerificationManager;
import android.content.pm.verify.domain.DomainVerificationUserState;
import android.os.Bundle;
import android.util.Log;

import java.util.Map;
import java.util.TreeMap;

/**
 * An app with websites, for crates/andruna-sysd/tests/site_links.rs: says
 * which link opened it, and whenever it changes what
 * DomainVerificationManager says of its hosts (1 the user chose, 2
 * verified, 0 neither).
 */
public class MainActivity extends Activity {
    private static boolean sWatches;

    private static void say(String s) {
        Log.w("Site", "site: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        opened(getIntent());
        if (!sWatches) {
            sWatches = true;
            new Thread(this::watch).start();
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        opened(intent);
    }

    private static void opened(Intent intent) {
        say("opened " + intent.getDataString());
    }

    private void watch() {
        DomainVerificationManager m = getSystemService(DomainVerificationManager.class);
        String last = "";
        try {
            while (true) {
                DomainVerificationUserState s = m.getDomainVerificationUserState(getPackageName());
                Map<String, Integer> hosts = new TreeMap<>(s.getHostToStateMap());
                String now = "state allowed=" + s.isLinkHandlingAllowed() + " " + hosts;
                if (!now.equals(last)) {
                    last = now;
                    say(now);
                }
                Thread.sleep(200);
            }
        } catch (Exception e) {
            say("failed " + e);
        }
    }
}
