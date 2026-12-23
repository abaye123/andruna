package org.andruna.server;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.net.Uri;
import android.os.Build;
import android.os.Process;
import android.os.SystemClock;
import android.provider.CalendarContract;
import android.provider.Settings;
import android.util.Slog;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;

/**
 * Android to Windows (ADR 0160): an implicit intent that no installed
 * Android app handles goes to Windows' registered handler for its URI's
 * scheme, as on a phone the browser, mail or dialer app would take it.
 *
 * <p>The intents: {@code ACTION_VIEW} of a URI (any scheme sysd does not
 * deny: {@code https}, {@code mailto}, {@code tel}, {@code sms},
 * {@code geo}, {@code whatsapp}...), {@code ACTION_DIAL} of a
 * {@code tel:} URI, {@code ACTION_SENDTO} of a {@code mailto:} or
 * {@code sms:} URI (its subject and text extras added to the URI), and
 * {@code ACTION_SEND} of text to e-mail addresses
 * ({@code EXTRA_EMAIL}, without attachments) as a {@code mailto:} URI.
 * {@code ACTION_CALL} is never handed off: it would place a call without
 * the user. {@code market:} links open the store's web page.
 *
 * <p>Settings intents ({@code android.settings.*}, ADR 0186) go the same
 * way as {@code android.settings:<name>}: sysd knows which have a page in
 * Windows Settings and opens it, and which Andruna answers itself (ADR
 * 0202): the Google sign-in for "add an account", and a text for access
 * Andruna does not give. Apps cannot use that scheme in a URI. The pages
 * of special app accesses are Andruna's own question to the user
 * ({@link PermissionRequests}, ADR 0203); here they only resolve.
 *
 * <p>The handler is a system activity, {@link #ACTIVITY} of the system
 * package {@link #PACKAGE}: resolveActivity and queryIntentActivities
 * report it exactly when sysd says Windows has a usable handler for the
 * scheme (its label is that handler's name, {@code Google Chrome} or
 * {@code Outlook}), so apps that check before they start see what
 * startActivity will do. Android first ({@link Chooser}): the caller's own
 * activities, and for schemes other than {@code http} and {@code https} the
 * exported activities of other installed apps, win over Windows; when there
 * are several the user chooses, also Windows' handler. Web links of
 * other apps would need Android's domain verification, which Andruna does
 * not do yet; as on Android 12 and later for unverified links, they go to
 * the browser.
 */
final class UriHandoff {
    private static final String TAG = "AndrunaUriHandoff";

    static final String PACKAGE = "org.andruna.windowshandlers";
    static final String ACTIVITY = PACKAGE + ".WindowsHandler";
    static final String LABEL = "Windows default apps";
    /** As sysd's limit (crates/andruna-sysd/src/uri.rs). */
    static final int MAX_URI = 8192;
    /** How long sysd's answer about a scheme's handler is reused. */
    private static final long CACHE_MS = 5000;

    /** Schemes Android resolves itself: never asked of Windows. */
    private static final Set<String> ANDROID_SCHEMES = Set.of("content", "file",
            "android.resource", "android-app", "intent", "package", "android.settings",
            "android.event");

    /** The actions of android.provider.Settings, and their scheme towards sysd. */
    private static final String SETTINGS_ACTION = "android.settings.";
    private static final String SETTINGS_SCHEME = "android.settings:";
    /** Andruna's Google sign-in, for "add an account" (ADR 0202). */
    private static final String ADD_ACCOUNT = settings(Settings.ACTION_ADD_ACCOUNT);

    /** Windows' speech settings, by the name of Android's page (ADR 0239). */
    private static final String SPEECH = settings(SETTINGS_ACTION + "TTS_SETTINGS");

    private static final Map<String, Object[]> sHandlers = new HashMap<>();

    private UriHandoff() {}

    static ComponentName component() {
        return new ComponentName(PACKAGE, ACTIVITY);
    }

    // --- which intents ---------------------------------------------------------

