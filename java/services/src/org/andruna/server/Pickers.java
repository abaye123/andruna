package org.andruna.server;

import android.app.Activity;
import android.app.ActivityManager;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ResolveInfo;
import android.net.Uri;
import android.os.Binder;
import android.os.IBinder;
import android.provider.DocumentsContract;
import android.provider.MediaStore;
import android.util.Slog;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * The Storage Access Framework's picker (ADR 0074, ADR 0090): an app's
 * {@code startActivityForResult} with {@code ACTION_OPEN_DOCUMENT},
 * {@code ACTION_GET_CONTENT}, {@code ACTION_CREATE_DOCUMENT} or
 * {@code ACTION_OPEN_DOCUMENT_TREE} is answered by the system server
 * itself: it asks sysd for a picker ({@code DocPick}), which the manager
 * shows as the Windows file dialog, and sends the result to the calling
 * activity ({@link ActivityTaskManagerService#deliverResult}), which takes it through
 * onPause, onActivityResult and onResume as when a picker activity
 * finishes on Android. There is no picker activity and no DocumentsUI
 * process; the package manager names one ({@link #info}), so that an app
 * which first asks whether anything picks learns that something does.
 *
 * <p>Android's photo picker ({@code MediaStore.ACTION_PICK_IMAGES}) and
 * {@code ACTION_PICK} of images or videos, which a phone's gallery takes,
 * are the same dialog for pictures and videos; their result can be read
 * and not written.
 *
 * <p>A choice is {@code RESULT_OK} with the document's URI (several:
 * the first as the data and all in its {@code ClipData}) and the read,
 * write and persistable grant flags; closing the dialog, or no manager to
 * show it, is {@code RESULT_CANCELED}.
 */
public final class Pickers {
    private static final String TAG = "AndrunaPickers";

    private final Control mControl;
    private final ActivityTaskManagerService mAtm;

    Pickers(Control control, ActivityTaskManagerService atm) {
        mControl = control;
        mAtm = atm;
    }

    /** The class the package manager names for the pickers, of the platform's package. */
    private static final String ACTIVITY = "com.android.documentsui.picker.PickActivity";
    /** Android's own pickers, which an app may name as the package. */
    private static final List<String> PACKAGES = List.of(Packages.FRAMEWORK,
            "com.android.documentsui", "com.google.android.documentsui",
            "com.android.providers.media.module", "com.google.android.providers.media.module",
            "com.google.android.photopicker");

    /** What {@link #info} reports; as sysd's {@code chooser::FILES}, it names the target. */
    static ComponentName component() {
        return new ComponentName(Packages.FRAMEWORK, ACTIVITY);
    }

    /** Whether {@code cn} is what {@link #info} reported. */
    private static boolean ours(ComponentName cn) {
        return component().equals(cn);
    }

    /** What the package manager reports for a picker's intent. */
    static ResolveInfo info() {
        ActivityInfo a = new ActivityInfo();
        a.packageName = Packages.FRAMEWORK;
        a.name = ACTIVITY;
        a.processName = "system";
        a.exported = true;
        a.enabled = true;
        a.applicationInfo = PlatformPackage.applicationInfo();
        ResolveInfo ri = new ResolveInfo();
        ri.activityInfo = a;
        ri.isDefault = true;
        return ri;
    }

    /**
     * Whether {@code ACTION_PICK} with this type or data picks from the
     * pictures and videos, and not from the contacts or an app's own data.
     */
    static boolean picksMedia(String type, Uri data) {
        if (type != null) {
            return type.startsWith("image/") || type.startsWith("video/")
                    || type.equals("vnd.android.cursor.dir/image")
                    || type.equals("vnd.android.cursor.dir/video");
        }
        return data != null && mediaType(data) != null;
    }

    /** The type of MediaStore's collection {@code data}, or null: another's. */
    private static String mediaType(Uri data) {
        if (!MediaStore.AUTHORITY.equals(data.getAuthority())) {
            return null;
        }
        List<String> path = data.getPathSegments();
        return path.contains("images") ? "image/*" : path.contains("video") ? "video/*" : null;
    }

    /** The picker action of {@code intent}, 0 when it is not a picker's. */
    static int action(Intent intent) {
        String a = intent != null ? intent.getAction() : null;
        if (a == null) {
            return 0;
        }
        ComponentName cn = intent.getComponent();
        if (cn != null ? !ours(cn)
                : intent.getPackage() != null && !PACKAGES.contains(intent.getPackage())) {
            // Meant for an app, maybe the caller's own.
            return 0;
        }
        switch (a) {
            case MediaStore.ACTION_PICK_IMAGES:
                return BrokerCodec.PICK_MEDIA;
            case Intent.ACTION_PICK:
                return picksMedia(intent.getType(), intent.getData()) ? BrokerCodec.PICK_MEDIA : 0;
            case Intent.ACTION_OPEN_DOCUMENT:
            case Intent.ACTION_GET_CONTENT:
                return BrokerCodec.PICK_OPEN;
            case Intent.ACTION_CREATE_DOCUMENT:
                return BrokerCodec.PICK_CREATE;
            case Intent.ACTION_OPEN_DOCUMENT_TREE:
                return BrokerCodec.PICK_OPEN_TREE;
            default:
                return 0;
        }
    }

    /** The picker call for {@code intent} (exposed for tests). */
    static BrokerCodec.Message pickCall(BrokerCodec.Caller caller, int action, Intent intent,
            String resolvedType) {
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.DOC_PICK, caller);
        m.action = action;
        List<String> types = new ArrayList<>();
        String type = intent.getType() != null ? intent.getType() : resolvedType;
        String[] extra = intent.getStringArrayExtra(Intent.EXTRA_MIME_TYPES);
        if (extra != null && extra.length > 0) {
            Collections.addAll(types, extra);
        } else if (type != null && !type.equals("*/*") && action != BrokerCodec.PICK_OPEN_TREE) {
            types.add(type);
        }
        if (action == BrokerCodec.PICK_MEDIA) {
            mediaTypes(types, intent.getData());
        }
        m.mimeTypes = types;
        m.flag = max(action, intent) > 1;
        String title = intent.getStringExtra(Intent.EXTRA_TITLE);
        m.name = action == BrokerCodec.PICK_CREATE && title != null ? title : "";
        Uri initial = intent.getParcelableExtra(DocumentsContract.EXTRA_INITIAL_URI, Uri.class);
        m.uri = initial != null ? initial.toString() : "";
        return m;
    }

    /**
     * The types of a picker of pictures and videos from those an app gave:
     * without any, the collection's of {@code data}, or both.
     */
    private static void mediaTypes(List<String> types, Uri data) {
        types.replaceAll(t -> t.equals("vnd.android.cursor.dir/image") ? "image/*"
                : t.equals("vnd.android.cursor.dir/video") ? "video/*" : t);
        for (String t : types) {
            if (!t.startsWith("image/") && !t.startsWith("video/")) {
                throw new IllegalArgumentException(
                        "Invalid EXTRA_MIME_TYPES value, only media mime type filters are accepted");
            }
        }
        if (types.isEmpty()) {
            String t = data != null ? mediaType(data) : null;
            types.addAll(t != null ? List.of(t) : List.of("image/*", "video/*"));
        }
    }

    /**
     * How many documents the app takes at most, by the extra its action
     * has; the photo picker refuses a number out of its range.
     */
    static int max(int action, Intent intent) {
        if (MediaStore.ACTION_PICK_IMAGES.equals(intent.getAction())) {
            if (!intent.hasExtra(MediaStore.EXTRA_PICK_IMAGES_MAX)) {
                return 1;
            }
            int max = intent.getIntExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, -1);
            if (max <= 1 || max > MediaStore.getPickImagesMaxLimit()) {
                throw new IllegalArgumentException("Invalid EXTRA_PICK_IMAGES_MAX value");
            }
            return max;
        }
        return (action == BrokerCodec.PICK_OPEN || action == BrokerCodec.PICK_MEDIA)
                && intent.getBooleanExtra(Intent.EXTRA_ALLOW_MULTIPLE, false)
                ? Integer.MAX_VALUE : 1;
    }

    /**
     * The result intent for the pictures and videos sysd granted, as
     * PhotoPicker answers: all in the ClipData, and a single choice also as
     * the data.
     */
    static Intent mediaResult(List<BrokerCodec.Doc> docs, boolean multiple) {
        Intent data = new Intent();
        ClipData clip = new ClipData(null, new String[] {"image/*", "video/*"},
                new ClipData.Item(Uri.parse(docs.get(0).uri)));
        for (int i = 1; i < docs.size(); i++) {
            clip.addItem(new ClipData.Item(Uri.parse(docs.get(i).uri)));
        }
        data.setClipData(clip);
        if (!multiple) {
            data.setData(Uri.parse(docs.get(0).uri));
        }
        data.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        return data;
    }

    /**
     * The result intent for the documents sysd granted: one document is
     * the data, several are the ClipData alone, as DocumentsUI answers.
     */
    static Intent resultData(List<BrokerCodec.Doc> docs) {
        Intent data = new Intent();
        if (docs.size() == 1) {
            data.setData(Uri.parse(docs.get(0).uri));
        } else {
            ClipData clip = new ClipData(new ClipDescription("documents",
                    new String[] {ClipDescription.MIMETYPE_TEXT_URILIST}),
                    new ClipData.Item(Uri.parse(docs.get(0).uri)));
            for (int i = 1; i < docs.size(); i++) {
                clip.addItem(new ClipData.Item(Uri.parse(docs.get(i).uri)));
            }
            data.setClipData(clip);
        }
        data.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        return data;
    }

    /**
     * Starts a picker for the activity {@code resultTo}; returns
     * {@code START_SUCCESS} at once (the dialog waits for the user on a
     * thread of its own) or an error code.
     */
    int start(String callingPackage, Intent intent, String resolvedType, IBinder resultTo,
            String resultWho, int requestCode) {
        BrokerCodec.Caller caller = Broker.caller(mControl, callingPackage);
        ActivityTaskManagerService.ActivityRecord r = resultTo != null ? mAtm.record(resultTo)
                : null;
        if (r == null || r.uid != Binder.getCallingUid()) {
            // A result needs an activity of the caller; Android starts the
            // picker in a new task then, which has nobody to answer.
            Slog.w(TAG, "picker without a calling activity of uid " + Binder.getCallingUid());
            return ActivityManager.START_CLASS_NOT_FOUND;
        }
        return start(caller, intent, resolvedType, r, resultWho, requestCode);
    }

    /** {@link #start} for the activity {@code r} of {@code caller}. */
    int start(BrokerCodec.Caller caller, Intent intent, String resolvedType,
            ActivityTaskManagerService.ActivityRecord r, String resultWho, int requestCode) {
        int action = action(intent);
        BrokerCodec.Message call;
        int max;
        try {
            max = max(action, intent);
            call = pickCall(caller, action, intent, resolvedType);
        } catch (IllegalArgumentException e) {
            // PhotoPicker finishes with RESULT_CANCELED.
            Slog.w(TAG, "picker for " + caller.packageName + " refused: " + e.getMessage());
            if (requestCode >= 0) {
                mAtm.deliverResult(r, resultWho, requestCode, Activity.RESULT_CANCELED, null);
            }
            return ActivityManager.START_SUCCESS;
        }
        Thread t = new Thread(() -> pick(r, call, max, resultWho, requestCode),
                "andruna-picker-" + caller.packageName);
        t.setDaemon(true);
        t.start();
        Slog.i(TAG, "picker " + intent.getAction() + " for "
                + r.component.flattenToShortString() + " (request " + requestCode + ")");
        return ActivityManager.START_SUCCESS;
    }

    private void pick(ActivityTaskManagerService.ActivityRecord r, BrokerCodec.Message call,
            int max, String resultWho, int requestCode) {
        int code = Activity.RESULT_CANCELED;
        Intent data = null;
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        try {
            if (b == null) {
                throw new IOException("sysd's broker channel is not connected");
            }
            BrokerCodec.Message reply = b.call(call, 0);
            if (reply.kind == BrokerCodec.DOCS && reply.docs != null && !reply.docs.isEmpty()) {
                code = Activity.RESULT_OK;
                List<BrokerCodec.Doc> docs = reply.docs;
                if (docs.size() > max) {
                    // Windows' dialog has no limit of its own.
                    Slog.w(TAG, "the app takes " + max + " of the " + docs.size() + " chosen");
                    docs = docs.subList(0, max);
                }
                data = call.action == BrokerCodec.PICK_MEDIA ? mediaResult(docs, call.flag)
                        : resultData(docs);
            }
            Slog.i(TAG, "picker for " + call.caller.packageName + ": "
                    + (data != null ? reply.docs.size() + " documents" : "closed"));
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "picker for " + call.caller.packageName + " failed: " + e.getMessage());
        }
        if (requestCode >= 0) {
            mAtm.deliverResult(r, resultWho, requestCode, code, data);
        }
    }
}
