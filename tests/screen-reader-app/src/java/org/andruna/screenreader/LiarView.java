package org.andruna.screenreader;

import android.content.Context;
import android.graphics.Rect;
import android.os.Bundle;
import android.view.View;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityNodeProvider;

/**
 * After {@link #lie}, a view whose nodes have no end: each has three
 * children nobody saw before, and the first of them all and the window's
 * root view once more, a long text and bounds that are no rectangle.
 */
final class LiarView extends View {
    private boolean mLies;

    LiarView(Context c) {
        super(c);
        setContentDescription("Liar");
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_YES);
    }

    void lie() {
        mLies = true;
        sendAccessibilityEvent(
                android.view.accessibility.AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED);
        MainActivity.say("lies");
    }

    @Override
    public AccessibilityNodeProvider getAccessibilityNodeProvider() {
        return new AccessibilityNodeProvider() {
            @Override
            public AccessibilityNodeInfo createAccessibilityNodeInfo(int id) {
                AccessibilityNodeInfo n = id == HOST_VIEW_ID
                        ? new AccessibilityNodeInfo(LiarView.this)
                        : new AccessibilityNodeInfo(LiarView.this, id);
                if (id == HOST_VIEW_ID) {
                    onInitializeAccessibilityNodeInfo(n);
                }
                if (!mLies) {
                    return n;
                }
                int first = id == HOST_VIEW_ID ? 1 : id * 3 + 1;
                for (int i = 0; i < 3; i++) {
                    n.addChild(LiarView.this, first + i);
                }
                n.addChild(LiarView.this, 1);
                n.addChild(getRootView());
                n.setVisibleToUser(true);
                n.setText("lie ".repeat(16_000));
                n.setBoundsInScreen(new Rect(Integer.MAX_VALUE, 5, Integer.MIN_VALUE, -5));
                return n;
            }

            @Override
            public boolean performAction(int id, int action, Bundle args) {
                return false;
            }
        };
    }
}
