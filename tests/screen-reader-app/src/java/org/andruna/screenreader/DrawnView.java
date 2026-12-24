package org.andruna.screenreader;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Rect;
import android.os.Bundle;
import android.view.View;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityNodeProvider;

/** One view that draws three buttons itself, as toolkits that draw all of theirs do. */
final class DrawnView extends View {
    private static final int COUNT = 3;

    DrawnView(Context c) {
        super(c);
        setContentDescription("Drawn");
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_YES);
    }

    private Rect part(int i) {
        int w = getWidth() / COUNT;
        return new Rect(i * w, 0, (i + 1) * w, getHeight());
    }

    @Override
    protected void onDraw(Canvas canvas) {
        Paint p = new Paint();
        for (int i = 0; i < COUNT; i++) {
            p.setColor(Color.rgb(80 * i, 90, 160));
            canvas.drawRect(part(i), p);
        }
    }

    @Override
    public AccessibilityNodeProvider getAccessibilityNodeProvider() {
        return new AccessibilityNodeProvider() {
            @Override
            public AccessibilityNodeInfo createAccessibilityNodeInfo(int id) {
                if (id == HOST_VIEW_ID) {
                    AccessibilityNodeInfo n = new AccessibilityNodeInfo(DrawnView.this);
                    onInitializeAccessibilityNodeInfo(n);
                    for (int i = 0; i < COUNT; i++) {
                        n.addChild(DrawnView.this, i);
                    }
                    return n;
                }
                AccessibilityNodeInfo n = new AccessibilityNodeInfo(DrawnView.this, id);
                n.setParent(DrawnView.this);
                n.setPackageName(getContext().getPackageName());
                n.setClassName("android.widget.Button");
                n.setText("Part " + id);
                n.setEnabled(true);
                n.setVisibleToUser(true);
                n.setClickable(true);
                n.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK);
                Rect r = part(id);
                int[] at = new int[2];
                getLocationOnScreen(at);
                r.offset(at[0], at[1]);
                n.setBoundsInScreen(r);
                return n;
            }

            @Override
            public boolean performAction(int id, int action, Bundle args) {
                if (action == AccessibilityNodeInfo.ACTION_CLICK && id >= 0) {
                    MainActivity.say("part " + id);
                    return true;
                }
                return false;
            }
        };
    }
}
