package org.andruna.server;

import android.app.ActivityManager;
import android.app.assist.AssistStructure;
import android.app.assist.AssistStructure.ViewNode;
import android.content.ComponentName;
import android.graphics.Rect;
import android.os.Binder;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.service.autofill.UserData;
import android.util.Pair;
import android.util.Slog;
import android.view.View;
import android.view.ViewStructure;
import android.view.WindowManager;
import android.view.autofill.AutofillId;
import android.view.autofill.AutofillManager;
import android.view.autofill.AutofillValue;
import android.view.autofill.IAutoFillManager;
import android.view.autofill.IAutoFillManagerClient;
import android.view.autofill.IAutofillWindowPresenter;

import com.android.internal.os.IResultReceiver;
import com.android.internal.util.SyncResultReceiver;

import org.andruna.server.gen.UnsupportedIAutoFillManager;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.Consumer;

/**
 * {@code autofill} (ADR 0208): Android's autofill manager with one built-in
 * provider, the user's saved passwords. sysd keeps them, draws the list
 * under the field, asks Windows Hello and asks whether to save; this
 * service runs the sessions of the apps' forms: it finds the sign-in fields
 * ({@link SignInForm}) in the views the app reports, says where the list
 * goes, fills what the user chose, and tells sysd what the form held when it
 * ended.
 *
 * <p>The views come as they do for Android's own service: the fields an app
 * excludes from autofill are in them only when the user asked for autofill
 * by hand. An app learns only that autofill is on, and gets a password only
 * after the user's choice. Nothing typed or filled is logged.
 *
 * <p>The sessions live on one thread ({@link #mHandler}); what waits for an
 * app or for sysd runs on others.
 */
public final class AutofillManagerService extends UnsupportedIAutoFillManager {
    public static final String NAME = "autofill";
    private static final String TAG = "AndrunaAutofill";
    /** ViewRootImpl's flag of a request the user made (Android's FLAG_MANUAL_REQUEST). */
    private static final int FLAG_MANUAL_REQUEST = 0x1;
    private static final long CALL_TIMEOUT_MS = 10_000;
    /** How long an app may take to report its views. */
    private static final long STRUCTURE_TIMEOUT_MS = 5_000;
    /** How long a form outlives its activity. */
    private static final long PRUNE_DELAY_MS = 2_000;
    /** The list: rows shown before it scrolls, and its size in dp. */
    private static final int MAX_ROWS = 5;
    private static final int ROW_DP = 48;
    /** Around the rows: its heading and its padding (SignInOfferWindow.cs). */
    private static final int HEADING_DP = 44;
    private static final int MIN_WIDTH_DP = 240;

    private final Control mControl;
    private final ActivityTaskManagerService mAtm;
    private final Coverage mCoverage;
    private final Handler mHandler;
    /** Short calls to sysd, in order. */
    private final ExecutorService mSysd = Executors.newSingleThreadExecutor(
            r -> daemon(r, "autofill-sysd"));
    /** What waits for an app's views. */
    private final ExecutorService mApps = Executors.newCachedThreadPool(
            r -> daemon(r, "autofill-app"));
    private final Consumer<BrokerCodec.Message> mNoticeListener = this::onNotice;
    private Broker mNoticeSource;

    private final AtomicInteger mNextSession = new AtomicInteger(1);
    /** Not from 1 after a restart of this server: sysd remembers withdrawn ones. */
    private final AtomicInteger mNextOffer =
            new AtomicInteger((int) (System.currentTimeMillis() / 10));

    // On mHandler only.
    private final FormSessions<IBinder, Session> mSessions = new FormSessions<>();
    private final Runnable mPrune = this::prune;
    private final Map<IBinder, Session> mStructureRequests = new HashMap<>();
    private final Map<IBinder, Client> mClients = new HashMap<>();

    /** The AutofillManager of one activity. */
    private static final class Client {
        final IAutoFillManagerClient client;
        final BrokerCodec.Caller caller;

        Client(IAutoFillManagerClient client, BrokerCodec.Caller caller) {
            this.client = client;
            this.caller = caller;
        }
    }

    /** A list under a field. */
    private static final class Offer {
        final int request;
        final AutofillId field;
        /** sysd was asked; until then the app has not said where it goes. */
        boolean sent;

