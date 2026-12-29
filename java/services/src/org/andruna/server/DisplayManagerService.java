package org.andruna.server;

import android.app.WindowConfiguration;
import android.content.res.Configuration;
import android.graphics.Rect;
import android.hardware.OverlayProperties;
import android.hardware.display.DisplayManagerGlobal;
import android.hardware.display.IDisplayManager;
import android.hardware.display.IDisplayManagerCallback;
import android.hardware.display.WifiDisplayStatus;
import android.os.Binder;
import android.os.IBinder;
import android.os.LocaleList;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.Slog;
import android.view.Display;
import android.view.DisplayInfo;
import android.view.Surface;

import org.andruna.server.gen.UnsupportedIDisplayManager;

import java.util.ArrayList;
import java.util.List;

/**
 * {@code display}: display 0, the default display, always on. For an app it
 * is the monitor its task window is on (size in pixels, density from the
 * effective DPI per ADR 0031, refresh rate; ADR 0088); for a process
 * without a task window, the PC's primary monitor. No HDR and no wide
 * color gamut are reported. When an app's task window moves to another
 * monitor, its callbacks get {@code EVENT_DISPLAY_BASIC_CHANGED} (and
 * {@code EVENT_DISPLAY_REFRESH_RATE_CHANGED} when the rate differs), as
 * DisplayManagerService delivers them.
 *
 * <p>Implemented: getDisplayInfo, getDisplayIds, registerCallback,
 * registerCallbackWithEventMask, getPreferredWideGamutColorSpaceId (sRGB:
 * no wide color gamut is reported), getOverlaySupport (libgui's default
 * properties: no hardware overlays, so HWUI composes every layer itself).
 * Other
 * methods: Android's unsupported path.
 */
