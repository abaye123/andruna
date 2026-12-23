package org.andruna.dragin;

import android.app.Activity;
import android.graphics.Color;
import android.os.Bundle;

/** Takes a drop's files for itself, and with it their access ends. */
public final class SecondActivity extends Activity implements Taker.Commands {
    private Taker mTaker;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mTaker = new Taker(this, "second", Color.YELLOW, true);
        setContentView(mTaker);
    }

    @Override
    protected void onResume() {
        super.onResume();
        mTaker.post(() -> mTaker.say("resumed"));
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        mTaker.say("destroyed");
    }

    @Override
    public boolean command(Taker by, String text) {
        if (text.equals("finish")) {
            finish();
        }
        return true;
    }
}
