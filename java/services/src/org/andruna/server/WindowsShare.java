package org.andruna.server;

import android.app.ContentProviderHolder;
import android.content.ComponentName;
import android.content.ContentProvider;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.content.res.AssetFileDescriptor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.os.RemoteException;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.system.StructPollfd;
import android.util.Slog;

import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.security.SecureRandom;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Function;

/**
 * Windows' share sheet as a target of {@code ACTION_SEND} and
 * {@code ACTION_SEND_MULTIPLE} (ADR 0229): a system activity,
 * {@link #ACTIVITY}, which the chooser offers beside the apps. What the app
 * shares is read here with the app's access and copied to sysd, which shows
 * the sheet over the app's window.
 */
final class WindowsShare {
    private static final String TAG = "AndrunaWindowsShare";
    /** How long the provider of a shared file may give nothing. */
    private static final int QUIET_MS = 60_000;

    /** As sysd's {@code share::ACTIVITY}: it names the target for the user. */
    static final String ACTIVITY = UriHandoff.PACKAGE + ".WindowsShare";
    /** The label for an app that lists the targets itself. */
    static final String LABEL = "Windows";

    private final UriGrants mUriGrants;
    private final ContentReads mReads;
    private final SecureRandom mRandom = new SecureRandom();

    WindowsShare(UriGrants uriGrants, Function<String, ContentProviderHolder> providers) {
        mUriGrants = uriGrants;
        mReads = new ContentReads(uriGrants, providers);
    }

    static ComponentName component() {
        return new ComponentName(UriHandoff.PACKAGE, ACTIVITY);
    }

    // --- which intents ---------------------------------------------------------

    /**
     * Whether Windows' share sheet takes {@code intent}: something is
     * shared, with an app the intent does not name.
     */
    static boolean takes(Intent intent) {
        if (intent == null || !ShareRules.shares(intent.getAction())
                || intent.getSelector() != null
                || intent.getComponent() != null && !component().equals(intent.getComponent())
                || intent.getPackage() != null
                        && !UriHandoff.PACKAGE.equals(intent.getPackage())) {
            return false;
        }
        List<String> streams = streams(intent);
        return streams != null && (!streams.isEmpty() || !text(intent).isEmpty());
    }

