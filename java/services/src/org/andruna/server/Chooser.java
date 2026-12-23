package org.andruna.server;

import android.app.ActivityManager;
import android.content.ComponentName;
import android.content.Intent;
import android.content.IntentSender;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.os.Bundle;
import android.service.chooser.ChooserResult;
import android.util.Slog;

import java.io.IOException;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.function.Consumer;

/**
 * Which activity an implicit intent goes to (ADR 0187, stage 4): the one
 * that handles it, or with several the one the user chooses, as Android's
 * ResolverActivity asks; and {@code ACTION_CHOOSER}, with which an app
 * wants the user to choose (the share sheet). There is no activity for
 * either: sysd asks with a dialog of the manager ({@code CHOOSE}) and keeps
 * what the user always wants.
 *
 * <p>Settings pages are not for other apps ({@link UriHandoff}): they go to
 * the caller's own activity or to Windows. So do web links, except to an
 * app the link's site named ({@link DomainRules}).
 * Windows' handler of a URI is offered beside several apps, and alone when
 * there is none; so is Windows' share sheet ({@link WindowsShare}) for what
 * an app shares, and in a chooser beside a single app too. A chooser that
 * offers the camera ({@link PictureCapture}) beside a picker asks which.
 */
final class Chooser {
    private static final String TAG = "AndrunaChooser";

    /** The activities of Android's platform package that ask. */
    private static final String RESOLVER = "com.android.internal.app.ResolverActivity";
    private static final String CHOOSER = "com.android.internal.app.ChooserActivity";

    private Chooser() {}

    /**
     * An activity, or (without one) Windows' handler or share sheet, the
     * camera window or the file dialog, that takes an intent.
     */
    static final class Target {
        /** What takes it without an activity; null for an app. */
        private final ComponentName mOurs;
        final Intent intent;
        final ActivityInfo app;
        /** The URI for Windows, and its handler's name; null for anything else. */
        final String uri;
        final String handler;

        private Target(Intent intent, ActivityInfo app, String uri, String handler) {
            this.intent = intent;
            this.app = app;
            this.uri = uri;
            this.handler = handler;
            mOurs = app != null ? null
                    : uri != null ? UriHandoff.component() : WindowsShare.component();
        }

        private Target(Intent intent, ComponentName ours) {
            this.intent = intent;
            app = null;
            uri = null;
            handler = null;
            mOurs = ours;
        }

        /** Whether this is Windows' share sheet (ADR 0229). */
        boolean share() {
            return WindowsShare.component().equals(mOurs);
        }

        /** Whether this is the camera window (ADR 0240). */
        boolean camera() {
            return PictureCapture.component().equals(mOurs);
        }

        /** Whether this is the file dialog ({@link Pickers}). */
        boolean picker() {
            return Pickers.component().equals(mOurs);
        }

        private ComponentName component() {
            return app != null ? new ComponentName(app.packageName, app.name) : mOurs;
        }
    }

    /** What the user is asked. */
    static final class Question {
        final List<Target> targets;
        /** The app's own title, or "". */
        String title = "";
        /** What an "Always" is about; "": it is not offered. */
        String key = "";
        /** Hear which app was chosen ({@code Intent.createChooser}'s sender); or null. */
        IntentSender chosen;
        IntentSender result;

        private Question(List<Target> targets) {
            this.targets = targets;
        }
    }

    // --- what handles an intent --------------------------------------------------

    /** Whether {@code intent} asks for the chooser. */
    static boolean matches(Intent intent) {
        return intent != null && Intent.ACTION_CHOOSER.equals(intent.getAction())
                && (intent.getComponent() == null || ours(intent.getComponent()))
                && (intent.getPackage() == null
                        || Packages.FRAMEWORK.equals(intent.getPackage()));
    }

    /** Whether {@code cn} is what {@link #info} reported. */
    static boolean ours(ComponentName cn) {
        return cn != null && Packages.FRAMEWORK.equals(cn.getPackageName())
                && (RESOLVER.equals(cn.getClassName()) || CHOOSER.equals(cn.getClassName()));
    }

