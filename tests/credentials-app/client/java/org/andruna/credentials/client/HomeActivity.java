package org.andruna.credentials.client;

import android.app.Activity;
import android.os.Bundle;

/** A screen of the app above the provider's. */
public final class HomeActivity extends Activity {
    private static volatile HomeActivity sOpen;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setContentView(new android.view.View(this));
        sOpen = this;
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        sOpen = null;
    }

    /** Whether it was open. */
    static String close() {
        HomeActivity open = sOpen;
        if (open == null || open.isFinishing()) {
            return "closed";
        }
        open.runOnUiThread(open::finish);
        return "open";
    }
}