public final class DisplayManagerService extends UnsupportedIDisplayManager
        implements Control.TaskListener {
    public static final String NAME = "display";
    private static final String TAG = "AndrunaDisplay";
    /** registerCallback's events (DisplayManagerService's default mask). */
    private static final long DEFAULT_EVENTS = DisplayManagerGlobal.INTERNAL_EVENT_FLAG_DISPLAY_ADDED
            | DisplayManagerGlobal.INTERNAL_EVENT_FLAG_DISPLAY_BASIC_CHANGED
            | DisplayManagerGlobal.INTERNAL_EVENT_FLAG_DISPLAY_REMOVED;

    private final Control mControl;
    private final Coverage mCoverage;

    /** A registered callback and whose it is. */
    private static final class Callback implements IBinder.DeathRecipient {
        final IDisplayManagerCallback callback;
        final int uid;
        final long events;
        final List<Callback> owner;

        Callback(IDisplayManagerCallback callback, int uid, long events, List<Callback> owner) {
            this.callback = callback;
            this.uid = uid;
            this.events = events;
            this.owner = owner;
        }

        @Override
        public void binderDied() {
            synchronized (owner) {
                owner.remove(this);
            }
        }
    }

    private final List<Callback> mCallbacks = new ArrayList<>();
    /** The display each app was last told about, by package. */
    private final java.util.Map<String, Control.DisplaySpec> mLast = new java.util.HashMap<>();

    public DisplayManagerService(Control control) {
        super(Permissions.Enforcer.INSTANCE);
        mControl = control;
        mCoverage = new Coverage(NAME, getClass(), IDisplayManager.Stub.class);
        control.addTaskListener(this);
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

    /** The display the window of the process {@code pid} is on. */
    Control.DisplaySpec displayOf(int pid) {
        ProcessRun run = mControl.runs().of(pid);
        return mControl.displayFor(run != null ? run.key : null);
    }

    /** RefreshRateSelector's rates for the frame rate categories. */
    private static final float NORMAL_FRAME_RATE = 60f;
    private static final float HIGH_FRAME_RATE = 90f;

    /** The display's DisplayInfo. */
    public static DisplayInfo info(Control.DisplaySpec s) {
        DisplayInfo d = new DisplayInfo();
        d.layerStack = 0;
        d.flags = Display.FLAG_SUPPORTS_PROTECTED_BUFFERS | Display.FLAG_TRUSTED;
        d.type = Display.TYPE_INTERNAL;
        d.displayId = Display.DEFAULT_DISPLAY;
        d.displayGroupId = 0;
        d.name = "Built-in Screen";
        d.uniqueId = "local:0";
        d.appWidth = s.width;
        d.appHeight = s.height;
        d.logicalWidth = s.width;
        d.logicalHeight = s.height;
        int small = Math.min(s.width, s.height);
        int large = Math.max(s.width, s.height);
        d.smallestNominalAppWidth = small;
        d.smallestNominalAppHeight = small;
        d.largestNominalAppWidth = large;
        d.largestNominalAppHeight = large;
        d.rotation = Surface.ROTATION_0;
        // One mode, the monitor's current one; its id is the one the
        // display event channel's mode changes carry (ADR 0087).
        Display.Mode mode = new Display.Mode(1, s.width, s.height, s.refreshRate);
        d.modeId = 1;
        d.renderFrameRate = s.refreshRate;
        d.defaultModeId = 1;
        d.userPreferredModeId = 1;
        d.supportedModes = new Display.Mode[] {mode};
        d.supportedRefreshRates = new float[] {s.refreshRate};
        // What an app that picks its own frame rate asks for
        // (Display.getSuggestedFrameRate, getFrameRateVelocityMapping):
        // SurfaceFlinger's rates of its two categories, the same for every
        // display, and Android's mapping for a display that names none.
        d.frameRateCategoryRate = new android.view.FrameRateCategoryRate(
                NORMAL_FRAME_RATE, HIGH_FRAME_RATE);
        d.frameRateVelocityMapping = java.util.List.of(
                new android.view.FrameRateVelocityPoint(60f, 0f),
                new android.view.FrameRateVelocityPoint(80f, 125f),
                new android.view.FrameRateVelocityPoint(120f, 300f));
        d.colorMode = Display.COLOR_MODE_DEFAULT;
        d.supportedColorModes = new int[] {Display.COLOR_MODE_DEFAULT};
        // No HDR: Display.getHdrCapabilities reports none.
        d.hdrCapabilities = null;
        int density = s.densityDpi();
        d.logicalDensityDpi = density;
        d.physicalXDpi = density;
        d.physicalYDpi = density;
        d.appVsyncOffsetNanos = 0;
        d.presentationDeadlineNanos = (long) (1_000_000_000L / Math.max(1f, s.refreshRate));
        d.state = Display.STATE_ON;
        d.committedState = Display.STATE_ON;
        d.ownerUid = android.os.Process.SYSTEM_UID;
        d.ownerPackageName = "android";
        d.installOrientation = Surface.ROTATION_0;
        d.brightnessMinimum = 0f;
        d.brightnessMaximum = 1f;
        d.brightnessDefault = 0.5f;
        d.canHostTasks = true;
        return d;
    }

    /** The global configuration of the display (density from its DPI). */
    public static Configuration configuration(Control.DisplaySpec s) {
        Configuration c = new Configuration();
        c.setToDefaults();
        c.densityDpi = s.densityDpi();
        float scale = c.densityDpi / (float) android.util.DisplayMetrics.DENSITY_DEFAULT;
        c.screenWidthDp = (int) (s.width / scale + 0.5f);
        c.screenHeightDp = (int) (s.height / scale + 0.5f);
        c.smallestScreenWidthDp = Math.min(c.screenWidthDp, c.screenHeightDp);
        c.orientation = s.width > s.height ? Configuration.ORIENTATION_LANDSCAPE
                : Configuration.ORIENTATION_PORTRAIT;
        int size = c.smallestScreenWidthDp >= 720 ? Configuration.SCREENLAYOUT_SIZE_XLARGE
                : c.smallestScreenWidthDp >= 600 ? Configuration.SCREENLAYOUT_SIZE_LARGE
                : Configuration.SCREENLAYOUT_SIZE_NORMAL;
        c.screenLayout = size | Configuration.SCREENLAYOUT_LONG_NO;
        // The system locales (the user's Windows languages, ADR 0139); the
        // layout direction follows the first, as on a phone (right to left
        // for Hebrew).
        c.setLocales(LocaleList.getDefault());
        c.uiMode = Configuration.UI_MODE_TYPE_NORMAL | Configuration.UI_MODE_NIGHT_NO;
        // A PC has a keyboard and no navigation keys. The task window's
        // configuration says the same with more care (ADR 0031); this one is
        // for a process without a window, which gets no undefined values on
        // Android either.
        c.touchscreen = SystemFeatures.touchscreen();
        c.navigation = Configuration.NAVIGATION_NONAV;
        c.navigationHidden = Configuration.NAVIGATIONHIDDEN_NO;
        c.keyboard = Configuration.KEYBOARD_QWERTY;
        c.keyboardHidden = Configuration.KEYBOARDHIDDEN_NO;
        c.hardKeyboardHidden = Configuration.HARDKEYBOARDHIDDEN_NO;
        Rect bounds = new Rect(0, 0, s.width, s.height);
        c.windowConfiguration.setBounds(bounds);
        c.windowConfiguration.setAppBounds(bounds);
        c.windowConfiguration.setMaxBounds(bounds);
        c.windowConfiguration.setWindowingMode(WindowConfiguration.WINDOWING_MODE_FULLSCREEN);
        c.windowConfiguration.setDisplayRotation(Surface.ROTATION_0);
        c.seq = 1;
        return c;
    }

    /**
     * No Wi-Fi display support (MediaRouter reads it at start, ADR 0139):
     * the feature is unavailable and there are no displays.
     */
    @Override
    public WifiDisplayStatus getWifiDisplayStatus() {
        return new WifiDisplayStatus();
    }

    @Override
    public DisplayInfo getDisplayInfo(int displayId) {
        if (displayId != Display.DEFAULT_DISPLAY) {
            return null;
        }
        return info(displayOf(Binder.getCallingPid()));
    }

    @Override
    public int[] getDisplayIds(boolean includeDisabled) {
        return new int[] {Display.DEFAULT_DISPLAY};
    }

    @Override
    public void registerCallback(IDisplayManagerCallback callback) {
        registerCallbackWithEventMask(callback, DEFAULT_EVENTS);
    }

    @Override
    public void registerCallbackWithEventMask(IDisplayManagerCallback callback, long eventsMask) {
        if (callback == null) {
            return;
        }
        Callback c = new Callback(callback, Binder.getCallingUid(), eventsMask, mCallbacks);
        try {
            callback.asBinder().linkToDeath(c, 0);
        } catch (RemoteException e) {
            return; // already dead
        }
        synchronized (mCallbacks) {
            mCallbacks.add(c);
        }
    }

    @Override
    public void onTaskDisplay(ProcessRun run, Control.DisplaySpec display) {
        String packageName = run.key.packageName;
        // The new monitor of one app's task window: only that app's
        // callbacks hear about it (other apps' display 0 is unchanged).
        int uid = -1;
        Control.Pkg p = mControl.pkg(packageName);
        if (p != null) {
            uid = p.uid;
        }
        Control.DisplaySpec old;
        synchronized (mLast) {
            old = mLast.put(packageName, display);
        }
        if (display.sameAs(old)) {
            return;
        }
        boolean rate = old == null || Float.compare(old.refreshRate, display.refreshRate) != 0;
        List<Callback> targets = new ArrayList<>();
        synchronized (mCallbacks) {
            for (Callback c : mCallbacks) {
                if (c.uid == uid) {
                    targets.add(c);
                }
            }
        }
        for (Callback c : targets) {
            try {
                if ((c.events & DisplayManagerGlobal.INTERNAL_EVENT_FLAG_DISPLAY_BASIC_CHANGED) != 0) {
                    c.callback.onDisplayEvent(Display.DEFAULT_DISPLAY,
                            DisplayManagerGlobal.EVENT_DISPLAY_BASIC_CHANGED);
                }
                if (rate && (c.events
                        & DisplayManagerGlobal.INTERNAL_EVENT_FLAG_DISPLAY_REFRESH_RATE) != 0) {
                    c.callback.onDisplayEvent(Display.DEFAULT_DISPLAY,
                            DisplayManagerGlobal.EVENT_DISPLAY_REFRESH_RATE_CHANGED);
                }
            } catch (RemoteException e) {
                Slog.w(TAG, "display callback of uid " + c.uid + " failed", e);
            }
        }
        Slog.i(TAG, packageName + " is on " + display + " (" + targets.size() + " callbacks)");
    }

    @Override
    public void onTaskConfig(ProcessRun run, TaskConfig config) {
        // Configurations are the activity manager's.
    }

    @Override
    public int getPreferredWideGamutColorSpaceId() {
        return android.graphics.ColorSpace.Named.SRGB.ordinal();
    }

    @Override
    public OverlayProperties getOverlaySupport() {
        // HardwareRenderer's ProcessInitializer reads it unconditionally.
        return OverlayProperties.getDefault();
    }
}
