package org.andruna.server;

import android.app.ActivityManager;
import android.app.IBinderSession;
import android.app.IServiceConnection;
import android.app.PendingIntent;
import android.app.slice.Slice;
import android.app.slice.SliceItem;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.content.pm.ServiceInfo;
import android.content.res.Resources;
import android.content.res.XmlResourceParser;
import android.credentials.CredentialOption;
import android.os.Binder;
import android.os.IBinder;
import android.os.ICancellationSignal;
import android.os.RemoteException;
import android.service.credentials.BeginGetCredentialOption;
import android.service.credentials.BeginGetCredentialRequest;
import android.service.credentials.BeginGetCredentialResponse;
import android.service.credentials.CallingAppInfo;
import android.service.credentials.CredentialEntry;
import android.service.credentials.CredentialProviderService;
import android.service.credentials.IBeginGetCredentialCallback;
import android.service.credentials.ICredentialProviderService;
import android.util.Slog;

import org.xmlpull.v1.XmlPullParser;
import org.xmlpull.v1.XmlPullParserException;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.Semaphore;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.function.Consumer;

/**
 * The credential provider services of the installed apps (ADR 0282): which
 * there are, and what they have for a request. As on Android a system
 * provider demands {@code BIND_CREDENTIAL_PROVIDER_SERVICE} of who binds it,
 * and its app holds {@code PROVIDE_DEFAULT_ENABLED_CREDENTIAL_SERVICE},
 * which sysd grants to microG only.
 */
final class CredentialProviders {
    private static final String TAG = "AndrunaCredential";
    private static final String HOLDS =
            "android.permission.PROVIDE_DEFAULT_ENABLED_CREDENTIAL_SERVICE";
    /** Until the service is bound; its process may have to start. */
    private static final long BIND_MS = 60_000;
    private static final long ANSWER_MS = 15_000;
    /** A process that owes an answer this long is ended: others wait for it. */
    private static final long OWED_MS = 40_000;
    /** The most entries of one provider that are shown. */
    private static final int MAX_ENTRIES = 32;

    // The hints of androidx.credentials' entries.
    private static final String HINT = "androidx.credentials.provider.credentialEntry.";
    private static final String HINT_INTENT = HINT + "SLICE_HINT_PENDING_INTENT";
    private static final String HINT_TITLE = HINT + "SLICE_HINT_USER_NAME";

    /** An app's provider service. */
    static final class Provider {
        final ComponentName service;
        final int uid;
        final Set<String> capabilities;

        Provider(ComponentName service, int uid, Set<String> capabilities) {
            this.service = service;
            this.uid = uid;
            this.capabilities = capabilities;
        }
    }

    /** What a provider offers for one option of the request. */
    static final class Entry {
        final Provider provider;
        final CredentialOption option;
        final String title;
        /** Opens the provider's screen; no app has it. */
        final IntentSenders.Sender sender;

        Entry(Provider provider, CredentialOption option, String title,
                IntentSenders.Sender sender) {
            this.provider = provider;
            this.option = option;
            this.title = title;
            this.sender = sender;
        }
    }

    private final Packages mPackages;
    private final AccountSession.Services mServices;
    /**
     * Held for a provider from a question until it answered or died: its
     * next answer may change the pending intents of the one before.
     */
    private final Map<ComponentName, Semaphore> mGates = new ConcurrentHashMap<>();

    /** Ends the process of a service. */
    private final Consumer<ComponentName> mEnd;
    /** Unbinds, opens the gates and ends processes; must not wait for them. */
    private final ScheduledExecutorService mLater =
            Executors.newSingleThreadScheduledExecutor(r -> {
                Thread t = new Thread(r, "credential-providers");
                t.setDaemon(true);
                return t;
            });

    CredentialProviders(Packages packages, AccountSession.Services services,
            Consumer<ComponentName> end) {
        mPackages = packages;
        mServices = services;
        mEnd = end;
    }

    List<Provider> find() {
        List<Provider> out = new ArrayList<>();
        Intent intent = new Intent(CredentialProviderService.SYSTEM_SERVICE_INTERFACE);
        for (ResolveInfo ri : mPackages.query(intent, null, PackageManager.GET_META_DATA, true,
                false)) {
            ServiceInfo s = ri.serviceInfo;
            if (s == null || s.applicationInfo == null
                    || !android.Manifest.permission.BIND_CREDENTIAL_PROVIDER_SERVICE
                            .equals(s.permission)
                    || Permissions.check(HOLDS, s.applicationInfo.uid)
                            != PackageManager.PERMISSION_GRANTED) {
                continue;
            }
            Set<String> capabilities = capabilities(s);
            if (!capabilities.isEmpty()) {
                out.add(new Provider(new ComponentName(s.packageName, s.name),
                        s.applicationInfo.uid, capabilities));
            }
        }
        return out;
    }

