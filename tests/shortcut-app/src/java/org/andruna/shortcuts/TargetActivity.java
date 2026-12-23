package org.andruna.shortcuts;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.ShortcutManager;
import android.graphics.Color;
import android.os.Bundle;
import android.view.View;

import java.util.Collections;

/** What the shortcuts open. "later" removes its own shortcut. */
public class TargetActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View v = new View(this);
        v.setBackgroundColor(Color.WHITE);
        setContentView(v);
        Intent i = getIntent();
        MainActivity.report("opened " + i.getDataString() + " " + i.getIntExtra("n", 0)
                + " root=" + isTaskRoot());
        if ("shortcut:later".equals(i.getDataString())) {
            getSystemService(ShortcutManager.class)
                    .removeDynamicShortcuts(Collections.singletonList("chat 2"));
        }
    }
}