        Offer(int request, AutofillId field) {
            this.request = request;
            this.field = field;
        }
    }

    /** The forms of one activity, from the first field the user enters. */
    private static final class Session implements FormSessions.Form<IBinder> {
        final int id;
        final BrokerCodec.Caller caller;
        IBinder activity;
        IAutoFillManagerClient client;
        boolean manual;
        /** What sysd said of the app; null until it did. */
        PasswordsWire.Response state;
        /** The request for the views that is out, or null. */
        IBinder structureRequest;
        SignInForm<AutofillId> form;
        /** Every field seen. */
        final Set<AutofillId> known = new HashSet<>();
        /** The width of each field in pixels. */
        final Map<AutofillId, Integer> widths = new HashMap<>();
        /** What the fields hold, and held when they were first seen. */
        final Map<AutofillId, String> values = new HashMap<>();
        final Map<AutofillId, String> initial = new HashMap<>();
        /** The user name of an earlier step. */
        String earlierUser = "";
        AutofillId focused;
        /** Where the focused field is, when it is not a view of its own. */
        Rect virtualBounds;
        Offer offer;
        /** The user closed the list: it comes back only on request. */
        boolean closed;

        Session(int id, BrokerCodec.Caller caller) {
            this.id = id;
            this.caller = caller;
        }

        @Override
        public int id() {
            return id;
        }

        @Override
        public IBinder activity() {
            return activity;
        }

        @Override
        public void clear() {
            values.clear();
            initial.clear();
            earlierUser = "";
        }
    }

    public AutofillManagerService(Control control, ActivityTaskManagerService atm) {
        mControl = control;
        mAtm = atm;
        mCoverage = new Coverage(NAME, getClass(), IAutoFillManager.Stub.class);
        HandlerThread t = new HandlerThread("autofill");
        t.setDaemon(true);
        t.start();
        mHandler = new Handler(t.getLooper());
    }

    private static Thread daemon(Runnable r, String name) {
        Thread t = new Thread(r, name);
        t.setDaemon(true);
        return t;
    }

    public Coverage coverage() {
        return mCoverage;
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    // --- sysd -------------------------------------------------------------------

    /** Sends {@code request} for an app; null when sysd cannot answer. */
    private PasswordsWire.Response ask(BrokerCodec.Caller caller, byte[] request,
            long timeoutMs) {
        try {
            Broker b = Broker.get(5_000);
            if (b == null) {
                Slog.w(TAG, "sysd is not reachable");
                return null;
            }
            listen(b);
            BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.PASSWORDS, caller);
            m.data = request;
            BrokerCodec.Message reply = b.call(m, timeoutMs);
            if (reply.kind != BrokerCodec.PASSWORDS_REPLY || reply.data == null) {
                return null;
            }
            try {
                return PasswordsWire.decodeResponse(reply.data);
            } finally {
                Arrays.fill(reply.data, (byte) 0);
            }
        } catch (IOException | PasswordsWire.DecodeException | RuntimeException e) {
            Slog.w(TAG, "sysd: " + e.getMessage());
            return null;
        } finally {
            Arrays.fill(request, (byte) 0);
        }
    }

    private synchronized void listen(Broker b) {
        if (mNoticeSource != b) {
            b.addNoticeListener(mNoticeListener);
            mNoticeSource = b;
        }
    }

    /** The user switched saved passwords on or off: every app is told. */
    private void onNotice(BrokerCodec.Message m) {
        if (m.kind != BrokerCodec.PASSWORDS_CHANGED) {
            return;
        }
        mHandler.post(() -> {
            for (Client c : new ArrayList<>(mClients.values())) {
                mSysd.execute(() -> {
                    boolean on = on(ask(c.caller, PasswordsWire.state(), CALL_TIMEOUT_MS));
                    mHandler.post(() -> {
                        if (!on) {
                            endSessions(c.client.asBinder());
                        }
                        tell(() -> c.client.setState(on ? AutofillManager.SET_STATE_FLAG_ENABLED
                                : AutofillManager.SET_STATE_FLAG_RESET_SESSION));
                    });
                });
            }
        });
    }

    /** Whether there is anything to do for an app: to offer, or to save. */
    private static boolean on(PasswordsWire.Response r) {
        return r != null && r.kind == PasswordsWire.STATE_REPLY && r.enabled
                && (r.maySave || r.count > 0);
    }

