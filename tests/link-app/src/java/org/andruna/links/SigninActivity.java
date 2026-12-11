package org.andruna.links;

import android.content.Intent;

/** Waits under the browser for the redirect, then answers its caller. */
public final class SigninActivity extends Base {
    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setResult(RESULT_OK, new Intent().setData(intent.getData()));
        finish();
    }
}