    /**
     * The picker's intent in the chooser {@code intent}, or null: an app
     * that lets the user choose with what to pick a file gets Windows' file
     * dialog ({@link Pickers}), the one thing that picks here. Not when the
     * app offers the camera too.
     */
    static Intent picker(Intent intent) {
        Intent target = matches(intent)
                ? intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class) : null;
        if (Pickers.action(target) == 0) {
            return null;
        }
        List<Intent> others = new ArrayList<>(intents(intent, Intent.EXTRA_INITIAL_INTENTS));
        others.addAll(intents(intent, Intent.EXTRA_ALTERNATE_INTENTS));
        return others.stream().anyMatch(PictureCapture::takes) ? null : target;
    }

    /**
     * What takes the implicit {@code intent} of {@code packageName} (null:
     * the user's, which does not go back to Windows). {@code all}: also
     * Windows' handler beside a single app, which otherwise wins over it.
     */
    static List<Target> targets(Packages packages, String packageName, int uid, Intent intent,
            String type, boolean defaultOnly, boolean all) {
        if (packageName != null && PictureCapture.takes(intent)) {
            // Only the system's camera takes pictures for apps, as since
            // Android 11.
            return List.of(new Target(intent, PictureCapture.component()));
        }
        if (packageName != null && Pickers.action(intent) != 0) {
            return List.of(new Target(intent, Pickers.component()));
        }
        String uri = packageName != null ? UriHandoff.uriFor(intent) : null;
        List<Target> out = new ArrayList<>();
        if (WindowsShare.component().equals(intent.getComponent())) {
            // An app that lists the targets itself names the one chosen.
            return packageName != null && WindowsShare.takes(intent)
                    ? List.of(new Target(intent, null, null, null)) : List.of();
        }
        if (!UriHandoff.PACKAGE.equals(intent.getPackage()) && intent.getComponent() == null) {
            ActivityInfo own = packageName != null
                    ? packages.resolveActivity(packageName, intent) : null;
            if (uri == null || !UriHandoff.onlyWindows(uri)) {
                List<ChooserRules.Match<ActivityInfo>> matches = new ArrayList<>();
                for (ResolveInfo ri : packages.query(intent, type, 0, false, defaultOnly)) {
                    ActivityInfo a = ri.activityInfo;
                    if (a != null) {
                        matches.add(new ChooserRules.Match<>(a, a.packageName, a.name,
                                a.packageName.equals(packageName), a.exported,
                                a.permission == null || Permissions.check(a.permission, uid)
                                        == PackageManager.PERMISSION_GRANTED));
                    }
                }
                for (ActivityInfo a : ChooserRules.offered(matches)) {
                    out.add(new Target(intent, a, null, null));
                }
            }
            if (out.isEmpty() && own != null) {
                out.add(new Target(intent, own, null, null));
            }
            if (out.isEmpty() && uri != null && UriHandoff.web(uri)) {
                ActivityInfo verified = verified(packages, uid, intent, type, defaultOnly);
                if (verified != null) {
                    out.add(new Target(intent, verified, null, null));
                }
            }
        }
        if (uri != null && (all || out.size() != 1)) {
            String handler = UriHandoff.handler(uri, packageName, uid);
            if (handler != null) {
                out.add(new Target(intent, null, uri, handler));
            }
        }
        if (packageName != null && (all || out.size() != 1) && WindowsShare.takes(intent)) {
            out.add(new Target(intent, null, null, null));
        }
        return out;
    }

    /**
     * The activity of the app that the site of the web link {@code intent}
     * named (ADR 0249), or null: the link is the browser's.
     */
    private static ActivityInfo verified(Packages packages, int uid, Intent intent, String type,
            boolean defaultOnly) {
        List<DomainRules.Match<ActivityInfo>> matches = new ArrayList<>();
        for (ResolveInfo ri : packages.query(intent, type, 0, false, defaultOnly)) {
            ActivityInfo a = ri.activityInfo;
            if (a != null && a.exported && (a.permission == null
                    || Permissions.check(a.permission, uid)
                            == PackageManager.PERMISSION_GRANTED)) {
                matches.add(new DomainRules.Match<>(a, a.packageName));
            }
        }
        return DomainRules.choose(matches, intent.getData().getHost(), packages::links);
    }

    /** Whether {@code cn} is Windows' handler, its share sheet, the camera or the file dialog. */
    static boolean windows(ComponentName cn) {
        return UriHandoff.component().equals(cn) || WindowsShare.component().equals(cn)
                || PictureCapture.component().equals(cn) || Pickers.component().equals(cn);
    }

    /** {@code intent} without the component {@link #info} gave the app. */
    static Intent implicit(Intent intent) {
        if (!ours(intent.getComponent())) {
            return intent;
        }
        Intent i = new Intent(intent).setComponent(null);
        return Packages.FRAMEWORK.equals(i.getPackage()) ? i.setPackage(null) : i;
    }

    /** The question which of {@code targets} takes {@code intent}. */
    static Question which(List<Target> targets, Intent intent, String type) {
        Question q = new Question(targets);
        q.key = ChooserRules.key(intent.getAction(), type != null ? type : intent.getType(),
                intent.getScheme());
        return q;
    }

    /** What the chooser {@code intent} of {@code packageName} asks. */
    static Question of(Packages packages, String packageName, int uid, Intent intent) {
        Set<ComponentName> excluded = new HashSet<>();
        ComponentName[] without = intent.getParcelableArrayExtra(
                Intent.EXTRA_EXCLUDE_COMPONENTS, ComponentName.class);
        if (without != null) {
            excluded.addAll(List.of(without));
        }
        List<Target> targets = new ArrayList<>();
        // The app's own suggestions come first.
        for (Intent i : intents(intent, Intent.EXTRA_INITIAL_INTENTS)) {
            if (i.getComponent() != null && !windows(i.getComponent())) {
                ActivityInfo a = packages.resolveActivity(i.getComponent().getPackageName(), i);
                if (a != null && (a.exported || a.packageName.equals(packageName))) {
                    add(targets, excluded, new Target(i, a, null, null));
                }
            } else {
                List<Target> t = targets(packages, packageName, uid, i, i.getType(), true, false);
                if (!t.isEmpty()) {
                    add(targets, excluded, t.get(0));
                }
            }
        }
        List<Intent> asked = new ArrayList<>();
        Intent target = intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class);
        if (target != null) {
            asked.add(target);
        }
        asked.addAll(intents(intent, Intent.EXTRA_ALTERNATE_INTENTS));
        Bundle replacements = intent.getBundleExtra(Intent.EXTRA_REPLACEMENT_EXTRAS);
        for (Intent i : asked) {
            boolean explicit = i.getComponent() != null && !windows(i.getComponent());
            ActivityInfo named = explicit
                    ? packages.resolveActivity(i.getComponent().getPackageName(), i) : null;
            List<Target> found = !explicit
                    ? targets(packages, packageName, uid, i, i.getType(), true, true)
                    : named != null && (named.exported || named.packageName.equals(packageName))
                            ? List.of(new Target(i, named, null, null)) : List.of();
            for (Target t : found) {
                add(targets, excluded, t.camera() || t.picker() ? t
                        : new Target(shared(i, t.app, replacements), t.app, t.uri, t.handler));
            }
        }
        // What the app itself may not start is not for it to offer.
        targets.removeIf(t -> t.app != null && denied(t.app, uid) != null);
        Question q = new Question(targets);
        CharSequence title = intent.getCharSequenceExtra(Intent.EXTRA_TITLE);
        q.title = title != null ? title.toString() : "";
        q.chosen = intent.getParcelableExtra(Intent.EXTRA_CHOSEN_COMPONENT_INTENT_SENDER,
                IntentSender.class);
        q.result = intent.getParcelableExtra(Intent.EXTRA_CHOOSER_RESULT_INTENT_SENDER,
                IntentSender.class);
        return q;
    }

    /** Whether the single target of the chooser {@code intent} starts without a question. */
    static boolean launchesSingle(Intent intent) {
        return intent.getBooleanExtra(Intent.EXTRA_AUTO_LAUNCH_SINGLE_CHOICE, true);
    }

    private static List<Intent> intents(Intent intent, String extra) {
        Intent[] all = intent.getParcelableArrayExtra(extra, Intent.class);
        List<Intent> out = new ArrayList<>();
        for (Intent i : all != null ? all : new Intent[0]) {
            if (i != null) {
                out.add(i);
            }
        }
        return out;
    }

    /** Adds {@code t} unless it is there already or the app does not want it. */
    private static void add(List<Target> targets, Set<ComponentName> excluded, Target t) {
        if (excluded.add(t.component())) {
            targets.add(t);
        }
    }

    /**
     * {@code intent} for the activity {@code a}, as ChooserActivity sends
     * it: with the extras the app has for that package, and what is shared
     * in a task of its own.
     */
    private static Intent shared(Intent intent, ActivityInfo a, Bundle replacements) {
        Intent out = new Intent(intent);
        Bundle extras = a != null && replacements != null
                ? replacements.getBundle(a.packageName) : null;
        if (extras != null) {
            out.putExtras(extras);
        }
        if (Intent.ACTION_SEND.equals(out.getAction())
                || Intent.ACTION_SEND_MULTIPLE.equals(out.getAction())) {
            out.addFlags(Intent.FLAG_ACTIVITY_NEW_DOCUMENT | Intent.FLAG_ACTIVITY_MULTIPLE_TASK);
        }
        return out;
    }

    /** Why the app {@code uid} may not start the activity {@code a}, or null. */
    static String denied(ActivityInfo a, int uid) {
        return a.applicationInfo != null && a.applicationInfo.uid == uid ? null
                : !a.exported ? "it is not exported"
                : a.permission != null && Permissions.check(a.permission, uid)
                        != PackageManager.PERMISSION_GRANTED ? "it requires " + a.permission
                : null;
    }

    /** What the package manager reports when the user will be asked. */
    static ResolveInfo info(boolean chooser) {
        ActivityInfo a = new ActivityInfo();
        a.packageName = Packages.FRAMEWORK;
        a.name = chooser ? CHOOSER : RESOLVER;
        a.processName = "system";
        a.exported = true;
        a.enabled = true;
        a.launchMode = ActivityInfo.LAUNCH_MULTIPLE;
        a.applicationInfo = PlatformPackage.applicationInfo();
        ResolveInfo ri = new ResolveInfo();
        ri.activityInfo = a;
        ri.isDefault = true;
        return ri;
    }

    // --- asking --------------------------------------------------------------------

    /**
     * Asks the user of {@code caller} on a thread of its own and gives
     * {@code answer} the chosen target, or null when the dialog was closed
     * or could not be shown.
     */
    static void ask(BrokerCodec.Caller caller, Question q, Consumer<Target> answer) {
        Thread t = new Thread(() -> {
            Target chosen = null;
            try {
                chosen = answer(caller, q);
            } catch (IOException | RuntimeException e) {
                Slog.w(TAG, "chooser for " + caller.packageName + " failed: " + e.getMessage());
            }
            Slog.i(TAG, "chooser for " + caller.packageName + " (" + q.targets.size()
                    + " targets): " + (chosen == null ? "closed"
                            : chosen.component().flattenToShortString()));
            if (chosen != null && !chosen.share()) {
                // Of Windows' share sheet once something was chosen there.
                tell(q, chosen, caller.uid);
            }
            answer.accept(chosen);
        }, "andruna-chooser-" + caller.packageName);
        t.setDaemon(true);
        t.start();
    }

    private static Target answer(BrokerCodec.Caller caller, Question q) throws IOException {
        Broker b = Broker.get(Broker.CALL_TIMEOUT_MS);
        if (b == null) {
            throw new IOException("sysd's broker channel is not connected");
        }
        BrokerCodec.Message m = BrokerCodec.call(BrokerCodec.CHOOSE, caller);
        m.name = q.title;
        m.mode = q.key;
        m.targets = new ArrayList<>();
        for (Target t : q.targets) {
            m.targets.add(t.app != null
                    ? new BrokerCodec.ChooseTarget(t.app.packageName, t.app.name, "")
                    : t.uri == null
                            ? new BrokerCodec.ChooseTarget("", t.component().getClassName(), "")
                    : new BrokerCodec.ChooseTarget("", UriHandoff.ACTIVITY, t.handler));
        }
        BrokerCodec.Message r = b.call(m, 0);
        return r.kind == BrokerCodec.CHOSEN && r.index >= 0 && r.index < q.targets.size()
                ? q.targets.get(r.index) : null;
    }

    /** Tells the app that asked which app was chosen. */
    static void tell(Question q, Target chosen, int uid) {
        ComponentName cn = chosen.component();
        send(q.chosen, new Intent().putExtra(Intent.EXTRA_CHOSEN_COMPONENT, cn), uid);
        // createChooser gives its sender as this one; the component is there
        // for apps that know only the older extra.
        send(q.result, new Intent().putExtra(Intent.EXTRA_CHOSEN_COMPONENT, cn)
                .putExtra(Intent.EXTRA_CHOOSER_RESULT,
                        new ChooserResult(ChooserResult.CHOOSER_RESULT_SELECTED_COMPONENT, cn,
                                false)), uid);
    }

    private static void send(IntentSender to, Intent fillIn, int uid) {
        IntentSenders.Sender sender = to != null ? IntentSenders.of(to.getTarget()) : null;
        if (sender == null) {
            return;
        }
        int r = sender.dispatch(0, fillIn, null, null, null, new IntentSenders.Caller(uid));
        if (r < ActivityManager.START_SUCCESS) {
            Slog.w(TAG, "the sender for the chosen app was not sent: " + r);
        }
    }
}
