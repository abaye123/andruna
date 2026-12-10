package org.andruna.server;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.ResultInfo;
import android.app.servertransaction.ActivityResultItem;
import android.app.servertransaction.ClientTransaction;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.Intent;
import android.net.Uri;
import android.os.Binder;
import android.os.IBinder;
import android.os.RemoteException;
import android.provider.DocumentsContract;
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
 * activity ({@code ActivityResultItem}), which takes it through
 * onPause, onActivityResult and onResume as when a picker activity
 * finishes on Android. There is no picker activity and no DocumentsUI
 * process.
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

    /** The picker action of {@code intent}, 0 when it is not a picker's. */
    static int action(Intent intent) {
        String a = intent != null ? intent.getAction() : null;
        if (a == null) {
            return 0;
        }
        switch (a) {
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
        m.mimeTypes = types;
        m.flag = action == BrokerCodec.PICK_OPEN
                && intent.getBooleanExtra(Intent.EXTRA_ALLOW_MULTIPLE, false);
        String title = intent.getStringExtra(Intent.EXTRA_TITLE);
        m.name = action == BrokerCodec.PICK_CREATE && title != null ? title : "";
        Uri initial = intent.getParcelableExtra(DocumentsContract.EXTRA_INITIAL_URI, Uri.class);
        m.uri = initial != null ? initial.toString() : "";
        return m;
    }

    /** The result intent for the documents sysd granted. */
    static Intent resultData(List<BrokerCodec.Doc> docs) {
        Intent data = new Intent();
        data.setData(Uri.parse(docs.get(0).uri));
        if (docs.size() > 1) {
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
        int action = action(intent);
        BrokerCodec.Caller caller = Broker.caller(mControl, callingPackage);
        ActivityTaskManagerService.ActivityRecord r = resultTo != null ? mAtm.record(resultTo)
                : null;
        if (r == null || r.uid != Binder.getCallingUid()) {
            // A result needs an activity of the caller; Android starts the
            // picker in a new task then, which has nobody to answer.
            Slog.w(TAG, "picker without a calling activity of uid " + Binder.getCallingUid());
            return ActivityManager.START_CLASS_NOT_FOUND;
        }
        BrokerCodec.Message call = pickCall(caller, action, intent, resolvedType);
        Thread t = new Thread(() -> pick(r, call, resultWho, requestCode),
                "andruna-picker-" + caller.packageName);
        t.setDaemon(true);
        t.start();
        Slog.i(TAG, "picker " + intent.getAction() + " for "
                + r.component.flattenToShortString() + " (request " + requestCode + ")");
        return ActivityManager.START_SUCCESS;
    }

    private void pick(ActivityTaskManagerService.ActivityRecord r, BrokerCodec.Message call,
            String resultWho, int requestCode) {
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
                data = resultData(reply.docs);
            }
            Slog.i(TAG, "picker for " + call.caller.packageName + ": "
                    + (data != null ? reply.docs.size() + " documents" : "closed"));
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "picker for " + call.caller.packageName + " failed: " + e.getMessage());
        }
        if (requestCode < 0) {
            return;
        }
        if (mAtm.record(r.token) == null) {
            return;
        }
        try {
            ClientTransaction t = new ClientTransaction(r.app);
            t.addTransactionItem(new ActivityResultItem(r.token, Collections.singletonList(
                    new ResultInfo(resultWho, requestCode, code, data))));
            r.life.send(() -> r.app.scheduleTransaction(t));
        } catch (RemoteException e) {
            Slog.w(TAG, "the activity is gone: " + e.getMessage());
        }
    }
}
