import android.app.AndrunaSafeParcel;
import android.location.Location;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Parcelable;

import java.lang.reflect.Constructor;
import java.util.ArrayList;
import java.util.List;

/**
 * The parcels of Andruna's fused location answers (docs/decisions/0209)
 * against microG's own classes, loaded from its pinned APK on the class
 * path: what microG's client classes write is read by AndrunaSafeParcel,
 * and what AndrunaSafeParcel writes is read by microG's creators. Run by
 * crates/andruna-app/tests/run.rs (andruna-app --framework). Prints one
 * line per check and exits with the number of failed checks.
 */
public class FusedLocationParcels {
    private static final List<String> failures = new ArrayList<>();
    private static final String L = "com.google.android.gms.location.";

    private static void check(String name, boolean ok, Object detail) {
        System.out.println((ok ? "PASS " : "FAIL ") + name + ": " + detail);
        System.out.flush();
        if (!ok) {
            failures.add(name);
        }
    }

    private static Object call(Object o, String method, Object... args) throws Exception {
        for (java.lang.reflect.Method m : o.getClass().getMethods()) {
            if (m.getName().equals(method) && m.getParameterCount() == args.length) {
                Class<?>[] t = m.getParameterTypes();
                boolean fits = true;
                for (int i = 0; i < t.length && fits; i++) {
                    fits = args[i] == null || box(t[i]).isInstance(args[i]);
                }
                if (fits) {
                    return m.invoke(o, args);
                }
            }
        }
        throw new NoSuchMethodException(o.getClass().getName() + "." + method);
    }

    private static Class<?> box(Class<?> c) {
        if (!c.isPrimitive()) {
            return c;
        }
        if (c == int.class) {
            return Integer.class;
        }
        if (c == long.class) {
            return Long.class;
        }
        if (c == float.class) {
            return Float.class;
        }
        return c == boolean.class ? Boolean.class : c;
    }

    /** microG's object written as an AIDL argument would be, read back by AndrunaSafeParcel. */
    private static AndrunaSafeParcel written(Object parcelable) {
        Parcel p = Parcel.obtain();
        p.writeInt(1);
        ((Parcelable) parcelable).writeToParcel(p, 0);
        p.writeInt(0x5A5A5A5A);
        p.setDataPosition(0);
        AndrunaSafeParcel o = AndrunaSafeParcel.readArgument(p);
        check("the position after the object", p.readInt() == 0x5A5A5A5A, p.dataPosition());
        return o;
    }

    /** What AndrunaSafeParcel wrote, read by microG's creator of `cls`. */
    private static Object read(String cls, Parcel p) throws Exception {
        p.setDataPosition(0);
        Parcelable.Creator<?> c = (Parcelable.Creator<?>) Class.forName(cls)
                .getField("CREATOR").get(null);
        return c.createFromParcel(p);
    }