    /**
     * The URI {@code intent} asks Windows to open when no Android app
     * handles it, or null when it is not an intent for Windows' handlers.
     */
    static String uriFor(Intent intent) {
        if (intent == null || intent.getSelector() != null || intent.getAction() == null) {
            return null;
        }
        ComponentName cn = intent.getComponent();
        if (cn != null && !cn.equals(component())) {
            return null;
        }
        boolean speech = SpeechPackage.opensSettings(intent);
        if (intent.getPackage() != null && !PACKAGE.equals(intent.getPackage()) && !speech) {
            return null;
        }
        Set<String> categories = intent.getCategories();
        if (categories != null) {
            for (String c : categories) {
                if (!Intent.CATEGORY_DEFAULT.equals(c) && !Intent.CATEGORY_BROWSABLE.equals(c)) {
                    return null;
                }
            }
        }
        if (speech) {
            // Windows installs its voices on its speech settings (ADR 0239).
            return SPEECH;
        }
        if (intent.getAction().startsWith(SETTINGS_ACTION)) {
            // Data (the package of some pages) has no place in Windows' pages.
            return Settings.ACTION_ADD_ACCOUNT.equals(intent.getAction()) && !allowsGoogle(intent)
                    ? null : settings(intent.getAction());
        }
        if (insertsEvent(intent)) {
            return event(intent);
        }
        Uri data = intent.getData();
        String scheme = data != null && data.getScheme() != null
                ? data.getScheme().toLowerCase(Locale.ROOT) : null;
        String uri;
        switch (intent.getAction()) {
            case Intent.ACTION_VIEW:
                if (scheme == null || intent.getType() != null) {
                    return null;
                }
                uri = "market".equals(scheme) ? market(data) : data.toString();
                break;
            case Intent.ACTION_DIAL:
                uri = "tel".equals(scheme) ? data.toString() : null;
                break;
            case Intent.ACTION_SENDTO:
                if ("mailto".equals(scheme)) {
                    uri = mailto(data.toString(), null, intent);
                } else if ("sms".equals(scheme) || "smsto".equals(scheme)
                        || "mms".equals(scheme) || "mmsto".equals(scheme)) {
                    uri = sms(data, intent);
                } else {
                    uri = null;
                }
                break;
            case Intent.ACTION_SEND:
                uri = send(intent);
                break;
            default:
                // ACTION_CALL among them: never without the user.
                return null;
        }
        if (uri == null || uri.length() > MAX_URI) {
            return null;
        }
        String s = Uri.parse(uri).getScheme();
        if (s == null || ANDROID_SCHEMES.contains(s.toLowerCase(Locale.ROOT))) {
            return null;
        }
        return uri;
    }

    /**
     * Whether "add an account" may add a Google account, the only type
     * there is: the intent names no types, or Google's among them.
     */
    private static boolean allowsGoogle(Intent intent) {
        String[] types = intent.getStringArrayExtra(Settings.EXTRA_ACCOUNT_TYPES);
        return types == null || types.length == 0
                || java.util.Arrays.asList(types).contains(AccountManagerService.GOOGLE);
    }

    /** Whether {@code intent} asks the calendar to add an event. */
    private static boolean insertsEvent(Intent intent) {
        if (!Intent.ACTION_INSERT.equals(intent.getAction())
                && !Intent.ACTION_EDIT.equals(intent.getAction())) {
            return false;
        }
        Uri data = intent.getData();
        // With an id it is an event of a calendar there is not.
        return data != null ? CalendarContract.Events.CONTENT_URI.equals(data)
                : "vnd.android.cursor.item/event".equals(intent.getType())
                        || "vnd.android.cursor.dir/event".equals(intent.getType());
    }

    private static String event(Intent i) {
        return CalendarEvents.uri(i.getStringExtra(CalendarContract.Events.TITLE),
                i.getStringExtra(CalendarContract.Events.EVENT_LOCATION),
                i.getStringExtra(CalendarContract.Events.DESCRIPTION),
                i.getStringExtra(CalendarContract.Events.RRULE),
                i.getLongExtra(CalendarContract.EXTRA_EVENT_BEGIN_TIME, -1),
                i.getLongExtra(CalendarContract.EXTRA_EVENT_END_TIME, -1),
                i.getBooleanExtra(CalendarContract.EXTRA_EVENT_ALL_DAY, false),
                System.currentTimeMillis(), java.time.ZoneId.systemDefault(), MAX_URI);
    }

