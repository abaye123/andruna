package org.andruna.leftopen;

import android.app.Activity;
import android.os.Bundle;
import android.view.View;
import android.view.autofill.AutofillManager;
import android.widget.EditText;

import java.util.concurrent.CountDownLatch;

/**
 * A form that nobody finishes or cancels: the activity is made anew without
 * its saved state, so the new one does not know of it.
 */
public class FormActivity extends Activity {
    static final CountDownLatch sGone = new CountDownLatch(1);

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (state != null) {
            View empty = new View(this);
            setContentView(empty);
            empty.postDelayed(this::finish, 500);
            return;
        }
        EditText password = new EditText(this);
        password.setAutofillHints(View.AUTOFILL_HINT_PASSWORD);
        setContentView(password);
        password.requestFocus();
        password.postDelayed(() -> {
            getSystemService(AutofillManager.class).requestAutofill(password);
            password.setText("made-up");
        }, 500);
        password.postDelayed(this::recreate, 2_000);
    }

    @Override
    protected void onSaveInstanceState(Bundle out) {
        // Without super: the form's number is not in it.
        out.putBoolean("again", true);
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        if (isFinishing()) {
            sGone.countDown();
        }
    }
}
