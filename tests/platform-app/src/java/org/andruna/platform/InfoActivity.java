package org.andruna.platform;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;

/**
 * The app's MAIN/INFO activity, which a launch by package opens before the
 * MAIN/LAUNCHER one (getLaunchIntentForPackage): it says so and opens
 * {@link MainActivity}, which runs the steps.
 */
public class InfoActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        MainActivity.report("opened InfoActivity info "
                + getIntent().hasCategory(Intent.CATEGORY_INFO));
        startActivity(new Intent(this, MainActivity.class));
        finish();
    }
}
