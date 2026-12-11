package org.andruna.window;

import android.app.Activity;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.graphics.SurfaceTexture;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLSurface;
import android.opengl.GLES20;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.TextureView;
import android.widget.LinearLayout;

import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * window_textures.apk: TextureViews that are drawn once. Each round fills
 * the window with a grid of new ones; a thread clears each through EGL14,
 * swaps once and destroys its surface, after a delay that differs between
 * the cells, so that the producer leaves at every point of the frame in
 * which HWUI takes the buffer. The finished round reports "round n drawn"
 * and stays on screen for a moment, then reports the cells whose layer does
 * not have the frame.
 *
 * crates/andruna-sysd/tests/texture_frames.rs reads the reports.
 */
public class TexturesActivity extends Activity {
    private static final int COLUMNS = 8;
    private static final int ROWS = 6;
    private static final int ROUNDS = 10;
    /** How long a round stays on screen. */
    private static final long SHOWN_MS = 1200;
    /** Between two cells' delays; the last one waits 24 ms. */
    private static final long DELAY_STEP_NS = 500_000;
    private static final int BACKGROUND = 0xFF00897B;
    private static final int COLOR = 0xFF4CAF50;

    private final Handler mMain = new Handler(Looper.getMainLooper());
    private final ExecutorService mThreads = Executors.newFixedThreadPool(6);
    private final TextureView[] mViews = new TextureView[COLUMNS * ROWS];
    /** How often each cell's onSurfaceTextureUpdated was called. */
    private final int[] mUpdates = new int[COLUMNS * ROWS];
    private int mRound;
    private int mDrawn;

    private static void report(String what) {
        // A warning, so it reaches sysd's log at the default priority.
        Log.w("WindowActivity", "textures: " + what);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        round();
    }

    private void round() {
        mDrawn = 0;
        LinearLayout grid = new LinearLayout(this);
        grid.setOrientation(LinearLayout.VERTICAL);
        grid.setBackgroundColor(BACKGROUND);
        for (int y = 0; y < ROWS; y++) {
            LinearLayout row = new LinearLayout(this);
            for (int x = 0; x < COLUMNS; x++) {
                row.addView(cell(y * COLUMNS + x), new LinearLayout.LayoutParams(0,
                        LinearLayout.LayoutParams.MATCH_PARENT, 1f));
            }
            grid.addView(row, new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f));
        }
        setContentView(grid);
    }

    private TextureView cell(int i) {
        TextureView view = new TextureView(this);
        mViews[i] = view;
        mUpdates[i] = 0;
        view.setOpaque(false);
        view.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
            @Override
            public void onSurfaceTextureAvailable(SurfaceTexture st, int width, int height) {
                mThreads.execute(() -> {
                    String failed = draw(st, i * DELAY_STEP_NS);
                    mMain.post(() -> drawn(failed));
                });
            }

            @Override
            public void onSurfaceTextureSizeChanged(SurfaceTexture st, int width, int height) {}

            @Override
            public boolean onSurfaceTextureDestroyed(SurfaceTexture st) {
                return true;
            }

            @Override
            public void onSurfaceTextureUpdated(SurfaceTexture st) {
                mUpdates[i]++;
            }
        });
        return view;
    }

    private void drawn(String failed) {
        if (failed != null) {
            report("failed: " + failed);
        }
        if (++mDrawn == mViews.length) {
            mMain.postDelayed(() -> report("round " + mRound + " drawn"), 300);
            mMain.postDelayed(this::check, 300 + SHOWN_MS);
        }
    }

    private void check() {
        // Each layer without its frame, with the number of its updates.
        StringBuilder missing = new StringBuilder();
        int count = 0;
        for (int i = 0; i < mViews.length; i++) {
            Bitmap b = mViews[i].getBitmap(8, 8);
            if (b == null || b.getPixel(4, 4) != COLOR) {
                count++;
                missing.append(' ').append(i).append('(').append(mUpdates[i]).append(')');
            }
        }
        report("layers " + mRound + " missing " + count + missing);
        if (++mRound < ROUNDS) {
            round();
        } else {
            report("ready");
        }
    }

    /** Clears {@code st} once and lets go of it; what failed, or null. */
    private static String draw(SurfaceTexture st, long delayNs) {
        EGLDisplay dpy = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
        int[] version = new int[2];
        EGL14.eglInitialize(dpy, version, 0, version, 1);
        int[] attribs = {EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8,
                EGL14.EGL_ALPHA_SIZE, 8, EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
                EGL14.EGL_SURFACE_TYPE, EGL14.EGL_WINDOW_BIT, EGL14.EGL_NONE};
        EGLConfig[] configs = new EGLConfig[1];
        int[] count = new int[1];
        EGL14.eglChooseConfig(dpy, attribs, 0, configs, 0, 1, count, 0);
        EGLContext ctx = EGL14.eglCreateContext(dpy, configs[0], EGL14.EGL_NO_CONTEXT,
                new int[] {EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE}, 0);
        EGLSurface surface = EGL14.eglCreateWindowSurface(dpy, configs[0], st,
                new int[] {EGL14.EGL_NONE}, 0);
        if (!EGL14.eglMakeCurrent(dpy, surface, surface, ctx)) {
            return "eglMakeCurrent 0x" + Integer.toHexString(EGL14.eglGetError());
        }
        GLES20.glClearColor(Color.red(COLOR) / 255f, Color.green(COLOR) / 255f,
                Color.blue(COLOR) / 255f, 1f);
        GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT);
        boolean swapped = EGL14.eglSwapBuffers(dpy, surface);
        int error = EGL14.eglGetError();
        for (long end = System.nanoTime() + delayNs; System.nanoTime() < end; ) {
            Thread.yield();
        }
        EGL14.eglMakeCurrent(dpy, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE,
                EGL14.EGL_NO_CONTEXT);
        EGL14.eglDestroySurface(dpy, surface);
        EGL14.eglDestroyContext(dpy, ctx);
        return swapped ? null : "eglSwapBuffers 0x" + Integer.toHexString(error);
    }
}
