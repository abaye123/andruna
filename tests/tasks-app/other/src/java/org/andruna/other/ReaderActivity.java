package org.andruna.other;

import android.content.Intent;
import android.os.Bundle;

/**
 * A screen that reads the note its intents point at, and answers with one
 * of this app's when F is pressed.
 */
public final class ReaderActivity extends AnswerActivity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        report("reads " + NotesProvider.read(this, getIntent().getData()));
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        report("new reads " + NotesProvider.read(this, intent.getData()));
    }

    @Override
    Intent answer() {
        return super.answer().setData(NotesProvider.note("reply"))
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
    }
}