    /** The credential types of the service's metadata. */
    private Set<String> capabilities(ServiceInfo s) {
        Set<String> out = new HashSet<>();
        int xml = s.metaData != null
                ? s.metaData.getInt(CredentialProviderService.SERVICE_META_DATA) : 0;
        ApplicationInfo app = mPackages.applicationInfo(s.packageName, 0);
        if (xml == 0 || app == null) {
            return out;
        }
        try {
            Resources res = Translucency.resources(app,
                    Resources.getSystem().getConfiguration());
            try (XmlResourceParser p = res.getXml(xml)) {
                for (int e = p.next(); e != XmlPullParser.END_DOCUMENT; e = p.next()) {
                    if (e == XmlPullParser.START_TAG && "capability".equals(p.getName())) {
                        String name = p.getAttributeValue(null, "name");
                        if (name != null && !name.isEmpty()) {
                            out.add(name);
                        }
                    }
                }
            }
        } catch (IOException | XmlPullParserException | RuntimeException e) {
            Slog.w(TAG, "cannot read the credential types of " + s.packageName, e);
            out.clear();
        }
        return out;
    }

    /** The options of {@code options} that {@code p} is asked for, by index. */
    static List<Integer> served(Provider p, List<CredentialOption> options) {
        List<String> types = new ArrayList<>();
        for (CredentialOption o : options) {
            types.add(o.getType());
        }
        return CredentialRules.served(types, p.capabilities, i -> {
            Set<ComponentName> only = options.get(i).getAllowedProviders();
            return only.isEmpty() || only.contains(p.service);
        });
    }

    /**
     * Asks {@code p}, for {@code app}, what it has for {@code options};
     * empty when it fails, dies or is late. Waits; an interrupt ends that.
     */
    List<Entry> ask(Provider p, List<CredentialOption> options, CallingAppInfo app)
            throws InterruptedException {
        Semaphore gate = mGates.computeIfAbsent(p.service, k -> new Semaphore(1, true));
        if (!gate.tryAcquire(BIND_MS, TimeUnit.MILLISECONDS)) {
            Slog.w(TAG, p.service.flattenToShortString() + " still owes an earlier answer");
            return List.of();
        }
        return new Question(p, options, app, gate).ask();
    }

    /**
     * One question to a provider. It stays bound until it answered or died,
     * also when the app does not wait any more: unbound, its service could
     * be destroyed and never answer.
     */
    private final class Question extends IBeginGetCredentialCallback.Stub {
        private final Provider mProvider;
        private final List<CredentialOption> mOptions;
        private final CallingAppInfo mApp;
        private final Semaphore mGate;
        private final CountDownLatch mBound = new CountDownLatch(1);
        private final CompletableFuture<List<Entry>> mAnswer = new CompletableFuture<>();
        private final IBinder.DeathRecipient mDeath = () -> done(List.of(), "died");
        private IBinder mService;
        /** The provider was asked: the gate opens with its answer or death only. */
        private boolean mAsked;
        private boolean mDone;

        private final IServiceConnection mConnection = new IServiceConnection.Stub() {
            @Override
            public void connected(ComponentName name, IBinder service, IBinderSession session,
                    boolean dead) {
                onConnected(dead ? null : service);
            }
        };

        Question(Provider provider, List<CredentialOption> options, CallingAppInfo app,
                Semaphore gate) {
            mProvider = provider;
            mOptions = options;
            mApp = app;
            mGate = gate;
        }

        List<Entry> ask() throws InterruptedException {
            try {
                if (!mServices.bind(mProvider.service,
                        CredentialProviderService.SERVICE_INTERFACE, mConnection)) {
                    done(List.of(), "cannot be bound");
                } else if (!mBound.await(BIND_MS, TimeUnit.MILLISECONDS)) {
                    Slog.w(TAG, mProvider.service.flattenToShortString() + " is not bound");
                }
                if (abandon()) {
                    return List.of();
                }
                return mAnswer.get(ANSWER_MS, TimeUnit.MILLISECONDS);
            } catch (TimeoutException e) {
                Slog.w(TAG, mProvider.service.flattenToShortString() + " does not answer");
                return List.of();
            } catch (ExecutionException e) {
                throw new IllegalStateException(e);
            } finally {
                abandon();
            }
        }

        /** Ends the question if the provider was not asked yet; whether it did. */
        private boolean abandon() {
            synchronized (this) {
                if (mAsked || mDone) {
                    return false;
                }
                mDone = true;
            }
            leave();
            return true;
        }

