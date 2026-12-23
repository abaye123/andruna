package org.andruna.dragin;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.Context;
import android.net.Uri;
import android.util.Log;
import android.view.DragAndDropPermissions;
import android.view.DragEvent;
import android.view.View;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;

/** A view that takes drags, or refuses them, and says what it hears. */
final class Taker extends View implements View.OnDragListener {
    private final Activity mActivity;
    private final String mName;
    private final boolean mTakes;
    private boolean mMoved;

    /** The permissions and addresses of the last drop with files. */
    static DragAndDropPermissions sPermissions;
    static final List<Uri> sUris = new ArrayList<>();

    Taker(Activity a, String name, int color, boolean takes) {
        super(a);
        mActivity = a;
        mName = name;
        mTakes = takes;
        setBackgroundColor(color);
        setOnDragListener(this);
    }

    void say(String what) {
        Log.w("DragIn", "drag-in: " + mName + " " + what);
    }

    static String read(Context c, Uri uri) {
        try (InputStream in = c.getContentResolver().openInputStream(uri)) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] b = new byte[4096];
            for (int n; (n = in.read(b)) > 0; ) {
                out.write(b, 0, n);
            }
            return "\"" + new String(out.toByteArray(), StandardCharsets.UTF_8) + "\"";
        } catch (SecurityException e) {
            return "denied";
        } catch (Exception e) {
            return e.toString();
        }
    }

    private static String write(Context c, Uri uri) {
        try (OutputStream out = c.getContentResolver().openOutputStream(uri, "wt")) {
            out.write(0);
            return "written";
        } catch (SecurityException e) {
            return "denied";
        } catch (Exception e) {
            return e.toString();
        }
    }

    private static String types(ClipDescription d) {
        if (d == null) {
            return "none";
        }
        StringBuilder s = new StringBuilder();
        for (int i = 0; i < d.getMimeTypeCount(); i++) {
            s.append(i > 0 ? "," : "").append(d.getMimeType(i));
        }
        return s + (d.getLabel() == null || d.getLabel().length() == 0 ? "" : " LABEL");
    }

    @Override
    public boolean onDrag(View v, DragEvent e) {
        switch (e.getAction()) {
            case DragEvent.ACTION_DRAG_STARTED:
                mMoved = false;
                say("started " + types(e.getClipDescription()) + " data="
                        + (e.getClipData() != null));
                return mTakes;
            case DragEvent.ACTION_DRAG_ENTERED:
                say("entered");
                return true;
            case DragEvent.ACTION_DRAG_LOCATION:
                if (!mMoved) {
                    mMoved = true;
                    say("at " + (int) e.getX() + "," + (int) e.getY() + " data="
                            + (e.getClipData() != null));
                }
                return true;
            case DragEvent.ACTION_DRAG_EXITED:
                say("exited");
                return true;
            case DragEvent.ACTION_DROP:
                return drop(e);
            case DragEvent.ACTION_DRAG_ENDED:
                say("ended " + e.getResult());
                return true;
            default:
                say("action " + e.getAction());
                return false;
        }
    }

    private boolean drop(DragEvent e) {
        ClipData clip = e.getClipData();
        ClipData.Item first = clip.getItemAt(0);
        say("drop items=" + clip.getItemCount() + " at " + (int) e.getX() + ","
                + (int) e.getY());
        if (first.getUri() == null) {
            String text = String.valueOf(first.getText());
            say("text " + text + " html=" + first.getHtmlText());
            return ((Commands) mActivity).command(this, text);
        }
        sUris.clear();
        for (int i = 0; i < clip.getItemCount(); i++) {
            sUris.add(clip.getItemAt(i).getUri());
        }
        Uri uri = sUris.get(0);
        say("before " + read(mActivity, uri));
        sPermissions = mActivity.requestDragAndDropPermissions(e);
        say("permissions " + (sPermissions != null));
        for (Uri u : sUris) {
            say("file " + mActivity.getContentResolver().getType(u) + " "
                    + read(mActivity, u));
        }
        say("write " + write(mActivity, uri));
        try {
            mActivity.getContentResolver().takePersistableUriPermission(uri, 1);
            say("persisted");
        } catch (SecurityException x) {
            say("persist denied");
        }
        say("address " + uri);
        return true;
    }

    /** What a dropped text makes the app do. */
    interface Commands {
        boolean command(Taker by, String text);
    }
}