    // --- the interface ------------------------------------------------------------

    private interface Told {
        void run() throws RemoteException;
    }

    private static void tell(Told t) {
        try {
            t.run();
        } catch (RemoteException e) {
            // Its process ended: linkToDeath cleans up.
        }
    }

    private static void send(IResultReceiver receiver, int result) {
        tell(() -> receiver.send(result, null));
    }

    private static void sendNothing(IResultReceiver receiver) {
        send(receiver, 0);
    }

    @Override
    public void addClient(IAutoFillManagerClient client, ComponentName componentName, int userId,
            IResultReceiver result, boolean credmanRequested) {
        BrokerCodec.Caller caller = Broker.caller(mControl,
                componentName == null ? null : componentName.getPackageName());
        mHandler.post(() -> {
            IBinder b = client.asBinder();
            try {
                b.linkToDeath(() -> mHandler.post(() -> {
                    mClients.remove(b);
                    endSessions(b);
                }), 0);
            } catch (RemoteException e) {
                return;
            }
            mClients.put(b, new Client(client, caller));
        });
        mSysd.execute(() -> send(result,
                on(ask(caller, PasswordsWire.state(), CALL_TIMEOUT_MS))
                        ? AutofillManager.FLAG_ADD_CLIENT_ENABLED : 0));
    }

    @Override
    public void removeClient(IAutoFillManagerClient client, int userId) {
        mHandler.post(() -> mClients.remove(client.asBinder()));
    }

    /** The activity {@code token} if the caller runs it, else null. */
    private ActivityTaskManagerService.ActivityRecord own(IBinder token) {
        ActivityTaskManagerService.ActivityRecord r = mAtm.record(token);
        if (r == null || r.uid != Binder.getCallingUid()) {
            Slog.w(TAG, "uid " + Binder.getCallingUid() + " has no such activity");
            return null;
        }
        return r;
    }

    @Override
    public void startSession(IBinder activityToken, IBinder appCallback, AutofillId autoFillId,
            Rect bounds, AutofillValue value, int userId, boolean hasCallback, int flags,
            ComponentName componentName, boolean compatMode, IResultReceiver result) {
        ActivityTaskManagerService.ActivityRecord r = own(activityToken);
        if (r == null || appCallback == null || autoFillId == null) {
            send(result, AutofillManager.NO_SESSION);
            return;
        }
        // The package and the process are the activity's, from this server's
        // record: this call is oneway, so it carries no process id.
        Session s = new Session(mNextSession.getAndIncrement(), new BrokerCodec.Caller(
                Binder.getCallingUid(), r.component.getPackageName(), r.pid));
        s.activity = activityToken;
        s.client = IAutoFillManagerClient.Stub.asInterface(appCallback);
        s.manual = (flags & FLAG_MANUAL_REQUEST) != 0;
        s.focused = AutofillId.withoutSession(autoFillId);
        s.virtualBounds = autoFillId.isVirtualInt() ? bounds : null;
        send(result, s.id);
        mHandler.post(() -> {
            // A new request replaces the activity's form before it.
            for (Session old : mSessions.all()) {
                if (old.activity == activityToken) {
                    s.earlierUser = userOf(old);
                    end(old);
                }
            }
            mSessions.put(s);
            mSysd.execute(() -> {
                PasswordsWire.Response state = ask(s.caller, PasswordsWire.state(),
                        CALL_TIMEOUT_MS);
                mHandler.post(() -> {
                    if (mSessions.get(s.id) != s) {
                        return;
                    }
                    if (!on(state)) {
                        finished(s);
                        return;
                    }
                    s.state = state;
                    requestStructure(s);
                });
            });
        });
    }

    @Override
    public void restoreSession(int sessionId, IBinder activityToken, IBinder appCallback,
            IResultReceiver result) {
        boolean own = own(activityToken) != null;
        int uid = Binder.getCallingUid();
        mHandler.post(() -> {
            Session s = mSessions.get(sessionId);
            boolean restored = own && appCallback != null && s != null && s.caller.uid == uid;
            if (restored) {
                // The activity was made anew (the window's size changed).
                hideOffer(s);
                s.activity = activityToken;
                s.client = IAutoFillManagerClient.Stub.asInterface(appCallback);
            }
            send(result, restored ? 1 : 0);
        });
    }