        /** Unbinds and lets the next question in. Not with a lock held. */
        private void leave() {
            mLater.execute(() -> {
                try {
                    mServices.unbind(mConnection);
                } catch (RuntimeException e) {
                    Slog.w(TAG, "unbinding " + mProvider.service.flattenToShortString(), e);
                } finally {
                    mGate.release();
                }
            });
        }

        /** Its death then ends the question. */
        private void endIfOwed() {
            synchronized (this) {
                if (mDone) {
                    return;
                }
            }
            Slog.w(TAG, mProvider.service.flattenToShortString()
                    + " never answered; its process ends");
            try {
                mEnd.accept(mProvider.service);
            } catch (RuntimeException e) {
                Slog.w(TAG, "ending it", e);
            }
        }

        private void onConnected(IBinder service) {
            if (service == null) {
                done(List.of(), "is gone");
                return;
            }
            synchronized (this) {
                // Asked once, also when it is bound again.
                if (mDone || mAsked) {
                    return;
                }
                mAsked = true;
                mService = service;
            }
            mLater.schedule(this::endIfOwed, OWED_MS, TimeUnit.MILLISECONDS);
            try {
                service.linkToDeath(mDeath, 0);
                BeginGetCredentialRequest.Builder b = new BeginGetCredentialRequest.Builder()
                        .setCallingAppInfo(mApp);
                for (int i : served(mProvider, mOptions)) {
                    CredentialOption o = mOptions.get(i);
                    b.addBeginGetCredentialOption(new BeginGetCredentialOption(
                            Integer.toString(i), o.getType(), o.getCandidateQueryData()));
                }
                ICredentialProviderService.Stub.asInterface(service)
                        .onBeginGetCredential(b.build(), this);
            } catch (RemoteException | RuntimeException e) {
                done(List.of(), "cannot be asked: " + e.getClass().getSimpleName());
            }
            mBound.countDown();
        }

        /** The question ends with {@code entries}; {@code why} it has none, or null. */
        private void done(List<Entry> entries, String why) {
            IBinder service;
            synchronized (this) {
                if (mDone) {
                    return;
                }
                mDone = true;
                service = mService;
            }
            if (service != null) {
                AccountSession.unlink(service, mDeath);
            }
            if (why != null) {
                Slog.w(TAG, mProvider.service.flattenToShortString() + " " + why);
            }
            mAnswer.complete(entries);
            mBound.countDown();
            leave();
        }

        private boolean theirs() {
            return Binder.getCallingUid() == mProvider.uid;
        }

        @Override
        public void onSuccess(BeginGetCredentialResponse response) {
            if (!theirs()) {
                return;
            }
            List<Entry> out = new ArrayList<>();
            try {
                for (CredentialEntry e : response.getCredentialEntries()) {
                    Entry entry = entry(e);
                    if (entry != null && out.size() < MAX_ENTRIES) {
                        out.add(entry);
                    }
                }
            } catch (RuntimeException e) {
                // What the app wrote cannot be read.
                out.clear();
                done(out, "gave an invalid answer: " + e.getClass().getSimpleName());
                return;
            }
            done(out, null);
        }

        /** {@code e} for one of the options asked for, opening an activity of its app; or null. */
        private Entry entry(CredentialEntry e) {
            CredentialOption option = null;
            for (int i : served(mProvider, mOptions)) {
                if (Integer.toString(i).equals(e.getBeginGetCredentialOptionId())) {
                    option = mOptions.get(i);
                }
            }
            if (option == null || !option.getType().equals(e.getType())) {
                return null;
            }
            PendingIntent intent = null;
            CharSequence title = null;
            Slice slice = e.getSlice();
            for (SliceItem item : slice.getItems()) {
                if (SliceItem.FORMAT_ACTION.equals(item.getFormat())
                        && item.hasHint(HINT_INTENT)) {
                    intent = item.getAction();
                } else if (SliceItem.FORMAT_TEXT.equals(item.getFormat())
                        && item.hasHint(HINT_TITLE)) {
                    title = item.getText();
                }
            }
            IntentSenders.Sender sender = intent != null
                    ? IntentSenders.of(intent.getTarget()) : null;
            if (sender == null || sender.uid != mProvider.uid
                    || sender.type != ActivityManager.INTENT_SENDER_ACTIVITY) {
                return null;
            }
            IntentSenders.Sender copy = sender.copy();
            return copy != null
                    ? new Entry(mProvider, option, CredentialRules.title(title), copy) : null;
        }

        @Override
        public void onFailure(String errorType, CharSequence message) {
            if (theirs()) {
                done(List.of(), "has no credentials");
            }
        }

        @Override
        public void onCancellable(ICancellationSignal cancellation) {
            // Not used: a canceled provider may never answer, and the next
            // question waits for its answer.
        }
    }
}
