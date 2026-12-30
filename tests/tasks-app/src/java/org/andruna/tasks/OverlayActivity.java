package org.andruna.tasks;

import android.os.Bundle;
import android.view.View;
import android.view.ViewGroup;

/**
 * A translucent screen: the one below it stays visible. It draws a magenta
 * band at its top and nothing below it.
 */
public final class OverlayActivity extends Base {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View band = ((ViewGroup) findViewById(android.R.id.content)).getChildAt(0);
        band.setBackgroundColor(0xffff00ff);
        ViewGroup.LayoutParams p = band.getLayoutParams();
        p.height = 200;
        band.setLayoutParams(p);
    }
}