    private interface OnSession {
        void run(Session s);
    }

    /** Runs {@code f} for the caller's session on the sessions' thread. */
    private void on(int sessionId, OnSession f) {
        int uid = Binder.getCallingUid();
        mHandler.post(() -> {
            Session s = mSessions.get(sessionId);
            if (s != null && s.caller.uid == uid) {
                f.run(s);
            }
        });
    }

    @Override
    public void updateSession(int sessionId, AutofillId rawId, Rect bounds, AutofillValue value,
            int action, int flags, int userId) {
        if (rawId == null) {
            return;
        }
        AutofillId id = AutofillId.withoutSession(rawId);
        on(sessionId, s -> {
            switch (action) {
                case AutofillManager.ACTION_START_SESSION, AutofillManager.ACTION_VIEW_ENTERED -> {
                    if (!id.equals(s.focused)) {
                        hideOffer(s);
                    }
                    s.focused = id;
                    s.virtualBounds = id.isVirtualInt() ? bounds : null;
                    if ((flags & FLAG_MANUAL_REQUEST) != 0) {
                        s.manual = true;
                        s.closed = false;
                        requestStructure(s);
                    } else if (s.known.contains(id)) {
                        offer(s);
                    } else {
                        // Another screen of the same activity.
                        requestStructure(s);
                    }
                }
                case AutofillManager.ACTION_VIEW_EXITED -> {
                    if (id.equals(s.focused)) {
                        s.focused = null;
                        hideOffer(s);
                    }
                }
                case AutofillManager.ACTION_VALUE_CHANGED -> {
                    String text = text(value);
                    if (text == null) {
                        return;
                    }
                    s.values.put(id, text);
                    if (!id.equals(s.focused)) {
                        return;
                    }
                    // The user types: the list goes, until the field is empty.
                    if (text.isEmpty()) {
                        offer(s);
                    } else {
                        hideOffer(s);
                    }
                }
                default -> { }
            }
        });
    }

    @Override
    public void finishSession(int sessionId, int userId, int commitReason) {
        on(sessionId, s -> {
            save(s);
            end(s);
        });
    }

    @Override
    public void cancelSession(int sessionId, int userId) {
        on(sessionId, this::end);
    }

    @Override
    public void isServiceSupported(int userId, IResultReceiver result) {
        send(result, 1);
    }

    /** Whether {@code packageName} is the autofill service: it is no app. */
    @Override
    public void isServiceEnabled(int userId, String packageName, IResultReceiver result) {
        send(result, 0);
    }

    @Override
    public void getAutofillServiceComponentName(IResultReceiver result) {
        sendNothing(result);
    }

    // What only an app's own autofill service has (stage 3 of ADR 0208).

    @Override
    public void getFillEventHistory(IResultReceiver result) {
        sendNothing(result);
    }

    @Override
    public void getUserData(IResultReceiver result) {
        sendNothing(result);
    }

    @Override
    public void getUserDataId(IResultReceiver result) {
        sendNothing(result);
    }

    @Override
    public void setUserData(UserData userData) {}

    @Override
    public void isFieldClassificationEnabled(IResultReceiver result) {
        sendNothing(result);
    }

    @Override
    public void getAvailableFieldClassificationAlgorithms(IResultReceiver result) {
        tell(() -> result.send(0, SyncResultReceiver.bundleFor(new String[0])));
    }

    @Override
    public void getDefaultFieldClassificationAlgorithm(IResultReceiver result) {
        sendNothing(result);
    }

    @Override
    public void setAugmentedAutofillWhitelist(List<String> packages,
            List<ComponentName> activities, IResultReceiver result) {
        send(result, AutofillManager.RESULT_CODE_NOT_SERVICE);
    }

    @Override
    public void getNoiseInjectionMasterSeed(IResultReceiver result) {
        sendNothing(result);
    }

    @Override
    public void disableOwnedAutofillServices(int userId) {}

    // What this provider needs no report of: it has no log of what was
    // filled, no authentication in the app, no dialog in the app, and its
    // question to save does not depend on the activity.

    @Override
    public void setAutofillFailure(int sessionId, List<AutofillId> ids, boolean isRefill,
            int userId) {}

    @Override
    public void setViewAutofilled(int sessionId, AutofillId id, int userId) {}

