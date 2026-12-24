package org.andruna.server;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.content.pm.ParceledListSlice;
import android.graphics.Color;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.view.IWindow;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityWindowAttributes;
import android.view.accessibility.IAccessibilityInteractionConnection;
import android.view.accessibility.IAccessibilityManager;
import android.view.accessibility.IAccessibilityManagerClient;

import org.andruna.server.gen.UnsupportedIAccessibilityManager;

import java.util.List;

/**
 * {@code accessibility}: Android's accessibility manager, whose one service
 * is Windows' assistive technology ({@link AccessibilityBridge}, ADR 0269).
 * While nothing in Windows listens, accessibility is off for apps: no
 * services, no touch exploration, no connections of windows, no events.
 *
 * <p>Implemented: addClient, removeClient, getEnabledAccessibilityServiceList,
 * getInstalledAccessibilityServiceList, sendAccessibilityEvent, interrupt,
 * getRecommendedTimeoutMillis, getFocusStrokeWidth, getFocusColor,
 * getAccessibilityShortcutTargets, isAudioDescriptionByDefaultEnabled,
 * addAccessibilityInteractionConnection,
 * removeAccessibilityInteractionConnection, setAccessibilityWindowAttributes,
 * associateEmbeddedHierarchy, disassociateEmbeddedHierarchy (nothing acts on
 * these three), getWindowToken,
 * setSystemAudioCaptioningEnabled, isSystemAudioCaptioningUiEnabled. Other
 * methods: Android's unsupported path.
 */
public final class AccessibilityManagerService extends UnsupportedIAccessibilityManager {
    public static final String NAME = "accessibility";

    private final Coverage mCoverage;
    private final AccessibilityBridge mBridge;

    public AccessibilityManagerService(Control control) {
        super(Permissions.Enforcer.INSTANCE);
        mBridge = new AccessibilityBridge(control);
        mBridge.start();
        mCoverage = new Coverage(NAME, getClass(), IAccessibilityManager.Stub.class);
    }

    @Override
    public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
            throws RemoteException {
        if (mCoverage.unsupported(code)) {
            return false;
        }
        return super.onTransact(code, data, reply, flags);
    }

    /** The client's state flags (AccessibilityManager.STATE_FLAG_*) and event types. */
    @Override
    public long addClient(IAccessibilityManagerClient client, int userId) {
        return mBridge.addClient(client, Binder.getCallingPid(), Binder.getCallingUid());
    }

    @Override
    public boolean removeClient(IAccessibilityManagerClient client, int userId) {
        return mBridge.removeClient(client, Binder.getCallingPid());
    }

    @Override
    public List<AccessibilityServiceInfo> getEnabledAccessibilityServiceList(int feedbackType,
            int userId) {
        return mBridge.services(feedbackType, Binder.getCallingPid());
    }

    @Override
    public ParceledListSlice<AccessibilityServiceInfo> getInstalledAccessibilityServiceList(
            int userId) {
        return new ParceledListSlice<>(mBridge.services(
                AccessibilityServiceInfo.FEEDBACK_ALL_MASK, Binder.getCallingPid()));
    }

    @Override
    public void sendAccessibilityEvent(AccessibilityEvent event, int userId) {
        mBridge.event(event, Binder.getCallingUid());
    }

    @Override
    public void interrupt(int userId) {
    }

    @Override
    public long getRecommendedTimeoutMillis() {
        return 0;
    }

    /** Android's default focus indicator: 4 px, the framework's accessibility focus color. */
    @Override
    public int getFocusStrokeWidth() {
        return 4;
    }

    @Override
    public int getFocusColor() {
        return Color.parseColor("#bf39b500");
    }

    @Override
    public List<String> getAccessibilityShortcutTargets(int shortcutType, int userId) {
        return List.of();
    }

    @Override
    public boolean isAudioDescriptionByDefaultEnabled() {
        return false;
    }

    @Override
    public int addAccessibilityInteractionConnection(IWindow window, IBinder leashToken,
            IAccessibilityInteractionConnection connection, String packageName, int userId) {
        return mBridge.addConnection(window != null ? window.asBinder() : null, connection,
                Binder.getCallingPid(), Binder.getCallingUid());
    }

    /** A window's title is taken from its LayoutParams. */
    @Override
    public void setAccessibilityWindowAttributes(int displayId, int windowId, int userId,
            AccessibilityWindowAttributes attributes) {
    }

    @Override
    public void associateEmbeddedHierarchy(IBinder host, IBinder embedded) {
    }

    @Override
    public void disassociateEmbeddedHierarchy(IBinder token) {
    }

    @Override
    public void removeAccessibilityInteractionConnection(IWindow window) {
        mBridge.removeConnection(window != null ? window.asBinder() : null,
                Binder.getCallingPid());
    }

    @Override
    public IBinder getWindowToken(int windowId, int userId) {
        return null;
    }

    @Override
    public void setSystemAudioCaptioningEnabled(boolean enabled, int userId) {
    }

    @Override
    public boolean isSystemAudioCaptioningUiEnabled(int userId) {
        return false;
    }
}
