package org.andruna.server;

import android.content.ComponentName;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.Process;
import android.speech.tts.TextToSpeech;

/**
 * The text to speech engine of the system, {@code org.andruna.speech} (ADR
 * 0239): the package apps find when they look for engines, whose service is
 * the voices installed in Windows ({@link TextToSpeechManagerService}). It
 * is always there, also when Windows has no voice, as a phone's engine
 * without voice data.
 *
 * <p>A system package of the platform as {@link WebViewPackage}. Its
 * service cannot be bound with {@code bindService}: TextToSpeech, which
 * asks {@code texttospeech}, is its only door. Its activity answers
 * {@code ACTION_CHECK_TTS_DATA} without a screen; what installs voices is
 * Windows' speech settings ({@link UriHandoff}).
 */
final class SpeechPackage {
    static final String NAME = "org.andruna.speech";
    static final String LABEL = "Windows voices";
    private static final String SERVICE = NAME + ".WindowsSpeechService";
    private static final String CHECK = NAME + ".CheckVoiceData";
    /** The settings app's page, which TextToSpeech has no constant for. */
    private static final String SETTINGS = "com.android.settings.TTS_SETTINGS";

    private SpeechPackage() {}

    static ComponentName service() {
        return new ComponentName(NAME, SERVICE);
    }

    static ComponentName checkActivity() {
        return new ComponentName(NAME, CHECK);
    }

    /** Whether the engine takes {@code intent}, an implicit one of any app's. */
    private static boolean forUs(Intent intent) {
        return intent.getSelector() == null && intent.getData() == null
                && (intent.getPackage() == null || NAME.equals(intent.getPackage()));
    }

    /** Whether {@code intent} finds the engine's service. */
    static boolean servedBy(Intent intent) {
        if (intent == null) {
            return false;
        }
        return intent.getComponent() != null ? service().equals(intent.getComponent())
                : TextToSpeech.Engine.INTENT_ACTION_TTS_SERVICE.equals(intent.getAction())
                        && forUs(intent);
    }

    /** Whether {@code intent} asks which voices are installed. */
    static boolean checksData(Intent intent) {
        if (intent == null) {
            return false;
        }
        return intent.getComponent() != null ? checkActivity().equals(intent.getComponent())
                : TextToSpeech.Engine.ACTION_CHECK_TTS_DATA.equals(intent.getAction())
                        && forUs(intent);
    }

    /** Whether {@code intent} opens the settings for voices, or installs some. */
    static boolean opensSettings(Intent intent) {
        return (TextToSpeech.Engine.ACTION_INSTALL_TTS_DATA.equals(intent.getAction())
                || SETTINGS.equals(intent.getAction())) && forUs(intent);
    }

    static ApplicationInfo applicationInfo() {
        ApplicationInfo ai = new ApplicationInfo();
        ai.packageName = NAME;
        ai.processName = NAME;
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
        pi.packageName = NAME;
        pi.versionName = Build.VERSION.RELEASE;
        pi.setLongVersionCode(Build.VERSION.SDK_INT);
        pi.applicationInfo = applicationInfo();
        if ((flags & PackageManager.GET_SERVICES) != 0) {
            pi.services = new ServiceInfo[] {serviceInfo()};
        }
        if ((flags & PackageManager.GET_ACTIVITIES) != 0) {
            pi.activities = new ActivityInfo[] {activityInfo()};
        }
        PlatformPackage.sign(pi, flags);
        return pi;
    }

    static ServiceInfo serviceInfo() {
        ServiceInfo si = new ServiceInfo();
        si.packageName = NAME;
        si.name = SERVICE;
        si.processName = NAME;
        si.exported = true;
        si.enabled = true;
        si.nonLocalizedLabel = LABEL;
        si.applicationInfo = applicationInfo();
        return si;
    }

    static ActivityInfo activityInfo() {
        ActivityInfo a = new ActivityInfo();
        a.packageName = NAME;
        a.name = CHECK;
        a.processName = NAME;
        a.exported = true;
        a.enabled = true;
        a.launchMode = ActivityInfo.LAUNCH_MULTIPLE;
        a.nonLocalizedLabel = LABEL;
        a.applicationInfo = applicationInfo();
        return a;
    }

    /** The service, as queryIntentServices reports it. */
    static ResolveInfo resolveService(int flags) {
        ResolveInfo ri = new ResolveInfo();
        ri.serviceInfo = serviceInfo();
        return filtered(ri, TextToSpeech.Engine.INTENT_ACTION_TTS_SERVICE, flags);
    }

    /** The activity of {@code ACTION_CHECK_TTS_DATA}, as resolveActivity reports it. */
    static ResolveInfo resolveCheck(int flags) {
        ResolveInfo ri = new ResolveInfo();
        ri.activityInfo = activityInfo();
        return filtered(ri, TextToSpeech.Engine.ACTION_CHECK_TTS_DATA, flags);
    }

    private static ResolveInfo filtered(ResolveInfo ri, String action, int flags) {
        ri.nonLocalizedLabel = LABEL;
        ri.isDefault = true;
        ri.match = IntentFilter.MATCH_CATEGORY_EMPTY;
        if ((flags & PackageManager.GET_RESOLVED_FILTER) != 0) {
            ri.filter = new IntentFilter(action);
            ri.filter.addCategory(Intent.CATEGORY_DEFAULT);
        }
        return ri;
    }
}