    @Override
    public void setAuthenticationResult(Bundle data, int sessionId, int authenticationId,
            int userId) {}

    @Override
    public void setHasCallback(int sessionId, int userId, boolean hasIt) {}

    @Override
    public void onPendingSaveUi(int operation, IBinder token) {}

    @Override
    public void notifyNotExpiringResponseDuringAuth(int sessionId, int userId) {}

    @Override
    public void notifyViewEnteredIgnoredDuringAuthCount(int sessionId, int userId) {}

    @Override
    public void setAutofillIdsAttemptedForRefill(int sessionId, List<AutofillId> ids,
            int userId) {}

    @Override
    public void notifyImeAnimationStart(int sessionId, long startTimeMs, int userId) {}

    @Override
    public void notifyImeAnimationEnd(int sessionId, long endTimeMs, int userId) {}

    // --- the app's views --------------------------------------------------------------

    /** Asks the session's activity for its views, unless it was asked. */
    private void requestStructure(Session s) {
        if (s.state == null || s.structureRequest != null) {
            return;
        }
        ActivityTaskManagerService.ActivityRecord r = mAtm.record(s.activity);
        if (r == null || r.app == null) {
            return;
        }
        IBinder token = new Binder();
        s.structureRequest = token;
        mStructureRequests.put(token, s);
        mHandler.postDelayed(() -> {
            if (mStructureRequests.remove(token) != null) {
                Slog.w(TAG, s.caller.packageName + " did not report its views");
                s.structureRequest = null;
            }
        }, STRUCTURE_TIMEOUT_MS);
        tell(() -> r.app.requestAssistContextExtras(s.activity, token,
                ActivityManager.ASSIST_CONTEXT_AUTOFILL, s.id,
                s.manual ? FLAG_MANUAL_REQUEST : 0));
    }

    /** The app's answer ({@link ActivityTaskManagerService#reportAssistContextExtras}). */
    void onStructure(IBinder token, AssistStructure structure) {
        int uid = Binder.getCallingUid();
        mHandler.post(() -> {
            Session s = mStructureRequests.get(token);
            if (s == null || s.caller.uid != uid) {
                return;
            }
            mStructureRequests.remove(token);
            mApps.execute(() -> {
                Fields fields = new Fields(s.manual);
                if (structure != null) {
                    try {
                        // Reads the views from the app, in parts.
                        structure.ensureDataForAutofill();
                        for (int i = 0; i < structure.getWindowNodeCount(); i++) {
                            fields.add(structure.getWindowNodeAt(i).getRootViewNode(), true,
                                    false);
                        }
                    } catch (RuntimeException e) {
                        Slog.w(TAG, s.caller.packageName + ": its views cannot be read: "
                                + e.getClass().getSimpleName());
                    }
                }
                mHandler.post(() -> {
                    s.structureRequest = null;
                    if (mSessions.get(s.id) == s) {
                        formFound(s, fields);
                    }
                });
            });
        });
    }

    /** The fields of an activity's views, in their order. */
    private static final class Fields {
        final boolean manual;
        final List<SignInForm.Field<AutofillId>> shown = new ArrayList<>();
        final List<AutofillId> all = new ArrayList<>();
        final Map<AutofillId, String> values = new HashMap<>();
        final Map<AutofillId, Integer> widths = new HashMap<>();

        Fields(boolean manual) {
            this.manual = manual;
        }

        void add(ViewNode n, boolean visible, boolean excluded) {
            if (n == null) {
                return;
            }
            visible &= n.getVisibility() == View.VISIBLE;
            int important = n.getImportantForAutofill();
            boolean here = excluded || important == View.IMPORTANT_FOR_AUTOFILL_NO
                    || important == View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS;
            boolean below = excluded
                    || important == View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
                    || important == View.IMPORTANT_FOR_AUTOFILL_YES_EXCLUDE_DESCENDANTS;
            AutofillId raw = n.getAutofillId();
            if (raw != null && n.getAutofillType() == View.AUTOFILL_TYPE_TEXT) {
                AutofillId id = AutofillId.withoutSession(raw);
                all.add(id);
                // What the app excludes is for the user's own request only.
                if (visible && (manual || !here)) {
                    String text = text(n.getAutofillValue());
                    values.put(id, text == null ? "" : text);
                    widths.put(id, n.getWidth());
                    shown.add(new SignInForm.Field<>(id, hints(n), inputType(n), n.getIdEntry(),
                            n.getHint()));
                }
            }
            for (int i = 0; i < n.getChildCount(); i++) {
                add(n.getChildAt(i), visible, below);
            }
        }

