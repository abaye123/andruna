package org.andruna.server;

import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.content.pm.ServiceInfo;
import android.content.res.Resources;
import android.content.res.XmlResourceParser;
import android.speech.RecognitionService;
import android.util.Slog;

import org.xmlpull.v1.XmlPullParser;
import org.xmlpull.v1.XmlPullParserException;

import java.io.IOException;

/**
 * The installed apps' speech recognition services (ADR 0285), and which is
 * the default ({@code Settings.Secure.VOICE_RECOGNITION_SERVICE}). Andruna
 * has none of its own.
 */
final class Recognizers {
    private static final String TAG = "AndrunaSpeech";

    private final Packages mPackages;

    Recognizers(Packages packages) {
        mPackages = packages;
    }

    private static Intent action() {
        return new Intent(RecognitionService.SERVICE_INTERFACE);
    }

    /**
     * The one the user installed first: Android takes one of them too when
     * none was chosen, and keeps it when others come. Null without any.
     */
    ComponentName byDefault() {
        ServiceInfo best = null;
        for (ResolveInfo ri : mPackages.query(action(), null, PackageManager.GET_META_DATA,
                true, false)) {
            ServiceInfo s = ri.serviceInfo;
            // Uids are given in the order of the installs.
            if (s != null && s.applicationInfo != null && s.exported && s.permission == null
                    && (best == null || s.applicationInfo.uid < best.applicationInfo.uid)
                    && selectable(s)) {
                best = s;
            }
        }
        return best != null ? new ComponentName(best.packageName, best.name) : null;
    }

    /** {@code android:selectableAsDefault} of its metadata; true when it says nothing. */
    private boolean selectable(ServiceInfo s) {
        int xml = s.metaData != null
                ? s.metaData.getInt(RecognitionService.SERVICE_META_DATA) : 0;
        ApplicationInfo app = mPackages.applicationInfo(s.packageName, 0);
        if (xml == 0 || app == null) {
            return true;
        }
        try {
            Resources res = Translucency.resources(app,
                    Resources.getSystem().getConfiguration());
            try (XmlResourceParser p = res.getXml(xml)) {
                for (int e = p.next(); e != XmlPullParser.END_DOCUMENT; e = p.next()) {
                    if (e == XmlPullParser.START_TAG) {
                        return p.getAttributeBooleanValue(
                                "http://schemas.android.com/apk/res/android",
                                "selectableAsDefault", true);
                    }
                }
            }
        } catch (IOException | XmlPullParserException | RuntimeException e) {
            Slog.w(TAG, "cannot read the metadata of " + s.packageName, e);
        }
        return true;
    }

    /**
     * The service {@code name} if the app {@code uid} may use it: one that
     * recognises speech, of that app or for others. Else null.
     */
    ServiceInfo usable(ComponentName name, int uid) {
        for (ResolveInfo ri : mPackages.query(action().setPackage(name.getPackageName()), null,
                0, true, false)) {
            ServiceInfo s = ri.serviceInfo;
            if (s != null && s.applicationInfo != null
                    && name.equals(new ComponentName(s.packageName, s.name))) {
                boolean own = s.applicationInfo.uid == uid;
                boolean may = s.exported && (s.permission == null
                        || Permissions.check(s.permission, uid)
                                == PackageManager.PERMISSION_GRANTED);
                return own || may ? s : null;
            }
        }
        return null;
    }
}
