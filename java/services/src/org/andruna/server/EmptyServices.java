package org.andruna.server;

import android.app.GameManager;
import android.app.GameState;
import android.app.IApplicationThread;
import android.app.IGameManagerService;
import android.app.IGrammaticalInflectionManager;
import android.content.AttributionSource;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.ICrossProfileApps;
import android.content.res.Configuration;
import android.hardware.ISensorPrivacyManager;
import android.hardware.usb.IUsbManager;
import android.hardware.usb.UsbAccessory;
import android.net.IVpnManager;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.RemoteException;
import android.os.UserHandle;
import android.security.IFileIntegrityService;

import com.android.internal.net.VpnConfig;
import com.android.internal.os.IDropBoxManagerService;

import org.andruna.server.gen.UnsupportedICrossProfileApps;
import org.andruna.server.gen.UnsupportedIDropBoxManagerService;
import org.andruna.server.gen.UnsupportedIFileIntegrityService;
import org.andruna.server.gen.UnsupportedIGameManagerService;
import org.andruna.server.gen.UnsupportedIGrammaticalInflectionManager;
import org.andruna.server.gen.UnsupportedISensorPrivacyManager;
import org.andruna.server.gen.UnsupportedIUsbManager;
import org.andruna.server.gen.UnsupportedIVpnManager;

import java.io.IOException;
import java.util.List;
import java.util.Map;

/**
 * Services every phone has, for things this device has nothing of (ADR
 * 0139). Apps use their managers without a check: without the service
 * {@code getSystemService} answers null and the app ends. Each answers as a
 * phone where there is nothing to report. The methods not implemented are
 * the system's own: Android's unsupported path ({@link Coverage}).
 */
final class EmptyServices {
    private EmptyServices() {
    }

    static void addTo(Map<String, Binder> services, Control control, Packages packages) {
        services.put(CrossProfile.NAME, new CrossProfile());
        services.put(SensorPrivacy.NAME, new SensorPrivacy());
        services.put(Usb.NAME, new Usb());
        services.put(Vpn.NAME, new Vpn());
        services.put(Game.NAME, new Game(control, packages));
        services.put(GrammaticalInflection.NAME, new GrammaticalInflection());
        services.put(DropBox.NAME, new DropBox());
        services.put(FileIntegrity.NAME, new FileIntegrity());
    }

    /** {@code crossprofileapps}: the one user has no other profile. */
    static final class CrossProfile extends UnsupportedICrossProfileApps {
        static final String NAME = "crossprofileapps";
        private final Coverage mCoverage =
                new Coverage(NAME, getClass(), ICrossProfileApps.Stub.class);

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
        }

        @Override
        public List<UserHandle> getTargetUserProfiles(String callingPackage) {
            return List.of();
        }

        @Override
        public boolean canInteractAcrossProfiles(String callingPackage) {
            return false;
        }

        @Override
        public boolean canRequestInteractAcrossProfiles(String callingPackage) {
            return false;
        }

        @Override
        public void startActivityAsUser(IApplicationThread caller, String callingPackage,
                String callingFeatureId, ComponentName component, int userId,
                boolean launchMainActivity, IBinder task, Bundle options) {
            throw unrelated(callingPackage, userId);
        }

        @Override
        public void startActivityAsUserByIntent(IApplicationThread caller, String callingPackage,
                String callingFeatureId, Intent intent, int userId, IBinder callingActivity,
                Bundle options) {
            throw unrelated(callingPackage, userId);
        }