        private static String html(ViewNode n, String attribute) {
            ViewStructure.HtmlInfo info = n.getHtmlInfo();
            if (info == null || info.getAttributes() == null) {
                return null;
            }
            for (Pair<String, String> a : info.getAttributes()) {
                if (attribute.equalsIgnoreCase(a.first)) {
                    return a.second;
                }
            }
            return null;
        }

        private static String[] hints(ViewNode n) {
            String[] hints = n.getAutofillHints();
            if (hints != null && hints.length > 0) {
                return hints;
            }
            String auto = html(n, "autocomplete");
            return auto == null || auto.isBlank() ? null : auto.trim().split("\\s+");
        }

        private static int inputType(ViewNode n) {
            int type = n.getInputType();
            return type == 0 && "password".equalsIgnoreCase(html(n, "type"))
                    ? android.text.InputType.TYPE_CLASS_TEXT
                            | android.text.InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD
                    : type;
        }
    }

    private static String text(AutofillValue v) {
        if (v == null) {
            return "";
        }
        return v.isText() ? v.getTextValue().toString() : null;
    }

    /** The views came: the form in them, if there is one. */
    private void formFound(Session s, Fields f) {
        SignInForm<AutofillId> form = SignInForm.find(f.shown);
        if (form == null) {
            if (s.form == null) {
                Slog.i(TAG, s.caller.packageName + ": no sign-in form in " + f.all.size()
                        + " fields");
                s.known.addAll(f.all);
                if (s.focused != null) {
                    s.known.add(s.focused);
                }
                finished(s);
                return;
            }
            // Another screen after the form; the form may still be saved.
        } else {
            // A form in steps: the name was on the screen before.
            if (s.form != null && !java.util.Objects.equals(s.form.saveUser, form.saveUser)) {
                String user = userOf(s);
                if (!user.isEmpty()) {
                    s.earlierUser = user;
                }
            }
            s.form = form;
            Slog.i(TAG, s.caller.packageName + ": a sign-in form, user name "
                    + (form.saveUser != null) + ", password " + (form.password != null)
                    + ", new password " + (form.savePassword != form.password));
            for (Map.Entry<AutofillId, String> e : f.values.entrySet()) {
                s.initial.putIfAbsent(e.getKey(), e.getValue());
                // What was typed since is newer.
                s.values.putIfAbsent(e.getKey(), e.getValue());
            }
            track(s);
        }
        s.widths.putAll(f.widths);
        s.known.addAll(f.all);
        if (s.focused != null) {
            s.known.add(s.focused);
        }
        offer(s);
    }

    /**
     * The app ends the session when the password's field is gone or its
     * activity finishes: then it is saved.
     */
    private void track(Session s) {
        SignInForm<AutofillId> f = s.form;
        boolean password = f.savePassword != null;
        AutofillId[] saved = {password ? f.savePassword : f.saveUser};
        List<AutofillId> fill = new ArrayList<>();
        if (f.user != null) {
            fill.add(f.user);
        }
        if (f.password != null) {
            fill.add(f.password);
        }
        // After a user name alone another screen of the form comes.
        tell(() -> s.client.setTrackedViews(s.id, saved, password, true,
                fill.toArray(new AutofillId[0]), null, false));
    }

    // --- the list -----------------------------------------------------------------------

    private static String value(Session s, AutofillId id) {
        String v = id == null ? null : s.values.get(id);
        return v == null ? "" : v;
    }

