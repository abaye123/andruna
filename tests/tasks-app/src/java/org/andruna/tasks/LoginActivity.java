package org.andruna.tasks;

import android.content.Intent;
import android.os.Bundle;

/** A screen in the middle of the stack that starts the next and finishes. */
public final class LoginActivity extends Base {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        startActivity(new Intent(this, DetailActivity.class));
        finish();
    }
}
