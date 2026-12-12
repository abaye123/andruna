package org.andruna.signin;

import android.app.Activity;
import android.content.SharedPreferences;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.text.InputType;
import android.util.Log;
import android.view.View;
import android.view.autofill.AutofillManager;
import android.widget.EditText;
import android.widget.LinearLayout;

/**
 * A sign-in form for crates/andruna-sysd/tests/passwords.rs (ADR 0208).
 * Each start is one step of the test: the form waits for a fill, says what
 * is in it, is filled in by "the user" where the step says so, and finishes;
 * then the process ends. Lines start with "signin: " and never hold a user
 * name or a password, which are made up and put together here so that the
 * APK does not hold them either.
 */
public class MainActivity extends Activity {
    private static final long FILL_WAIT_MS = 8_000;

    private final Handler mHandler = new Handler(Looper.getMainLooper());
    private EditText mUser;
    private EditText mPassword;
    private EditText mCode;
    private EditText mCard;
    private int mStep;

    private static void say(String s) {
        Log.w("SignIn", "signin: " + s);
    }

    private static String made(String reversed) {
        return new StringBuilder(reversed).reverse().toString();
    }

    private static String user(int n) {
        return n + made("gro.elpmaxe@resu.pu.edam.");
    }

    private static String password(int n) {
        return made("-terces-pu-edam") + n;
    }

    private EditText field(LinearLayout form, String hint, int type) {
        EditText e = new EditText(this);
        e.setAutofillHints(hint);
        e.setInputType(type);
        e.setSingleLine(true);
        form.addView(e, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));
        return e;
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        SharedPreferences p = getSharedPreferences("steps", MODE_PRIVATE);
        mStep = p.getInt("step", 0) + 1;
        p.edit().putInt("step", mStep).commit();

        LinearLayout form = new LinearLayout(this);
        form.setOrientation(LinearLayout.VERTICAL);
        int text = InputType.TYPE_CLASS_TEXT;
        mUser = field(form, View.AUTOFILL_HINT_USERNAME, text);
        mPassword = field(form, View.AUTOFILL_HINT_PASSWORD,
                text | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        mCode = field(form, "smsOTPCode", InputType.TYPE_CLASS_NUMBER);
        mCard = field(form, View.AUTOFILL_HINT_CREDIT_CARD_NUMBER, InputType.TYPE_CLASS_NUMBER);
        if (mStep == 4) {
            form.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS);
        }
        setContentView(form);
        mUser.requestFocus();
        AutofillManager m = getSystemService(AutofillManager.class);
        say("start " + mStep + " enabled=" + (m != null && m.isEnabled())
                + " supported=" + (m != null && m.isAutofillSupported())
                + " own=" + (m != null && m.hasEnabledAutofillServices()));
        waitForFocus();
    }

    /** The list is only over the window in front. */
    private void waitForFocus() {
        if (!hasWindowFocus()) {
            mHandler.postDelayed(this::waitForFocus, 50);
            return;
        }
        say("focused " + mStep);
        waitForFill(FILL_WAIT_MS);
    }

    private void waitForFill(long left) {
        if (mPassword.length() == 0 && left > 0) {
            mHandler.postDelayed(() -> waitForFill(left - 100), 100);
            return;
        }
        int which = 0;
        for (int i = 1; i <= 4; i++) {
            if (mPassword.getText().toString().equals(password(i))) {
                which = i;
            }
        }
        say("fields " + mStep + " user=" + mUser.getText().toString().equals(user(1))
                + " password=" + (mPassword.length() == 0 ? "empty" : which)
                + " code=" + mCode.length() + " card=" + mCard.length());
        switch (mStep) {
            case 1:
                type(1, 1);
                break;
            case 2:
                mPassword.setText(password(2));
                break;
            case 3:
                break;
            case 4:
                type(3, 3);
                break;
            default:
                type(4, 4);
                break;
        }
        mHandler.postDelayed(this::finish, 500);
    }

    private void type(int user, int password) {
        mUser.setText(user(user));
        mPassword.setText(password(password));
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        say("done " + mStep);
        // The question to save does not need this process.
        mHandler.postDelayed(() -> Process.killProcess(Process.myPid()), 1_000);
    }
}