    /** Shows the list under the focused field if it is for it. */
    private void offer(Session s) {
        AutofillId id = s.focused;
        if (id == null || s.form == null || s.state == null || s.state.count == 0
                || s.offer != null || s.structureRequest != null
                || !(id.equals(s.form.user) || id.equals(s.form.password))) {
            return;
        }
        if (!s.manual && (s.closed || !value(s, id).isEmpty())) {
            return;
        }
        ProcessRun run = mAtm.windowOf(s.activity);
        TaskWindows.Window w = run != null ? TaskWindows.INSTANCE.get(run) : null;
        if (w == null) {
            w = TaskWindows.INSTANCE.of(s.caller.pid);
        }
        float density = w == null ? 1 : w.density / 160f;
        int rows = (int) Math.min(MAX_ROWS, s.state.count);
        int height = Math.round((rows * ROW_DP + HEADING_DP) * density);
        int width = Math.max(s.widths.getOrDefault(id, 0), Math.round(MIN_WIDTH_DP * density));
        if (w != null && w.width > 0) {
            width = Math.min(width, w.width);
            height = Math.min(height, w.height);
        }
        Offer o = new Offer(mNextOffer.incrementAndGet(), id);
        s.offer = o;
        int listWidth = width;
        int listHeight = height;
        // The app's popup logic finds the place: below the field or above
        // it, and follows it when the form scrolls.
        tell(() -> s.client.requestShowFillUi(s.id, id, listWidth, listHeight, s.virtualBounds,
                new Presenter(s, o, listWidth, listHeight)));
    }

    private void hideOffer(Session s) {
        Offer o = s.offer;
        if (o == null) {
            return;
        }
        s.offer = null;
        tell(() -> s.client.requestHideFillUi(s.id, o.field));
        withdraw(s, o, null);
    }

    /** {@code unseen} runs on the sessions' thread if the user never saw the list. */
    private void withdraw(Session s, Offer o, Runnable unseen) {
        if (o.sent) {
            mSysd.execute(() -> {
                PasswordsWire.Response r = ask(s.caller, PasswordsWire.withdraw(o.request),
                        CALL_TIMEOUT_MS);
                if (unseen != null && r != null && r.kind == PasswordsWire.NOT_SHOWN) {
                    mHandler.post(unseen);
                }
            });
        }
    }

    /** What the app's popup logic is given instead of a window of its own. */
    private final class Presenter extends IAutofillWindowPresenter.Stub {
        private final Session mSession;
        private final Offer mOffer;
        private final int mWidth;
        private final int mHeight;

        Presenter(Session s, Offer o, int width, int height) {
            mSession = s;
            mOffer = o;
            mWidth = width;
            mHeight = height;
        }

        @Override
        public void show(WindowManager.LayoutParams p, Rect transitionEpicenter,
                boolean fitsSystemWindows, int layoutDirection) {
            if (Binder.getCallingUid() != mSession.caller.uid || p == null) {
                return;
            }
            String pkg = mSession.caller.packageName;
            // Relative to the app's window, from the window of the field.
            Rect frame = p.token == null ? null : WindowSession.frameOf(p.token, pkg);
            TaskWindows.Window w = p.token == null ? null : WindowSession.taskOf(p.token);
            if (w == null) {
                w = TaskWindows.INSTANCE.of(mSession.caller.pid);
            }
            int left = p.x + (frame != null && w != null ? frame.left - w.left : 0);
            int top = p.y + (frame != null && w != null ? frame.top - w.top : 0);
            // Not larger than asked for, whatever the app answers.
            int width = p.width > 0 ? Math.min(p.width, mWidth) : mWidth;
            int height = p.height > 0 ? Math.min(p.height, mHeight) : mHeight;
            boolean rtl = layoutDirection == View.LAYOUT_DIRECTION_RTL;
            mHandler.post(() -> place(mSession, mOffer,
                    new Rect(left, top, left + width, top + height), rtl));
        }

        @Override
        public void hide(Rect transitionEpicenter) {
            if (Binder.getCallingUid() != mSession.caller.uid) {
                return;
            }
            mHandler.post(() -> {
                if (mSession.offer == mOffer) {
                    mSession.offer = null;
                    // The app keeps a popup it dismissed itself, and the next
                    // list would go to this presenter.
                    tell(() -> mSession.client.requestHideFillUi(mSession.id, mOffer.field));
                    // Every touch of its window makes the app dismiss the
                    // popup, also the one that brings the window to the
                    // front: the list, not shown until then, is due now.
                    withdraw(mSession, mOffer, () -> {
                        if (mSessions.get(mSession.id) == mSession) {
                            offer(mSession);
                        }
                    });
                }
            });
        }
    }

