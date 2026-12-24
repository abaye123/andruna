package org.andruna.keys;

import android.app.Activity;
import android.app.Dialog;
import android.app.Instrumentation;
import android.graphics.Color;
import android.opengl.GLES20;
import android.opengl.GLSurfaceView;
import android.os.Bundle;
import android.util.Log;
import android.view.InputDevice;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.InputMethodManager;
import android.widget.LinearLayout;

import java.util.Arrays;
import java.util.concurrent.Callable;

import javax.microedition.khronos.egl.EGLConfig;
import javax.microedition.khronos.opengles.GL10;

/**
 * The key test app (crates/andruna-sysd/tests/window_keys.rs): an activity
 * without any text editor, as a game is. A GLSurfaceView that draws
 * continuously fills the top half and has the view focus from the start; a
 * plain View fills the bottom half. Keys pressed:
 *
 * <pre>
 * V   the plain View takes the view focus
 * G   the GLSurfaceView takes it
 * D   a dialog opens (a window of its own, ADR 0108)
 * X   in the dialog: it closes
 * </pre>
 *
 * Reported in the log at warning level (the level sysd's log of the app's
 * output keeps), one line each, prefixed "keys: ":
 *
 * <pre>
 * resumed
 * drawn                    the GLSurfaceView's first frame
 * window-focus &lt;0|1&gt;       the activity's window
 * dialog-focus &lt;0|1&gt;       the dialog's window
 * &lt;gl|view|dialog&gt; &lt;code&gt;  a key down in that view (no repeats)
 * </pre>
 *
 * Before the first of them, what the app is told about the input devices
 * and the input methods ({@link #askInput}), one line each.
 */
public class MainActivity extends Activity {
    private GLSurfaceView mGl;
    private View mView;

    static void report(String line) {
        Log.w("Keys", "keys: " + line);
    }

    private static void ask(String name, Callable<Object> question) {
        String answer;
        try {
            answer = String.valueOf(question.call());
        } catch (Exception e) {
            answer = "threw " + e.getClass().getSimpleName();
        }
        report(name + " " + answer);
    }

    /** Back, Enter and a game controller's A of {@code source}'s device. */
    private static String deviceKeys(int source) {
        for (int id : InputDevice.getDeviceIds()) {
            InputDevice d = InputDevice.getDevice(id);
            if (id >= 0 && d.supportsSource(source)) {
                return Arrays.toString(d.hasKeys(KeyEvent.KEYCODE_BACK, KeyEvent.KEYCODE_ENTER,
                        KeyEvent.KEYCODE_BUTTON_A)) + " Q=" + d.getKeyCodeForKeyLocation(
                        KeyEvent.KEYCODE_Q) + " vibrators="
                        + d.getVibratorManager().getVibratorIds().length + " lights="
                        + d.getLightsManager().getLights().size();
            }
        }
        return "missing";
    }

    /** What libraries and games ask before they use a key or a keyboard. */
    private void askInput() {
        ask("back-key", () -> KeyCharacterMap.deviceHasKey(KeyEvent.KEYCODE_BACK));
        ask("keyboard", () -> deviceKeys(InputDevice.SOURCE_KEYBOARD));
        ask("mouse", () -> deviceKeys(InputDevice.SOURCE_MOUSE));
        InputMethodManager imm = getSystemService(InputMethodManager.class);
        ask("input-methods", () -> imm.getInputMethodList().size() + " enabled "
                + imm.getEnabledInputMethodList().size() + " subtypes "
                + imm.getEnabledInputMethodSubtypeList(null, true).size() + " current "
                + imm.getCurrentInputMethodSubtype() + " last "
                + imm.getLastInputMethodSubtype() + " pen "
                + imm.isStylusHandwritingAvailable());
        ask("picker", () -> {
            imm.showInputMethodPicker();
            return "asked";
        });
        // An app may not wait for its own key on its main thread.
        Thread t = new Thread(() -> ask("own-key", () -> {
            new Instrumentation().sendKeyDownUpSync(KeyEvent.KEYCODE_F12);
            return "sent";
        }));
        t.start();
        try {
            t.join(10000);
        } catch (InterruptedException e) {
            report("own-key interrupted");
        }
    }

    private boolean onKey(String where, int code, KeyEvent e) {
        if (e.getAction() != KeyEvent.ACTION_DOWN || e.getRepeatCount() != 0) {
            return false;
        }
        report(where + " " + code);
        switch (code) {
            case KeyEvent.KEYCODE_V:
                return mView.requestFocus();
            case KeyEvent.KEYCODE_G:
                return mGl.requestFocus();
            case KeyEvent.KEYCODE_D:
                showDialog();
                return true;
            default:
                return false;
        }
    }

    private void showDialog() {
        Dialog d = new Dialog(this);
        View v = new View(this) {
            @Override
            public void onWindowFocusChanged(boolean hasFocus) {
                super.onWindowFocusChanged(hasFocus);
                report("dialog-focus " + (hasFocus ? 1 : 0));
            }
        };
        v.setBackgroundColor(Color.YELLOW);
        v.setMinimumHeight(200);
        v.setMinimumWidth(200);
        v.setFocusable(true);
        v.setFocusableInTouchMode(true);
        v.setOnKeyListener((view, code, e) -> {
            boolean handled = onKey("dialog", code, e);
            if (code == KeyEvent.KEYCODE_X && e.getAction() == KeyEvent.ACTION_DOWN) {
                d.dismiss();
                return true;
            }
            return handled;
        });
        d.setContentView(v, new android.view.ViewGroup.LayoutParams(400, 300));
        v.requestFocus();
        d.show();
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        askInput();
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);

        mGl = new GLSurfaceView(this);
        mGl.setEGLContextClientVersion(2);
        mGl.setRenderer(new GLSurfaceView.Renderer() {
            private int mFrames;

            @Override
            public void onSurfaceCreated(GL10 gl, EGLConfig config) {}

            @Override
            public void onSurfaceChanged(GL10 gl, int width, int height) {
                GLES20.glViewport(0, 0, width, height);
            }

            @Override
            public void onDrawFrame(GL10 gl) {
                GLES20.glClearColor((mFrames % 60) / 60f, 0.4f, 0.4f, 1f);
                GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT);
                if (mFrames++ == 0) {
                    report("drawn");
                }
            }
        });
        mGl.setFocusable(true);
        mGl.setFocusableInTouchMode(true);
        mGl.setOnKeyListener((v, code, e) -> onKey("gl", code, e));
        LinearLayout.LayoutParams half = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f);
        root.addView(mGl, half);

        mView = new View(this);
        mView.setBackgroundColor(0xFF00897B);
        mView.setFocusable(true);
        mView.setFocusableInTouchMode(true);
        mView.setOnKeyListener((v, code, e) -> onKey("view", code, e));
        root.addView(mView, new LinearLayout.LayoutParams(half));
        setContentView(root);
        mGl.requestFocus();
    }

    @Override
    protected void onResume() {
        super.onResume();
        mGl.onResume();
        report("resumed");
    }

    @Override
    protected void onPause() {
        mGl.onPause();
        super.onPause();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        report("window-focus " + (hasFocus ? 1 : 0));
    }
}