    /** The URI sysd knows a settings action by; null for a malformed one. */
    private static String settings(String action) {
        String name = action.substring(SETTINGS_ACTION.length());
        if (name.isEmpty() || name.length() > 100) {
            return null;
        }
        for (int i = 0; i < name.length(); i++) {
            char c = name.charAt(i);
            if (!(c >= 'A' && c <= 'Z' || c >= 'a' && c <= 'z' || c == '_' || c == '.')) {
                return null;
            }
        }
        return SETTINGS_SCHEME + name;
    }

    /** Whether {@code uri} is a web link ({@code http} or {@code https}). */
    static boolean web(String uri) {
        String s = Uri.parse(uri).getScheme();
        return s != null && (s.equalsIgnoreCase("http") || s.equalsIgnoreCase("https"));
    }

    /**
     * The store's web page of a {@code market:} link: there is no store
     * app, and the web page is what the link shows.
     */
    static String market(Uri u) {
        String host = u.getHost();
        String q = u.getEncodedQuery();
        String query = q != null ? "?" + q : "";
        if ("details".equals(host)) {
            return "https://play.google.com/store/apps/details" + query;
        }
        if ("search".equals(host)) {
            return "https://play.google.com/store/search" + query;
        }
        if ("dev".equals(host)) {
            return "https://play.google.com/store/apps/dev" + query;
        }
        if ("apps".equals(host) && "/developer".equals(u.getPath())) {
            return "https://play.google.com/store/apps/developer" + query;
        }
        return null;
    }

