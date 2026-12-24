package org.andruna.server;

import android.content.Intent;
import android.os.BatteryManager;
import android.os.BatteryProperty;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBatteryPropertiesRegistrar;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.ResultReceiver;
import android.os.health.HealthStatsParceler;
import android.os.health.HealthStatsWriter;
import android.os.health.UidHealthStats;

import com.android.internal.app.IBatteryStats;

import org.andruna.server.gen.UnsupportedIBatteryPropertiesRegistrar;
import org.andruna.server.gen.UnsupportedIBatteryStats;

/**
 * The battery (ADR 0139): {@code batteryproperties} and {@code batterystats},
 * which BatteryManager needs to exist, and the sticky
 * {@code ACTION_BATTERY_CHANGED} intent, all from sysd's {@code power} line
 * (Windows' power status, ADR 0123).
 *
 * <ul>
 *   <li>A PC with a battery: its level, plugged into AC or not, charging
 *       while on AC below 100%, full at 100% on AC, discharging on battery.
 *   <li>A PC without a battery (a desktop): no battery present, on AC,
 *       level 100 and status unknown, as Android's health service reports
 *       a device without a battery.
 * </ul>
 *
 * <p>Implemented: {@code batteryproperties}: getProperty (capacity and
 * status; other properties are unavailable), scheduleUpdate;
 * {@code batterystats}: isCharging, computeBatteryTimeRemaining,
 * computeChargeTimeRemaining (unknown, -1), takeUidSnapshotsAsync (an app's
 * own, without any measurement). Other methods: Android's unsupported path.
 */
public final class BatteryService {

    private final Control mControl;
    private final Properties mProperties = new Properties();
    private final Stats mStats = new Stats();

    public BatteryService(Control control) {
        mControl = control;
    }

    public Properties properties() {
        return mProperties;
    }

    public Stats stats() {
        return mStats;
    }

    /** The battery now. */
    static final class State {
        private final boolean mPresent;
        private final int mLevel;
        private final boolean mAc;
        private final int mStatus;

        State(boolean present, int level, boolean ac, int status) {
            mPresent = present;
            mLevel = level;
            mAc = ac;
            mStatus = status;
        }

        boolean present() {
            return mPresent;
        }

        int level() {
            return mLevel;
        }

        boolean ac() {
            return mAc;
        }

        int status() {
            return mStatus;
        }
    }

    State state() {
        Control.PowerSpec p = mControl.power();
        if (p == null || p.batteryPercent < 0) {
            return new State(false, 100, true, BatteryManager.BATTERY_STATUS_UNKNOWN);
        }
        int level = Math.max(0, Math.min(100, p.batteryPercent));
        int status = !p.ac ? BatteryManager.BATTERY_STATUS_DISCHARGING
                : level >= 100 ? BatteryManager.BATTERY_STATUS_FULL
                : BatteryManager.BATTERY_STATUS_CHARGING;
        return new State(true, level, p.ac, status);
    }

    /** The sticky {@code ACTION_BATTERY_CHANGED} intent, as BatteryService sends it. */
    public Intent stickyIntent() {
        State s = state();
        Intent i = new Intent(Intent.ACTION_BATTERY_CHANGED);
        i.addFlags(Intent.FLAG_RECEIVER_REGISTERED_ONLY | Intent.FLAG_RECEIVER_REPLACE_PENDING);
        i.putExtra(BatteryManager.EXTRA_STATUS, s.status());
        i.putExtra(BatteryManager.EXTRA_HEALTH, s.present() ? BatteryManager.BATTERY_HEALTH_GOOD
                : BatteryManager.BATTERY_HEALTH_UNKNOWN);
        i.putExtra(BatteryManager.EXTRA_PRESENT, s.present());
        i.putExtra(BatteryManager.EXTRA_LEVEL, s.level());
        i.putExtra(BatteryManager.EXTRA_BATTERY_LOW, s.present() && !s.ac() && s.level() <= 15);
        i.putExtra(BatteryManager.EXTRA_SCALE, 100);
        i.putExtra(BatteryManager.EXTRA_ICON_SMALL, 0);
        i.putExtra(BatteryManager.EXTRA_PLUGGED, s.ac() ? BatteryManager.BATTERY_PLUGGED_AC : 0);
        i.putExtra(BatteryManager.EXTRA_VOLTAGE, 0);
        i.putExtra(BatteryManager.EXTRA_TEMPERATURE, 0);
        i.putExtra(BatteryManager.EXTRA_TECHNOLOGY, s.present() ? "Li-ion" : "");
        return i;
    }

    /** {@code batteryproperties}. */
    public final class Properties extends UnsupportedIBatteryPropertiesRegistrar {
        public static final String NAME = "batteryproperties";

        private final Coverage mCoverage =
                new Coverage(NAME, getClass(), IBatteryPropertiesRegistrar.Stub.class);

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            if (mCoverage.unsupported(code)) {
                return false;
            }
            return super.onTransact(code, data, reply, flags);
        }

        /** 0 and the value for capacity and status; -1 (unavailable) for the rest. */
        @Override
        public int getProperty(int id, BatteryProperty prop) {
            State s = state();
            switch (id) {
                case BatteryManager.BATTERY_PROPERTY_CAPACITY:
                    if (!s.present()) {
                        return -1;
                    }
                    prop.setLong(s.level());
                    return 0;
                case BatteryManager.BATTERY_PROPERTY_STATUS:
                    prop.setLong(s.status());
                    return 0;
                default:
                    return -1;
            }
        }

        @Override
        public void scheduleUpdate() {
        }
    }

    /** {@code batterystats}: what BatteryManager asks of it. */
    public final class Stats extends UnsupportedIBatteryStats {
        public static final String NAME = "batterystats";

        private final Coverage mCoverage = new Coverage(NAME, getClass(), IBatteryStats.Stub.class);

        Stats() {
            super(Permissions.Enforcer.INSTANCE);
        }

        @Override
        public boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws RemoteException {
            if (mCoverage.unsupported(code)) {
                return false;
            }
            return super.onTransact(code, data, reply, flags);
        }

        @Override
        public boolean isCharging() {
            return state().status() == BatteryManager.BATTERY_STATUS_CHARGING;
        }

        @Override
        public long computeBatteryTimeRemaining() {
            return -1;
        }

        @Override
        public long computeChargeTimeRemaining() {
            return -1;
        }

        /**
         * SystemHealthManager's snapshots: no power use is measured, so each
         * is what Android gives for a uid it has nothing about, one without
         * a measurement. Unanswered, the app's call blocks for ten seconds
         * and throws.
         */
        @Override
        public void takeUidSnapshotsAsync(int[] uids, ResultReceiver result) {
            int caller = Binder.getCallingUid();
            HealthStatsParceler[] snapshots = new HealthStatsParceler[uids.length];
            for (int i = 0; i < uids.length; i++) {
                if (uids[i] != caller) {
                    result.send(IBatteryStats.RESULT_SECURITY_EXCEPTION,
                            Bundle.forPair(IBatteryStats.KEY_EXCEPTION_MESSAGE, "uid " + caller
                                    + " does not have " + android.Manifest.permission.BATTERY_STATS));
                    return;
                }
                snapshots[i] = new HealthStatsParceler(
                        new HealthStatsWriter(UidHealthStats.CONSTANTS));
            }
            Bundle data = new Bundle();
            data.putParcelableArray(IBatteryStats.KEY_UID_SNAPSHOTS, snapshots);
            result.send(IBatteryStats.RESULT_OK, data);
        }
    }
}