    private void place(Session s, Offer o, Rect at, boolean rtl) {
        if (s.offer != o) {
            return;
        }
        if (o.sent) {
            mSysd.execute(() -> ask(s.caller, PasswordsWire.place(o.request, at.left, at.top,
                    at.right, at.bottom), CALL_TIMEOUT_MS));
            return;
        }
        o.sent = true;
        // Waits for the user.
        daemon(() -> {
            PasswordsWire.Response r = ask(s.caller, PasswordsWire.offer(o.request, at.left,
                    at.top, at.right, at.bottom, rtl), 0);
            mHandler.post(() -> answered(s, o, r));
        }, "autofill-offer").start();
    }

    /** The user chose a sign-in or closed the list. */
    private void answered(Session s, Offer o, PasswordsWire.Response r) {
        try {
            if (s.offer == o) {
                s.offer = null;
                tell(() -> s.client.requestHideFillUi(s.id, o.field));
            }
            if (mSessions.get(s.id) != s || r == null) {
                return;
            }
            if (r.kind == PasswordsWire.CLOSED && r.byUser) {
                s.closed = true;
                s.manual = false;
            }
            if (r.kind != PasswordsWire.FILLED || s.form == null) {
                return;
            }
            List<AutofillId> ids = new ArrayList<>();
            List<AutofillValue> values = new ArrayList<>();
            fill(s, s.form.user, r.user, ids, values);
            fill(s, s.form.password, r.password, ids, values);
            s.closed = true;
            s.manual = false;
            tell(() -> s.client.autofill(s.id, ids, values, false));
        } finally {
            if (r != null) {
                r.wipe();
            }
        }
    }

    private static void fill(Session s, AutofillId id, byte[] value, List<AutofillId> ids,
            List<AutofillValue> values) {
        if (id == null || value.length == 0) {
            return;
        }
        String text = new String(value, StandardCharsets.UTF_8);
        ids.add(id);
        values.add(AutofillValue.forText(text));
        s.values.put(id, text);
    }

    // --- the end ------------------------------------------------------------------------

    private static String userOf(Session s) {
        String user = s.form == null ? "" : value(s, s.form.saveUser);
        return user.isEmpty() ? s.earlierUser : user;
    }

    /** The form ended: sysd asks the user if there is something new in it. */
    private void save(Session s) {
        if (s.form == null || s.form.savePassword == null) {
            return;
        }
        String password = value(s, s.form.savePassword);
        if (password.isEmpty() || password.equals(s.initial.get(s.form.savePassword))) {
            // Nothing typed or filled.
            return;
        }
        if (s.form.confirm != null && !password.equals(value(s, s.form.confirm))) {
            return;
        }
        byte[] user = userOf(s).getBytes(StandardCharsets.UTF_8);
        byte[] secret = password.getBytes(StandardCharsets.UTF_8);
        byte[] request = PasswordsWire.save(user, secret);
        Arrays.fill(secret, (byte) 0);
        mSysd.execute(() -> ask(s.caller, request, CALL_TIMEOUT_MS));
    }

    /** The session is over, also for the app: its fields start no new one. */
    private void finished(Session s) {
        List<AutofillId> ids = new ArrayList<>(s.known);
        if (s.focused != null && !ids.contains(s.focused)) {
            ids.add(s.focused);
        }
        tell(() -> s.client.setSessionFinished(AutofillManager.STATE_FINISHED, ids));
        end(s);
    }

    private void end(Session s) {
        hideOffer(s);
        if (s.structureRequest != null) {
            mStructureRequests.remove(s.structureRequest);
            s.structureRequest = null;
        }
        mSessions.end(s);
    }

    /**
     * An activity's record goes. A form of it that the app neither finished
     * nor cancelled ends a little later: the app's last word of it is a
     * one-way call, which may still be on its way.
     */
    void activityGone() {
        if (!mHandler.hasCallbacks(mPrune)) {
            mHandler.postDelayed(mPrune, PRUNE_DELAY_MS);
        }
    }

    private void prune() {
        for (Session s : mSessions.abandoned(a -> mAtm.record(a) != null)) {
            Slog.w(TAG, "form " + s.id + " of " + s.caller.packageName + ": its activity is gone");
            end(s);
        }
    }

    private void endSessions(IBinder client) {
        for (Session s : mSessions.all()) {
            if (s.client.asBinder() == client) {
                end(s);
            }
        }
    }
}