    private static List<String> streams(Intent intent) {
        List<String> out = new ArrayList<>();
        if (Intent.ACTION_SEND_MULTIPLE.equals(intent.getAction())) {
            List<Uri> all = intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri.class);
            for (Uri u : all != null ? all : List.<Uri>of()) {
                out.add(u != null ? u.toString() : null);
            }
        } else {
            Uri u = intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri.class);
            out.add(u != null ? u.toString() : null);
        }
        return ShareRules.streams(out);
    }

    private static String text(Intent intent) {
        List<CharSequence> texts = new ArrayList<>();
        if (Intent.ACTION_SEND_MULTIPLE.equals(intent.getAction())) {
            List<CharSequence> all = intent.getCharSequenceArrayListExtra(Intent.EXTRA_TEXT);
            if (all != null) {
                texts.addAll(all);
            }
        }
        if (texts.isEmpty()) {
            texts.add(intent.getCharSequenceExtra(Intent.EXTRA_TEXT));
        }
        return ShareRules.text(texts);
    }

    // --- what the package manager reports --------------------------------------

    static ActivityInfo activityInfo() {
        ActivityInfo a = UriHandoff.activityInfo(LABEL);
        a.name = ACTIVITY;
        return a;
    }

    static ResolveInfo resolveInfo(Intent intent, int flags) {
        ResolveInfo ri = new ResolveInfo();
        ri.activityInfo = activityInfo();
        ri.nonLocalizedLabel = LABEL;
        ri.isDefault = true;
        ri.match = IntentFilter.MATCH_CATEGORY_TYPE;
        if ((flags & PackageManager.GET_RESOLVED_FILTER) != 0) {
            IntentFilter f = new IntentFilter(intent.getAction());
            f.addCategory(Intent.CATEGORY_DEFAULT);
            try {
                f.addDataType("*/*");
            } catch (IntentFilter.MalformedMimeTypeException e) {
                throw new IllegalStateException(e);
            }
            ri.filter = f;
        }
        return ri;
    }

    // --- sharing ------------------------------------------------------------------

    /**
     * A SecurityException when {@code uid} may not give away one of the
     * addresses {@code intent} shares, as a start of an app with it throws.
     */
    void check(int uid, Intent intent) {
        for (String s : streams(intent)) {
            Uri uri = ContentProvider.getUriWithoutUserId(Uri.parse(s));
            if (!mUriGrants.mayShare(uri, uid)) {
                throw new SecurityException("UID " + uid + " does not have permission to share "
                        + uri);
            }
        }
    }

    /**
     * Shares what {@code intent} of {@code caller} has, and waits for the
     * user; whether a target was chosen. {@link #check} is asked again: the
     * app may have lost its access while the chooser was open.
     */
    boolean share(BrokerCodec.Caller caller, Intent intent) throws IOException {
        check(caller.uid, intent);
        long share;
        synchronized (mRandom) {
            share = mRandom.nextInt() & 0xFFFFFFFFL;
        }
        boolean asked = false;
        try {
            for (String s : streams(intent)) {
                copy(caller, ContentProvider.getUriWithoutUserId(Uri.parse(s)),
                        intent.getType(), share);
            }
            BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.SHARE, caller);
            m.request = share;
            CharSequence subject = intent.getCharSequenceExtra(Intent.EXTRA_SUBJECT);
            if (subject == null) {
                subject = intent.getCharSequenceExtra(Intent.EXTRA_TITLE);
            }
            m.title = subject != null ? subject.toString() : "";
            m.message = text(intent);
            asked = true;
            // No time limit: the user decides.
            BrokerCodec.Message r = broker().call(m, 0);
            if (r.kind != BrokerCodec.SHARE_RESULT) {
                throw new IOException("sysd answered " + r.kind + " to a share");
            }
            return r.flag;
        } finally {
            if (!asked) {
                abandon(caller, share);
            }
        }
    }

    /** Copies the file {@code uri} into a new file of {@code share}. */
    private void copy(BrokerCodec.Caller caller, Uri uri, String intentType, long share)
            throws IOException {
        String[] about = mReads.describe(caller, uri);
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.SHARE_WRITE, caller);
        m.request = share;
        m.name = ShareRules.name(about[0], uri.getLastPathSegment());
        m.mimeType = ShareRules.type(about[1], intentType);
        AssetFileDescriptor opened;
        try {
            opened = mReads.open(caller, uri, "share.systemProvider");
        } catch (RemoteException e) {
            throw new IOException("the provider of " + uri.getAuthority() + " died", e);
        }
        if (opened == null) {
            throw new IOException(uri.getAuthority() + " opened nothing");
        }
        try (AssetFileDescriptor fd = opened; InputStream in = fd.createInputStream()) {
            BrokerCodec.Message r = broker().call(m, Broker.CALL_TIMEOUT_MS);
            if (r.kind != BrokerCodec.HANDLE) {
                throw new IOException("sysd answered " + r.kind + " to a shared file");
            }
            try (ParcelFileDescriptor out = Broker.adopt(r, "w");
                    OutputStream os = new FileOutputStream(out.getFileDescriptor())) {
                // sysd tells the user when the share is abandoned for this.
                if (!ShareRules.copy(in, () -> ready(fd), os, r.size)) {
                    throw new IOException("the files are too large to share");
                }
                os.flush();
            }
        }
    }

    /** Whether {@code fd} has something to read, or ended, within {@link #QUIET_MS}. */
    private static boolean ready(AssetFileDescriptor fd) throws IOException {
        StructPollfd p = new StructPollfd();
        p.fd = fd.getFileDescriptor();
        p.events = (short) OsConstants.POLLIN;
        try {
            return Os.poll(new StructPollfd[] {p}, QUIET_MS) > 0;
        } catch (ErrnoException e) {
            throw new IOException("a shared file: " + e.getMessage(), e);
        }
    }

    private static void abandon(BrokerCodec.Caller caller, long share) {
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.SHARE_ABANDON, caller);
        m.request = share;
        try {
            broker().call(m, Broker.CALL_TIMEOUT_MS);
        } catch (IOException | RuntimeException e) {
            Slog.w(TAG, "abandon of a share of " + caller.packageName + ": " + e.getMessage());
        }
    }

    private static Broker broker() throws IOException {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        return b;
    }
}