    public static void main(String[] args) throws Exception {
        // LocationRequest, as the client library builds it.
        Object b = Class.forName(L + "LocationRequest$Builder")
                .getConstructor(int.class, long.class).newInstance(100, 1000L);
        call(b, "setMinUpdateIntervalMillis", 500L);
        call(b, "setMaxUpdates", 3);
        call(b, "setMinUpdateDistanceMeters", 5f);
        call(b, "setDurationMillis", 60_000L);
        call(b, "setMaxUpdateDelayMillis", 2000L);
        AndrunaSafeParcel r = written(call(b, "build"));
        check("LocationRequest priority", r.getInt(1, -1) == 100, r.getInt(1, -1));
        check("LocationRequest interval", r.getLong(2, -1) == 1000, r.getLong(2, -1));
        check("LocationRequest min interval", r.getLong(3, -1) == 500, r.getLong(3, -1));
        check("LocationRequest max updates", r.getInt(6, -1) == 3, r.getInt(6, -1));
        check("LocationRequest distance", r.getFloat(7, -1) == 5f, r.getFloat(7, -1));
        check("LocationRequest max delay", r.getLong(8, -1) == 2000, r.getLong(8, -1));
        check("LocationRequest duration", r.getLong(10, -1) == 60_000, r.getLong(10, -1));

        Object cb = Class.forName(L + "CurrentLocationRequest$Builder").getConstructor()
                .newInstance();
        call(cb, "setPriority", 102);
        call(cb, "setMaxUpdateAgeMillis", 5000L);
        call(cb, "setDurationMillis", 30_000L);
        AndrunaSafeParcel c = written(call(cb, "build"));
        check("CurrentLocationRequest max age", c.getLong(1, -1) == 5000, c.getLong(1, -1));
        check("CurrentLocationRequest priority", c.getInt(3, -1) == 102, c.getInt(3, -1));
        check("CurrentLocationRequest duration", c.getLong(4, -1) == 30_000, c.getLong(4, -1));

        Object lb = Class.forName(L + "LastLocationRequest$Builder").getConstructor()
                .newInstance();
        call(lb, "setMaxUpdateAgeMillis", 1234L);
        AndrunaSafeParcel last = written(call(lb, "build"));
        check("LastLocationRequest max age", last.getLong(1, -1) == 1234, last.getLong(1, -1));

        // A LocationReceiver of a callback: its type and the callback's binder.
        Binder app = new Binder();
        Class<?> callback = Class.forName(L + "ILocationCallback");
        Object proxy = Class.forName(L + "ILocationCallback$Stub")
                .getMethod("asInterface", IBinder.class).invoke(null, app);
        Constructor<?> rc = Class.forName(L + "internal.LocationReceiver")
                .getConstructor(callback);
        AndrunaSafeParcel rec = written(rc.newInstance(proxy));
        check("LocationReceiver type", rec.getInt(1, -1) == 2, rec.getInt(1, -1));
        check("LocationReceiver binder", rec.getBinder(3) == app, rec.getBinder(3));

        // What Andruna writes, read by microG's classes.
        Parcel p = Parcel.obtain();
        AndrunaSafeParcel.writeStatus(p, 0, "Success");
        Object status = read("com.google.android.gms.common.api.Status", p);
        check("Status", (Boolean) call(status, "isSuccess"), status);
        p.setDataSize(0);
        AndrunaSafeParcel.writeStatus(p, 16, null);
        status = read("com.google.android.gms.common.api.Status", p);
        check("Status canceled", (Integer) call(status, "getStatusCode") == 16, status);

        Location a = new Location("fused");
        a.setLatitude(32.8);
        a.setLongitude(35.0);
        Location z = new Location("fused");
        z.setLatitude(31.7);
        List<Location> two = new ArrayList<>();
        two.add(a);
        two.add(z);
        p.setDataSize(0);
        AndrunaSafeParcel.writeLocationResult(p, two);
        Object result = read(L + "LocationResult", p);
        List<?> got = (List<?>) call(result, "getLocations");
        check("LocationResult", got.size() == 2
                && ((Location) got.get(0)).getLatitude() == 32.8
                && ((Location) got.get(1)).getLatitude() == 31.7, got);

        for (boolean on : new boolean[] {true, false}) {
            p.setDataSize(0);
            AndrunaSafeParcel.writeLocationAvailability(p, on, 1);
            Object av = read(L + "LocationAvailability", p);
            check("LocationAvailability " + on, (Boolean) call(av, "isLocationAvailable") == on,
                    av);
        }

        p.setDataSize(0);
        AndrunaSafeParcel.writeFusedResult(p, 0);
        Object fused = read(L + "internal.FusedLocationProviderResult", p);
        Object fs = fused.getClass().getField("status").get(fused);
        check("FusedLocationProviderResult", (Boolean) call(fs, "isSuccess"), fs);
        p.recycle();

        System.out.println(failures.isEmpty() ? "ALL PASSED" : "FAILED " + failures);
        System.exit(failures.size());
    }
}
