package org.andruna.shortcuts;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.ShortcutInfo;
import android.content.pm.ShortcutManager;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.graphics.drawable.Icon;
import android.net.Uri;
import android.os.Bundle;
import android.util.Log;
import android.view.View;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;

/**
 * Sets two shortcuts the first time it opens and says what the app has. An
 * intent with the action REMOVE removes one.
 */
public class MainActivity extends Activity {
    static void report(String what) {
        Log.w("AndrunaShortcutsApp", "shortcuts: " + what);
    }

    private static String ids(List<ShortcutInfo> list) {
        List<String> ids = new ArrayList<>();
        for (ShortcutInfo s : list) {
            ids.add(s.getId());
        }
        Collections.sort(ids);
        return ids.toString();
    }

    private Intent target(String what) {
        return new Intent("org.andruna.shortcuts.OPEN", Uri.parse("shortcut:" + what), this,
                TargetActivity.class).putExtra("n", 7);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View v = new View(this);
        v.setBackgroundColor(Color.WHITE);
        setContentView(v);
        ShortcutManager m = getSystemService(ShortcutManager.class);
        report("manifest " + ids(m.getManifestShortcuts()));
        if (m.getDynamicShortcuts().isEmpty()) {
            Bitmap red = Bitmap.createBitmap(96, 96, Bitmap.Config.ARGB_8888);
            red.eraseColor(Color.RED);
            ShortcutInfo later = new ShortcutInfo.Builder(this, "chat 2")
                    .setShortLabel("Later").setRank(1)
                    .setIntent(target("later")).build();
            ShortcutInfo dana = new ShortcutInfo.Builder(this, "chat \u05d3\u05e0\u05d4")
                    .setShortLabel("Dana").setRank(0)
                    .setIcon(Icon.createWithBitmap(red))
                    .setIntents(new Intent[] {
                            new Intent(Intent.ACTION_MAIN, null, this, MainActivity.class),
                            target("dana")})
                    .build();
            m.setDynamicShortcuts(Arrays.asList(later, dana));
            try {
                m.removeDynamicShortcuts(Collections.singletonList("compose"));
                report("removed a manifest shortcut");
            } catch (IllegalArgumentException e) {
                report("a manifest shortcut stays");
            }
        }
        report("dynamic " + ids(m.getDynamicShortcuts()));
        report("ready");
    }

    @Override
    protected void onResume() {
        super.onResume();
        report("main resumed");
    }
}
