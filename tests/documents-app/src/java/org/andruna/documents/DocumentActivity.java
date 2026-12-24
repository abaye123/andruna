package org.andruna.documents;

import android.app.ActivityManager;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.net.Uri;
import android.os.Bundle;
import android.view.KeyEvent;
import android.view.WindowInsets;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;

/** A document, named by its intent's data, as an editor opens one. */
public class DocumentActivity extends Base {
    static Intent of(Context c, String document, int flags) {
        return new Intent(Intent.ACTION_VIEW, Uri.parse("document:" + document), c,
                DocumentActivity.class)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_DOCUMENT | flags);
    }

    /** Has work that is saved when it stops, which takes a while. */
    private boolean mEdited;
    /** Takes a while to end. */
    private boolean mSlowEnd;

    @Override
    protected void onStop() {
        if (mEdited) {
            report("saving");
            android.os.SystemClock.sleep(700);
            getSharedPreferences("saved", MODE_PRIVATE).edit()
                    .putBoolean(document(), true).commit();
            report("saved");
        }
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        if (mSlowEnd) {
            report("ending");
            android.os.SystemClock.sleep(700);
        }
        super.onDestroy();
    }

    private String document() {
        return getIntent().getData().getSchemeSpecificPart();
    }

    @Override
    String name() {
        return "document " + document();
    }

    @Override
    @SuppressWarnings("deprecation")
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (document().equals("slow")) {
            // Its window is there long before its first frame.
            android.os.SystemClock.sleep(1500);
        }
        Bitmap icon = Bitmap.createBitmap(32, 32, Bitmap.Config.ARGB_8888);
        icon.eraseColor(0xff2060c0);
        setTaskDescription(new ActivityManager.TaskDescription("Document " + document(), icon));
    }

    @Override
    boolean pressed(int code) {
        switch (code) {
            case KeyEvent.KEYCODE_P:
                startActivity(new Intent(this, PageActivity.class));
                return true;
            case KeyEvent.KEYCODE_C:
                finishAndRemoveTask();
                return true;
            case KeyEvent.KEYCODE_S:
                startActivity(of(this, "slow", 0));
                return true;
            case KeyEvent.KEYCODE_U:
                mEdited = true;
                report("edited");
                return true;
            case KeyEvent.KEYCODE_Z:
                mSlowEnd = true;
                finishAndRemoveTask();
                return true;
            case KeyEvent.KEYCODE_X:
                throw new IllegalStateException("the document crashes");
            case KeyEvent.KEYCODE_H:
                // The main thread does not answer any more.
                android.os.SystemClock.sleep(60_000);
                return true;
            case KeyEvent.KEYCODE_T: {
                // A button and a text field, for a screen reader and the
                // touch keyboard.
                LinearLayout all = new LinearLayout(this);
                all.setOrientation(LinearLayout.VERTICAL);
                Button b = new Button(this);
                b.setAllCaps(false);
                b.setText("Press " + document());
                b.setOnClickListener(v -> {
                    b.setText("Pressed " + document());
                    report("pressed");
                });
                all.addView(b);
                EditText field = new EditText(this);
                field.setHint("Field " + document());
                all.addView(field);
                getWindow().getDecorView().setOnApplyWindowInsetsListener((v, insets) -> {
                    report("insets " + insets.isVisible(WindowInsets.Type.ime()) + " "
                            + insets.getInsets(WindowInsets.Type.ime()).bottom);
                    return v.onApplyWindowInsets(insets);
                });
                setContentView(all);
                field.post(() -> {
                    int[] at = new int[2];
                    field.getLocationInWindow(at);
                    report("field at " + (at[0] + field.getWidth() / 2) + " "
                            + (at[1] + field.getHeight() / 2));
                });
                return true;
            }
            case KeyEvent.KEYCODE_W: {
                WebView w = new WebView(this);
                w.setWebViewClient(new WebViewClient() {
                    @Override
                    public void onPageFinished(WebView v, String url) {
                        report("page shown");
                    }
                });
                setContentView(w);
                w.loadData("<body style='background:%23c33'>" + document(), "text/html", null);
                return true;
            }
            default:
                return false;
        }
    }
}
