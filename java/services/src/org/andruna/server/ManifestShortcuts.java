package org.andruna.server;

import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.PackageParser;
import android.content.pm.ShortcutInfo;
import android.content.res.Resources;
import android.content.res.TypedArray;
import android.content.res.XmlResourceParser;
import android.os.Bundle;
import android.util.ArraySet;
import android.util.AttributeSet;
import android.util.Slog;
import android.util.TypedValue;
import android.util.Xml;

import com.android.internal.R;

import org.xmlpull.v1.XmlPullParser;
import org.xmlpull.v1.XmlPullParserException;

import java.io.IOException;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

/**
 * The shortcuts of an app's resources: the {@code <shortcuts>} file the
 * {@code android.app.shortcuts} metadata of its launcher activities names,
 * read by Android's rules (ShortcutParser). One that Android would skip (no
 * id, no label, no intent, an intent without an action, an id used before)
 * is skipped. Share targets are not read.
 */
final class ManifestShortcuts {
    private static final String TAG = "AndrunaShortcuts";
    private static final String METADATA = "android.app.shortcuts";

    private ManifestShortcuts() {}

    /** The shortcuts of {@code p} by id, in their order; empty when there are none. */
    static Map<String, ShortcutInfo> read(PackageParser.Package p, Resources res,
            int maxPerActivity) {
        Map<String, ShortcutInfo> out = new LinkedHashMap<>();
        for (PackageParser.Activity a : p.activities) {
            Bundle meta = a.metaData;
            int xml = meta != null && isLauncher(a) ? meta.getInt(METADATA) : 0;
            if (xml == 0) {
                continue;
            }
            try (XmlResourceParser parser = res.getXml(xml)) {
                read(parser, res, new ComponentName(p.packageName, a.info.name),
                        maxPerActivity, out);
            } catch (IOException | XmlPullParserException | RuntimeException e) {
                Slog.w(TAG, "cannot read the shortcuts of " + a.info.name, e);
            }
        }
        return out;
    }

    private static boolean isLauncher(PackageParser.Activity a) {
        for (PackageParser.ActivityIntentInfo i : a.intents) {
            if (i.hasAction(Intent.ACTION_MAIN) && i.hasCategory(Intent.CATEGORY_LAUNCHER)) {
                return true;
            }
        }
        return false;
    }

    private static void read(XmlResourceParser parser, Resources res, ComponentName activity,
            int max, Map<String, ShortcutInfo> out) throws IOException, XmlPullParserException {
        AttributeSet attrs = Xml.asAttributeSet(parser);
        ShortcutInfo current = null;
        List<Intent> intents = new ArrayList<>();
        Set<String> categories = new ArraySet<>();
        int rank = 0;
        int type;
        while ((type = parser.next()) != XmlPullParser.END_DOCUMENT) {
            int depth = parser.getDepth();
            String tag = parser.getName();
            if (type == XmlPullParser.END_TAG && depth == 2 && "shortcut".equals(tag)) {
                ShortcutInfo done = current;
                current = null;
                if (done == null || (done.isEnabled() && intents.isEmpty())) {
                    continue;
                }
                if (rank >= max) {
                    Slog.w(TAG, "more than " + max + " shortcuts in " + activity);
                    return;
                }
                if (!done.isEnabled()) {
                    intents.clear();
                    intents.add(new Intent(Intent.ACTION_VIEW));
                }
                // As TaskStackBuilder, and ShortcutParser.
                intents.get(0).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK
                        | Intent.FLAG_ACTIVITY_CLEAR_TASK
                        | Intent.FLAG_ACTIVITY_TASK_ON_HOME);
                done.setIntents(intents.toArray(new Intent[0]));
                if (!categories.isEmpty()) {
                    done.setCategories(new ArraySet<>(categories));
                }
                out.put(done.getId(), done);
                rank++;
                continue;
            }
            if (type != XmlPullParser.START_TAG) {
                continue;
            }
            if (depth == 2 && "shortcut".equals(tag)) {
                current = shortcut(attrs, res, activity, rank);
                if (current != null && out.containsKey(current.getId())) {
                    current = null;
                }
                intents.clear();
                categories.clear();
            } else if (depth == 3 && current != null && "intent".equals(tag)) {
                Intent intent = Intent.parseIntent(res, parser, attrs);
                if (intent.getAction() == null || intent.getAction().isEmpty()) {
                    current = null;
                } else {
                    intents.add(intent);
                }
            } else if (depth == 3 && current != null && "categories".equals(tag)) {
                TypedArray sa = res.obtainAttributes(attrs, R.styleable.ShortcutCategories);
                String name = sa.getNonResourceString(R.styleable.ShortcutCategories_name);
                sa.recycle();
                if (name != null && !name.isEmpty()) {
                    categories.add(name);
                }
            }
        }
    }

    private static ShortcutInfo shortcut(AttributeSet attrs, Resources res,
            ComponentName activity, int rank) {
        TypedArray sa = res.obtainAttributes(attrs, R.styleable.Shortcut);
        try {
            String id = sa.getType(R.styleable.Shortcut_shortcutId) == TypedValue.TYPE_STRING
                    ? sa.getNonResourceString(R.styleable.Shortcut_shortcutId) : null;
            int label = sa.getResourceId(R.styleable.Shortcut_shortcutShortLabel, 0);
            if (id == null || id.isEmpty() || label == 0) {
                Slog.w(TAG, "a shortcut of " + activity + " has no id or no label");
                return null;
            }
            boolean enabled = sa.getBoolean(R.styleable.Shortcut_enabled, true);
            int icon = sa.getResourceId(R.styleable.Shortcut_icon, 0);
            int flags = (enabled ? ShortcutInfo.FLAG_MANIFEST : ShortcutInfo.FLAG_DISABLED)
                    | ShortcutInfo.FLAG_IMMUTABLE
                    | (icon != 0 ? ShortcutInfo.FLAG_HAS_ICON_RES : 0);
            return new ShortcutInfo(Packages.USER, id, activity.getPackageName(), activity,
                    null /* icon */, null /* title */, label, null,
                    null /* text */, sa.getResourceId(R.styleable.Shortcut_shortcutLongLabel, 0),
                    null, null /* disabled message */,
                    sa.getResourceId(R.styleable.Shortcut_shortcutDisabledMessage, 0), null,
                    null /* categories */, null /* intents */, rank, null /* extras */,
                    System.currentTimeMillis(), flags, icon, null, null /* bitmap path */,
                    null /* icon uri */,
                    enabled ? ShortcutInfo.DISABLED_REASON_NOT_DISABLED
                            : ShortcutInfo.DISABLED_REASON_BY_APP,
                    null /* persons */, null /* locus */, null /* starting theme */,
                    null /* capabilities */);
        } finally {
            sa.recycle();
        }
    }
}
