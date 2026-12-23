/*
 * A page's request for the camera or the microphone (ADR 0117).
 */
package org.andruna.webkit;

import android.Manifest;
import android.content.Context;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Build;
import android.os.Looper;
import android.util.Log;
import android.webkit.PermissionRequest;

import org.json.JSONObject;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.function.Consumer;

/**
 * What {@code WebChromeClient.onPermissionRequest} gets for a page's
 * {@code getUserMedia}. The host holds the page's request until the app
 * answers, once and on the UI thread. The app gives the page only what it
 * holds itself: without {@code CAMERA} or {@code RECORD_AUDIO} at the time
 * of the grant (the app may ask the user first) the request is denied.
 */
final class MediaPermission extends PermissionRequest {
    private final Context mContext;
    private final long mToken;
    private final Uri mOrigin;
    private final List<String> mResources = new ArrayList<>();
    private final Consumer<MediaPermission> mDone;
    private boolean mAnswered;
    private boolean mCanceled;

    /** {@code done} hears of the app's answer. */
    MediaPermission(Context context, JSONObject e, Consumer<MediaPermission> done) {
        mDone = done;
        mContext = context;
        mToken = e.optLong("token");
        mOrigin = Uri.parse(e.optString("origin"));
        if (e.optBoolean("video")) mResources.add(RESOURCE_VIDEO_CAPTURE);
        if (e.optBoolean("audio")) mResources.add(RESOURCE_AUDIO_CAPTURE);
    }

    long token() {
        return mToken;
    }

    @Override
    public Uri getOrigin() {
        return mOrigin;
    }

    @Override
    public String[] getResources() {
        return mResources.toArray(new String[0]);
    }

    /** Granted when {@code resources} has everything the page asked for. */
    @Override
    public void grant(String[] resources) {
        answer(Arrays.asList(resources).containsAll(mResources) && appHolds());
    }

    @Override
    public void deny() {
        answer(false);
    }

    /** The page is gone: the app's answer changes nothing any more. */
    void cancel() {
        mCanceled = true;
    }

    private boolean appHolds() {
        // An app below API 23 holds every permission from its install, and
        // the user is asked at its first capture through sysd (ADR 0134),
        // which a page's capture does not pass.
        if (mContext.getApplicationInfo().targetSdkVersion < Build.VERSION_CODES.M) {
            Log.w(HostBridge.TAG, "page capture denied: the app targets an API level below 23");
            return false;
        }
        return (!mResources.contains(RESOURCE_VIDEO_CAPTURE) || holds(Manifest.permission.CAMERA))
                && (!mResources.contains(RESOURCE_AUDIO_CAPTURE)
                        || holds(Manifest.permission.RECORD_AUDIO));
    }

    private boolean holds(String permission) {
        if (mContext.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) {
            return true;
        }
        Log.w(HostBridge.TAG, "page capture denied: the app does not hold " + permission);
        return false;
    }

    private void answer(boolean grant) {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            throw new IllegalStateException(
                    "Either grant() or deny() should be called on UI thread");
        }
        if (mAnswered) {
            throw new IllegalStateException(
                    "Either grant() or deny() has been already called.");
        }
        mAnswered = true;
        if (mCanceled) return;
        mDone.accept(this);
        JSONObject c = HostBridge.op("permission");
        Json.put(c, "token", mToken);
        Json.put(c, "grant", grant);
        HostBridge.send(c, null);
    }
}
