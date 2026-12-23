package org.andruna.dragin;

import android.app.Activity;
import android.app.Dialog;
import android.content.ComponentName;
import android.content.Intent;
import android.graphics.Color;
import android.os.Bundle;
import android.view.ViewGroup;
import android.widget.LinearLayout;

/** The upper half takes drags, the lower one does not. */
public final class MainActivity extends Activity implements Taker.Commands {
    private Taker mTaker;
    private Dialog mDialog;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mTaker = new Taker(this, "main", Color.GREEN, true);
        LinearLayout all = new LinearLayout(this);
        all.setOrientation(LinearLayout.VERTICAL);
        LinearLayout.LayoutParams half = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1);
        all.addView(mTaker, half);
        all.addView(new Taker(this, "refuser", Color.RED, false), half);
        setContentView(all);
    }

    @Override
    protected void onResume() {
        super.onResume();
        mTaker.post(() -> mTaker.say("resumed"));
    }

    @Override
    public boolean command(Taker by, String text) {
        switch (text) {
            case "refuse":
                return false;
            case "release":
                Taker.sPermissions.release();
                by.say("after " + Taker.read(this, Taker.sUris.get(0)));
                return true;
            case "check":
                by.say("after " + Taker.read(this, Taker.sUris.get(0)));
                return true;
            case "pass":
                // Without a grant: the other app has no access of its own.
                startService(new Intent().setComponent(new ComponentName(
                        "org.andruna.dragother", "org.andruna.dragother.TryService"))
                        .putExtra("address", Taker.sUris.get(0).toString()));
                return true;
            case "dialog":
                mDialog = new Dialog(this);
                Taker t = new Taker(this, "dialog", Color.BLUE, true);
                mDialog.setContentView(t, new ViewGroup.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT, 300));
                mDialog.show();
                t.post(() -> t.say("shown"));
                return true;
            case "close":
                mDialog.dismiss();
                mTaker.post(() -> mTaker.say("alone"));
                return true;
            case "second":
                startActivity(new Intent(this, SecondActivity.class));
                return true;
            default:
                return true;
        }
    }
}
