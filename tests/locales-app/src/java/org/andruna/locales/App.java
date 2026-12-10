package org.andruna.locales;

import android.app.Application;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.res.Configuration;
import android.os.LocaleList;
import android.util.Log;

import java.util.Locale;

/**
 * The languages test app (crates/andruna-sysd/tests/live_locales.rs): it
 * reports, as "loc: <what> <languages>", each configuration its process and
 * its activity get and ACTION_LOCALE_CHANGED.
 */
public class App extends Application {
    static void report(String what, Configuration c) {
        Log.w("LocalesTest", "loc: " + what + " config=" + c.getLocales().toLanguageTags()
                + " default=" + LocaleList.getDefault().toLanguageTags()
                + " java=" + Locale.getDefault().toLanguageTag()
                + (c.getLayoutDirection() == 1 ? " rtl" : " ltr"));
    }

    @Override
    public void onCreate() {
        super.onCreate();
        registerReceiver(new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                Log.w("LocalesTest", "loc: broadcast");
            }
        }, new IntentFilter(Intent.ACTION_LOCALE_CHANGED));
    }

    @Override
    public void onConfigurationChanged(Configuration c) {
        super.onConfigurationChanged(c);
        report("process", c);
    }
}