    /** RFC 6068: {@code base} with the intent's cc, bcc, subject and text. */
    static String mailto(String base, String to, Intent intent) {
        StringBuilder b = new StringBuilder(base);
        if (to != null) {
            b.append(to);
        }
        List<String> params = new ArrayList<>();
        String[] cc = intent.getStringArrayExtra(Intent.EXTRA_CC);
        if (cc != null && cc.length > 0) {
            params.add("cc=" + join(cc));
        }
        String[] bcc = intent.getStringArrayExtra(Intent.EXTRA_BCC);
        if (bcc != null && bcc.length > 0) {
            params.add("bcc=" + join(bcc));
        }
        String subject = intent.getStringExtra(Intent.EXTRA_SUBJECT);
        if (subject != null) {
            params.add("subject=" + Uri.encode(subject));
        }
        CharSequence text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT);
        if (text != null) {
            params.add("body=" + Uri.encode(text.toString()));
        }
        for (String p : params) {
            b.append(b.indexOf("?") < 0 ? '?' : '&').append(p);
        }
        return b.toString();
    }

    private static String join(String[] addresses) {
        StringBuilder b = new StringBuilder();
        for (String a : addresses) {
            if (a == null || a.isEmpty()) {
                continue;
            }
            if (b.length() > 0) {
                b.append(',');
            }
            b.append(Uri.encode(a, "@"));
        }
        return b.toString();
    }

    /** {@code sms:<recipients>?body=<text>} (RFC 5724) of an SMS intent. */
    static String sms(Uri u, Intent intent) {
        String to = u.getSchemeSpecificPart();
        if (to == null) {
            to = "";
        }
        int q = to.indexOf('?');
        String recipients = q >= 0 ? to.substring(0, q) : to;
        String body = intent.getStringExtra("sms_body");
        if (body == null) {
            CharSequence t = intent.getCharSequenceExtra(Intent.EXTRA_TEXT);
            body = t != null ? t.toString() : null;
        }
        String uri = "sms:" + Uri.encode(recipients.replace("//", ""), "+,;");
        return body != null ? uri + "?body=" + Uri.encode(body) : uri;
    }

    /**
     * {@code ACTION_SEND} of text to {@code EXTRA_EMAIL}'s addresses as a
     * {@code mailto:} URI; null for anything else (a share without
     * addresses, or with attachments, which a mailto: URI cannot carry).
     */
    static String send(Intent intent) {
        String type = intent.getType();
        if (type == null || !(type.startsWith("text/") || type.equals("message/rfc822"))) {
            return null;
        }
        String[] to = intent.getStringArrayExtra(Intent.EXTRA_EMAIL);
        if (to == null || to.length == 0 || intent.hasExtra(Intent.EXTRA_STREAM)
                || intent.getClipData() != null && intent.getClipData().getItemCount() > 0
                        && intent.getClipData().getItemAt(0).getUri() != null) {
            return null;
        }
        return mailto("mailto:", join(to), intent);
    }

    // --- Windows' handlers ------------------------------------------------------

    /**
     * Whether other apps do not take {@code uri}: web links (see above) and
     * the pages of Windows Settings.
     */
    static boolean onlyWindows(String uri) {
        return web(uri) || uri.startsWith(SETTINGS_SCHEME);
    }

    /**
     * The name of Windows' handler for {@code uri}'s scheme, or for the
     * settings page it names (sysd's answer, reused for a few seconds), or
     * null when Windows has none Andruna may start.
     */
    static String handler(String uri, String callerPkg, int callingUid) {
        if (uri.startsWith(SETTINGS_SCHEME) && PermissionRequests.access(SETTINGS_ACTION
                + uri.substring(SETTINGS_SCHEME.length())) != null) {
            // PermissionRequests opens it, not Windows (ADR 0203).
            return PermissionRequests.PAGE_LABEL;
        }
        // Only the scheme matters to the question, except for settings.
        String asked = uri.startsWith(SETTINGS_SCHEME) ? uri
                : Uri.parse(uri).getScheme().toLowerCase(Locale.ROOT) + ":";
        long now = SystemClock.elapsedRealtime();
        synchronized (sHandlers) {
            Object[] c = sHandlers.get(asked);
            if (c != null && now - (Long) c[1] < CACHE_MS) {
                return (String) c[0];
            }
        }
        String name = null;
        boolean answered = false;
        Broker b = Broker.get(1000);
        if (b != null && callerPkg != null) {
            try {
                BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.URI_HANDOFF,
                        new BrokerCodec.Caller(callingUid, callerPkg));
                m.uri = asked;
                m.flag = false;
                BrokerCodec.Message r = b.call(m, Broker.CALL_TIMEOUT_MS);
                name = r.name != null && !r.name.isEmpty() ? r.name : LABEL;
                answered = true;
            } catch (java.io.FileNotFoundException | IllegalArgumentException e) {
                // No usable handler, or a scheme sysd denies.
                answered = true;
            } catch (IOException | RuntimeException e) {
                Slog.w(TAG, "cannot ask sysd about " + asked + " " + e.getMessage());
            }
        }
        if (answered) {
            synchronized (sHandlers) {
                sHandlers.put(asked, new Object[] {name, now});
            }
        }
        return name;
    }

    /**
     * Opens the Google sign-in when {@code uri} is "add an account", as
     * Android's settings page does it: the activity stays paused until the
     * sign-in ended and gets RESULT_OK when an account was added, else
     * RESULT_CANCELED. {@code source} is null for a start from no activity.
     * Returns false for every other address.
     */
    static boolean addAccount(ActivityTaskManagerService atm, String uri,
            BrokerCodec.Caller caller, ActivityTaskManagerService.ActivityRecord source,
            ActivityTaskManagerService.ActivityRecord result, String resultWho,
            int requestCode) {
        if (!ADD_ACCOUNT.equals(uri)) {
            return false;
        }
        if (source != null && !atm.hold(source)) {
            return true;
        }
        Slog.i(TAG, "add an account for " + caller.packageName);
        Thread t = new Thread(() -> {
            int code = Activity.RESULT_CANCELED;
            try {
                // sysd answers when the sign-in ended.
                open(caller, uri, 0);
                code = Activity.RESULT_OK;
            } catch (IOException | RuntimeException e) {
                Slog.i(TAG, "no account added for " + caller.packageName + ": "
                        + e.getMessage());
            }
            if (result != null) {
                atm.deliverResult(result, resultWho, requestCode, code, null);
            }
            if (source != null) {
                atm.release(source);
            }
        }, "andruna-add-account-" + caller.packageName);
        t.setDaemon(true);
        t.start();
        return true;
    }

    /** Asks sysd to open {@code uri} for the caller; throws as Broker.call does. */
    static void open(BrokerCodec.Caller caller, String uri) throws IOException {
        open(caller, uri, Broker.CALL_TIMEOUT_MS);
    }

    private static void open(BrokerCodec.Caller caller, String uri, long timeoutMs)
            throws IOException {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.URI_HANDOFF, caller);
        m.uri = uri;
        m.flag = true;
        b.call(m, timeoutMs);
    }

    // --- the system package ----------------------------------------------------

    static ApplicationInfo applicationInfo() {
        ApplicationInfo ai = new ApplicationInfo();
        ai.packageName = PACKAGE;
        ai.processName = "system";
        ai.uid = Process.SYSTEM_UID;
        ai.flags = ApplicationInfo.FLAG_SYSTEM | ApplicationInfo.FLAG_INSTALLED;
        ai.targetSdkVersion = Build.VERSION.SDK_INT;
        ai.minSdkVersion = Build.VERSION.SDK_INT;
        ai.enabled = true;
        ai.nonLocalizedLabel = LABEL;
        // Part of the platform: its resources are the platform's.
        ai.sourceDir = Packages.FRAMEWORK_RES;
        ai.publicSourceDir = Packages.FRAMEWORK_RES;
        ai.dataDir = "/data/system";
        ai.credentialProtectedDataDir = "/data/system";
        ai.deviceProtectedDataDir = "/data/system";
        return ai;
    }

    static PackageInfo packageInfo(int flags) {
        PackageInfo pi = new PackageInfo();
        pi.packageName = PACKAGE;
        pi.versionName = Build.VERSION.RELEASE;
        pi.setLongVersionCode(Build.VERSION.SDK_INT);
        pi.applicationInfo = applicationInfo();
        if ((flags & PackageManager.GET_ACTIVITIES) != 0) {
            pi.activities = new ActivityInfo[] {activityInfo(null)};
        }
        PlatformPackage.sign(pi, flags);
        return pi;
    }

    /** The handler activity, labeled with Windows' handler's name when known. */
    static ActivityInfo activityInfo(String handler) {
        ActivityInfo a = new ActivityInfo();
        a.packageName = PACKAGE;
        a.name = ACTIVITY;
        a.processName = "system";
        a.exported = true;
        a.enabled = true;
        a.launchMode = ActivityInfo.LAUNCH_MULTIPLE;
        a.nonLocalizedLabel = handler != null ? handler : LABEL;
        a.applicationInfo = applicationInfo();
        return a;
    }

    /** The handler as resolveActivity and queryIntentActivities report it. */
    static ResolveInfo resolveInfo(String handler, Intent intent, int flags) {
        ResolveInfo ri = new ResolveInfo();
        ri.activityInfo = activityInfo(handler);
        ri.nonLocalizedLabel = handler;
        ri.isDefault = true;
        ri.match = IntentFilter.MATCH_CATEGORY_SCHEME;
        if ((flags & PackageManager.GET_RESOLVED_FILTER) != 0) {
            IntentFilter f = new IntentFilter(intent.getAction());
            f.addCategory(Intent.CATEGORY_DEFAULT);
            f.addCategory(Intent.CATEGORY_BROWSABLE);
            String uri = uriFor(intent);
            if (uri != null && web(uri)) {
                // As a browser's filter: sign-in libraries take for a browser
                // only what has both schemes and no authority (ADR 0199).
                f.addDataScheme("http");
                f.addDataScheme("https");
            } else if (uri != null && uri.startsWith(CalendarEvents.SCHEME)) {
                try {
                    f.addDataType("vnd.android.cursor.dir/event");
                    f.addDataType("vnd.android.cursor.item/event");
                } catch (IntentFilter.MalformedMimeTypeException e) {
                    throw new AssertionError(e);
                }
            } else if (uri != null && !uri.startsWith(SETTINGS_SCHEME)) {
                f.addDataScheme(Uri.parse(uri).getScheme());
            }
            ri.filter = f;
        }
        return ri;
    }
}
