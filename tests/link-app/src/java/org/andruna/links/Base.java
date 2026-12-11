package org.andruna.links;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Color;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

/** An activity that reports its callbacks ("links: direct#2 newintent ..."). */
abstract class Base extends Activity {
    private static int sCreated;

    private String mName;

    void report(String what) {
        Log.w("AndrunaLinksApp", "links: " + mName + " " + what);
    }

    /** The link of an intent, and that it carries nothing else. */
    static String link(Intent i) {
        return i.getDataString() + " browsable="
                + i.hasCategory(Intent.CATEGORY_BROWSABLE)
                + " extras=" + (i.getExtras() != null ? i.getExtras().size() : 0);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        String name = getClass().getSimpleName().replace("Activity", "").toLowerCase();
        mName = name + "#" + (++sCreated);
        TextView v = new TextView(this);
        v.setText(mName);
        v.setTextSize(32);
        v.setBackgroundColor(Color.WHITE);
        v.setFocusable(true);
        v.setFocusableInTouchMode(true);
        setContentView(v);
        v.requestFocus();
        report("create " + link(getIntent()));
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        report("newintent " + link(intent));
    }

    @Override
    protected void onResume() {
        super.onResume();
        report("resume");
    }

    @Override
    protected void onDestroy() {
        report("destroy finishing=" + isFinishing());
        super.onDestroy();
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        report("result " + request + " " + result + " "
                + (data != null ? data.getDataString() : "-"));
    }
}
