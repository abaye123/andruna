package org.andruna.tasks;

import android.content.Intent;
import android.os.Bundle;

/** A second screen with a result for the one that asked for it. */
public final class DetailActivity extends Base {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setResult(7, new Intent().putExtra("from", "detail"));
    }
}
