package org.andruna.links;

import android.content.Intent;
import android.os.Bundle;

/** Hands the redirect to the activity that opened the browser, and goes. */
public final class RedirectActivity extends Base {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        startActivity(new Intent(this, SigninActivity.class)
                .setData(getIntent().getData())
                .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP | Intent.FLAG_ACTIVITY_SINGLE_TOP));
        finish();
    }
}