        /** Android's refusal of a user that is no profile of the caller's. */
        private static SecurityException unrelated(String callingPackage, int userId) {
            return new SecurityException(
                    callingPackage + " cannot access unrelated user " + userId);
        }
    }

    /**
     * {@code sensor_privacy}: no switches that turn the camera or the
     * microphone off for all apps. Windows' own privacy settings are theirs
     * and refuse the device when an app opens it.
     */
    static final class SensorPrivacy extends UnsupportedISensorPrivacyManager {
        static final String NAME = "sensor_privacy";
        private final Coverage mCoverage =
                new Coverage(NAME, getClass(), ISensorPrivacyManager.Stub.class);

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
        }

        @Override
        public boolean supportsSensorToggle(int toggleType, int sensor) {
            return false;
        }
    }

    /**
     * {@code usb}: a phone with nothing plugged in. The features
     * {@code android.hardware.usb.host} and {@code usb.accessory} are not
     * declared: apps do not reach the PC's USB devices.
     */
    static final class Usb extends UnsupportedIUsbManager {
        static final String NAME = "usb";
        private final Coverage mCoverage = new Coverage(NAME, getClass(), IUsbManager.Stub.class);

        Usb() {
            super(Permissions.Enforcer.INSTANCE);
        }

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
        }

        @Override
        public void getDeviceList(Bundle devices) {
        }

        @Override
        public UsbAccessory getCurrentAccessory() {
            return null;
        }
    }

    /**
     * {@code vpn_management}: no app can be the PC's VPN. {@code
     * VpnService.prepare} answers the system's question for the user, which
     * {@link #asks} finds and the activity manager declines, as on a device
     * whose owner does not allow a VPN.
     */
    static final class Vpn extends UnsupportedIVpnManager {
        static final String NAME = "vpn_management";
        private final Coverage mCoverage = new Coverage(NAME, getClass(), IVpnManager.Stub.class);

        /** Whether {@code intent} is the question {@code VpnService.prepare} answers. */
        static boolean asks(Intent intent) {
            return intent.getComponent() != null
                    && intent.getComponent().equals(
                            VpnConfig.getIntentForConfirmation().getComponent());
        }

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
        }

        /** Whether {@code oldPackage} is the prepared VPN app: never. */
        @Override
        public boolean prepareVpn(String oldPackage, String newPackage, int userId) {
            return false;
        }

        /** Null: the app is not prepared. */
        @Override
        public ParcelFileDescriptor establishVpn(VpnConfig config) {
            return null;
        }
    }

    /** {@code game}: a game runs in the standard mode; other apps have none. */
    static final class Game extends UnsupportedIGameManagerService {
        static final String NAME = "game";
        private final Coverage mCoverage =
                new Coverage(NAME, getClass(), IGameManagerService.Stub.class);
        private final Control mControl;
        private final Packages mPackages;

        Game(Control control, Packages packages) {
            super(Permissions.Enforcer.INSTANCE);
            mControl = control;
            mPackages = packages;
        }

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
        }

        @Override
        public int getGameMode(String packageName, int userId) {
            ApplicationInfo app = mPackages.applicationInfo(packageName, 0);
            if (app == null || app.category != ApplicationInfo.CATEGORY_GAME) {
                return GameManager.GAME_MODE_UNSUPPORTED;
            }
            Callers.checkPackage(mControl, Binder.getCallingUid(), packageName);
            return GameManager.GAME_MODE_STANDARD;
        }

        /** Every app's process says so before it draws: nothing waits for it. */
        @Override
        public void notifyGraphicsEnvironmentSetup(String packageName, int userId) {
        }

        /** What a game does now, a hint for the device's power: not used. */
        @Override
        public void setGameState(String packageName, GameState gameState, int userId) {
        }
    }

    /**
     * {@code grammatical_inflection}: the user has set no form of address,
     * and an app's own is not kept (docs/plan/quality-debt.md), as on a
     * device where the feature is off.
     */
    static final class GrammaticalInflection extends UnsupportedIGrammaticalInflectionManager {
        static final String NAME = "grammatical_inflection";
        private final Coverage mCoverage =
                new Coverage(NAME, getClass(), IGrammaticalInflectionManager.Stub.class);

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
        }

        @Override
        public int getSystemGrammaticalGender(AttributionSource source, int userId) {
            return Configuration.GRAMMATICAL_GENDER_NOT_SPECIFIED;
        }
    }

    /**
     * {@code dropbox}: the system's log of large records. It takes none
     * ({@code isTagEnabled} says so), and an app without READ_LOGS finds
     * none on Android either.
     */
    static final class DropBox extends UnsupportedIDropBoxManagerService {
        static final String NAME = "dropbox";
        private final Coverage mCoverage =
                new Coverage(NAME, getClass(), IDropBoxManagerService.Stub.class);

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
        }

        @Override
        public void addData(String tag, byte[] data, int flags) {
        }

        @Override
        public void addFile(String tag, ParcelFileDescriptor fd, int flags) {
            try {
                fd.close();
            } catch (IOException e) {
                // Read from nowhere: nothing is lost.
            }
        }

        @Override
        public boolean isTagEnabled(String tag) {
            return false;
        }

        @Override
        public boolean isTagEnabledWithException(String tag, String exceptionClassName) {
            return false;
        }

        @Override
        public Entry getNextEntry(String tag, long millis, String packageName) {
            return null;
        }

        @Override
        public Entry getNextEntryWithAttribution(String tag, long millis, String packageName,
                String attributionTag) {
            return null;
        }
    }

    /**
     * {@code file_integrity}: the apps' files are on NTFS, without
     * fs-verity. The manager says so itself, from the device's properties;
     * the service's methods are for the system's own apps.
     */
    static final class FileIntegrity extends UnsupportedIFileIntegrityService {
        static final String NAME = "file_integrity";
        private final Coverage mCoverage =
                new Coverage(NAME, getClass(), IFileIntegrityService.Stub.class);

        FileIntegrity() {
            super(Permissions.Enforcer.INSTANCE);
        }

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            return !mCoverage.unsupported(code) && super.onTransact(code, data, reply, flags);
        }
    }
}
