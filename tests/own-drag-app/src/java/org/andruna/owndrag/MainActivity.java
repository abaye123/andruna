package org.andruna.owndrag;

import android.app.Activity;
import android.content.ClipData;
import android.graphics.Color;
import android.os.Bundle;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.PopupWindow;

/**
 * Four parts below each other: one to drag from, one that takes what is
 * dropped, one that takes nothing, and an empty one with a popup window on
 * its left half, to drag from too. Where a drag starts across its part says
 * which one it is.
 */
public final class MainActivity extends Activity implements Part.Drags {
    private Part mSource;
    private Part mTarget;
    private Part mPlain;
    private Part mPopup;
    private boolean mReady;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout all = new LinearLayout(this);
        all.setOrientation(LinearLayout.VERTICAL);
        LinearLayout.LayoutParams part = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1);
        mSource = new Part(this, "source", Color.GREEN, false, this);
        mTarget = new Part(this, "target", Color.YELLOW, true, null);
        mPlain = new Part(this, "plain", Color.GRAY, false, null);
        all.addView(mSource, part);
        all.addView(mTarget, part);
        all.addView(mPlain, part);
        all.addView(new View(this), part);
        setContentView(all);
        all.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            if (!mReady && r > l && b > t && v.isAttachedToWindow()) {
                mReady = true;
                v.post(() -> popup(v));
            }
        });
    }

    private void popup(View all) {
        mPopup = new Part(this, "popup", Color.CYAN, false, this);
        PopupWindow w = new PopupWindow(mPopup, all.getWidth() / 2, all.getHeight() / 4);
        w.setTouchModal(false);
        w.setAnimationStyle(0);
        w.showAtLocation(all, Gravity.TOP | Gravity.LEFT, 0, all.getHeight() * 3 / 4);
        mPopup.addOnLayoutChangeListener(new View.OnLayoutChangeListener() {
            @Override
            public void onLayoutChange(View v, int l, int t, int r, int b, int ol, int ot,
                    int or, int ob) {
                v.removeOnLayoutChangeListener(this);
                v.post(() -> ready(all));
            }
        });
    }

    private void ready(View all) {
        int[] at = new int[2];
        all.getRootView().getLocationOnScreen(at);
        for (Part p : new Part[] {mSource, mTarget, mPlain, mPopup}) {
            p.sayPlace(at[0], at[1]);
        }
        // Nothing is down: there is nothing to drag with.
        mSource.say("idle " + mSource.start(text(), 0, Color.BLUE));
    }

    private static ClipData text() {
        return ClipData.newPlainText("words", "dragged words");
    }

    @Override
    public void drag(Part from, int which) {
        if (from == mPopup) {
            int flags = which == 0 ? 0
                    : which == 1 ? View.DRAG_FLAG_GLOBAL_SAME_APPLICATION
                    : View.DRAG_FLAG_GLOBAL | View.DRAG_FLAG_GLOBAL_URI_READ;
            from.say("starts " + from.start(text(), flags, Color.BLUE));
            return;
        }
        switch (which) {
            case 0:
                from.say("starts " + from.start(text(), View.DRAG_FLAG_OPAQUE, Color.BLUE));
                break;
            case 1:
                from.say("starts " + from.start(text(), 0, Color.BLUE));
                from.postDelayed(from::cancelDragAndDrop, 300);
                break;
            case 2:
                from.say("starts " + from.start(text(), 0, Color.BLUE));
                from.say("second " + from.start(text(), 0, Color.BLUE));
                break;
            case 3:
                from.say("starts " + from.start(text(), View.DRAG_FLAG_OPAQUE, Color.BLUE));
                from.postDelayed(() -> from.updateDragShadow(new Part.Shadow(Color.MAGENTA)),
                        300);
                break;
            default:
                from.say("starts " + from.start(null, 0, Color.BLUE));
                break;
        }
    }
}
