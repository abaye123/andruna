package org.andruna.tasks;

import android.content.Intent;
import android.os.Bundle;

/** The launcher activity: starts the home screen and finishes at once. */
public final class SplashActivity extends Base {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        startActivity(new Intent(this, HomeActivity.class));
        finish();
    }
}
