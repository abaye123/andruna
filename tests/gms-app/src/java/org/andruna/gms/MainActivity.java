package org.andruna.gms;

import android.app.Activity;
import android.app.ActivityManager;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.content.pm.ConfigurationInfo;
import android.database.Cursor;
import android.location.Location;
import android.net.Uri;
import android.opengl.GLES10;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.Parcel;
import android.util.Log;
import android.view.View;

import java.io.File;
import java.io.FileOutputStream;
import java.lang.reflect.Constructor;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

import javax.microedition.khronos.egl.EGL10;
import javax.microedition.khronos.egl.EGLConfig;
import javax.microedition.khronos.egl.EGLContext;
import javax.microedition.khronos.egl.EGLDisplay;
import javax.microedition.khronos.egl.EGLSurface;

/**
 * The Google services test app (crates/andruna-sysd/tests/microg_app.rs):
 * what the client libraries of Google services do in an app. It asks
 * whether billing is supported, tries to read microG's settings provider
 * (which is microG's own packages' only), loads the
 * Google Maps renderer from microG's package into this process as the Maps
 * client does (createPackageContext with code, then the renderer's
 * CreatorImpl) and shows its map. It asks microG for the location with the
 * fused location client and keeps listening until it ends, reporting each
 * update. Built as org.andruna.gms.second it asks only for the location.
 * The client library is not used: its
 * steps are made by reflection on microG's classes. Reports are at warning
 * level, "gms: ...".
 */
public class MainActivity extends Activity {
    private static final String TAG = "GmsTest";
    private static final String GMS = "com.google.android.gms";

    private Object mMapView;

    private static void report(String s) {
        Log.w(TAG, "gms: " + s);
    }

    private interface Step {
        void run() throws Exception;
    }

    private static boolean step(String name, Step s) {
        try {
            s.run();
            return true;
        } catch (Throwable e) {
            Throwable t = e instanceof InvocationTargetException ? e.getCause() : e;
            Log.w(TAG, name, t);
            report(name + " failed " + t);
            return false;
        }
    }

    private static Method method(Object o, String name) {
        for (Method m : o.getClass().getMethods()) {
            if (m.getName().equals(name) && !m.isBridge()) {
                return m;
            }
        }
        throw new IllegalStateException("no " + name + " in " + o.getClass());
    }

    private static Object call(Object o, String name, Object... args) throws Exception {
        return method(o, name).invoke(o, args);
    }

    private static Object wrap(ClassLoader l, Object o) throws Exception {
        return l.loadClass("com.google.android.gms.dynamic.ObjectWrapper")
                .getMethod("wrap", Object.class).invoke(null, o);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        // The test runs offline without the internet permission, and the
        // renderer's network thread does not catch the SecurityException
        // Android throws then.
        if (getPackageName().endsWith(".second")) {
            new Thread(() -> {
                step("location", this::location);
                report("done");
            }).start();
            return;
        }
        Thread.UncaughtExceptionHandler end = Thread.getDefaultUncaughtExceptionHandler();
        Thread.setDefaultUncaughtExceptionHandler((t, e) -> {
            if (e instanceof SecurityException && t.getName().startsWith("OkHttp")) {
                report("map offline");
            } else {
                end.uncaughtException(t, e);
            }
        });
        step("device", () -> {
            ConfigurationInfo c = getSystemService(ActivityManager.class)
                    .getDeviceConfigurationInfo();
            report("device gl " + c.getGlEsVersion() + " keyboard " + c.reqKeyboardType);
        });
        step("code", () -> {
            Context c = createPackageContext(GMS,
                    Context.CONTEXT_INCLUDE_CODE | Context.CONTEXT_IGNORE_SECURITY);
            report("code " + c.getPackageName() + " apk "
                    + new File(c.getApplicationInfo().sourceDir).canRead());
            boolean written = false;
            try (FileOutputStream f = new FileOutputStream(
                    new File(new File(c.getApplicationInfo().sourceDir).getParent(), "probe"))) {
                written = true;
            } catch (java.io.IOException e) {
                // Another package's code is read-only.
            }
            report("code written " + written);
        });
        step("map", this::showMap);
        // microG's own process answers: a service of it starts the process,
        // which publishes its providers first. Not on the main thread, which
        // the map uses and the connection needs.
        new Thread(() -> {
            step("extensions", () -> report("extensions " + extensions()));
            step("service", () -> report("service "
                    + (bind("com.google.android.gms.auth.service.START", GMS) != null)));
            step("settings", () -> {
                try (Cursor c = getContentResolver().query(
                        Uri.parse("content://com.google.android.gms.microg.settings/check-in"),
                        new String[] {"androidId"}, null, null, null)) {
                    report("settings rows " + (c == null ? "null" : c.getCount()));
                } catch (SecurityException e) {
                    Log.w(TAG, "settings", e);
                    report("settings refused");
                }
            });
            step("billing", () -> report("billing answered " + billingSupported()));
            step("location", this::location);
            report("done");
        }).start();
    }

    /**
     * The OpenGL ES extensions of every pbuffer configuration, read as
     * microG's check-in reads them for the device's description: with an
     * OpenGL ES 2 and an OpenGL ES 1 context of each.
     */
    private static boolean extensions() {
        EGL10 egl = (EGL10) EGLContext.getEGL();
        EGLDisplay d = egl.eglGetDisplay(EGL10.EGL_DEFAULT_DISPLAY);
        int[] n = new int[1];
        egl.eglGetConfigs(d, null, 0, n);
        EGLConfig[] all = new EGLConfig[n[0]];
        egl.eglGetConfigs(d, all, n[0], n);
        boolean found = false;
        for (EGLConfig c : all) {
            int[] v = new int[1];
            egl.eglGetConfigAttrib(d, c, EGL10.EGL_SURFACE_TYPE, v);
            if ((v[0] & EGL10.EGL_PBUFFER_BIT) == 0) {
                continue;
            }
            egl.eglGetConfigAttrib(d, c, EGL10.EGL_RENDERABLE_TYPE, v);
            if ((v[0] & 1) != 0) {
                found |= extensions(egl, d, c, null);
            }
            if ((v[0] & 4) != 0) {
                found |= extensions(egl, d, c, new int[] {0x3098, 2, EGL10.EGL_NONE});
            }
        }
        egl.eglTerminate(d);
        return found;
    }

    private static boolean extensions(EGL10 egl, EGLDisplay d, EGLConfig c, int[] version) {
        EGLContext x = egl.eglCreateContext(d, c, EGL10.EGL_NO_CONTEXT, version);
        if (x == EGL10.EGL_NO_CONTEXT) {
            return false;
        }
        String s = null;
        EGLSurface p = egl.eglCreatePbufferSurface(d, c,
                new int[] {EGL10.EGL_WIDTH, 1, EGL10.EGL_HEIGHT, 1, EGL10.EGL_NONE});
        if (p != EGL10.EGL_NO_SURFACE) {
            egl.eglMakeCurrent(d, p, p, x);
            s = GLES10.glGetString(GLES10.GL_EXTENSIONS);
            egl.eglMakeCurrent(d, EGL10.EGL_NO_SURFACE, EGL10.EGL_NO_SURFACE,
                    EGL10.EGL_NO_CONTEXT);
            egl.eglDestroySurface(d, p);
        }
        egl.eglDestroyContext(d, x);
        return s != null && !s.isEmpty();
    }

    /** The bound service of {@code action} in {@code pkg}, or null. */
    private IBinder bind(String action, String pkg) throws InterruptedException {
        CountDownLatch connected = new CountDownLatch(1);
        IBinder[] service = new IBinder[1];
        bindService(new Intent(action).setPackage(pkg), new ServiceConnection() {
            @Override
            public void onServiceConnected(ComponentName n, IBinder b) {
                service[0] = b;
                connected.countDown();
            }

            @Override
            public void onServiceDisconnected(ComponentName n) {
            }
        }, BIND_AUTO_CREATE);
        connected.await(120, TimeUnit.SECONDS);
        return service[0];
    }

    /**
     * The first question of the billing library:
     * {@code IInAppBillingService.isBillingSupported(3, package, "inapp")}.
     * microG's answer is a response code, whichever it is.
     */
    private int billingSupported() throws Exception {
        IBinder b = bind("com.android.vending.billing.InAppBillingService.BIND",
                "com.android.vending");
        Parcel in = Parcel.obtain();
        Parcel out = Parcel.obtain();
        try {
            in.writeInterfaceToken("com.android.vending.billing.IInAppBillingService");
            in.writeInt(3);
            in.writeString(getPackageName());
            in.writeString("inapp");
            b.transact(IBinder.FIRST_CALL_TRANSACTION, in, out, 0);
            out.readException();
            return out.readInt();
        } finally {
            in.recycle();
            out.recycle();
        }
    }

    /** The fused location client: the last location, then updates every second. */
    private void location() throws Exception {
        ClassLoader l = createPackageContext(GMS,
                Context.CONTEXT_INCLUDE_CODE | Context.CONTEXT_IGNORE_SECURITY).getClassLoader();
        String pkg = "com.google.android.gms.location.";
        Object client = l.loadClass(pkg + "LocationServices")
                .getMethod("getFusedLocationProviderClient", Context.class).invoke(null, this);
        Class<?> task = l.loadClass("com.google.android.gms.tasks.Task");
        Method await = l.loadClass("com.google.android.gms.tasks.Tasks")
                .getMethod("await", task, long.class, TimeUnit.class);
        Location last = (Location) await.invoke(null,
                client.getClass().getMethod("getLastLocation").invoke(client), 60L,
                TimeUnit.SECONDS);
        report("location last " + (last == null ? "none" : describe(last)));
        Class<?> request = l.loadClass(pkg + "LocationRequest");
        Class<?> builder = l.loadClass(pkg + "LocationRequest$Builder");
        Class<?> listener = l.loadClass(pkg + "LocationListener");
        // PRIORITY_HIGH_ACCURACY.
        Object asked = builder.getMethod("build").invoke(
                builder.getConstructor(int.class, long.class).newInstance(100, 1000L));
        Object on = Proxy.newProxyInstance(l, new Class<?>[] {listener}, (proxy, m, args) -> {
            switch (m.getName()) {
                case "equals":
                    return proxy == args[0];
                case "hashCode":
                    return System.identityHashCode(proxy);
                case "toString":
                    return "listener";
                case "onLocationChanged":
                    report("location update " + describe((Location) args[0]));
                    return null;
                default:
                    return null;
            }
        });
        await.invoke(null, client.getClass()
                .getMethod("requestLocationUpdates", request, listener, Looper.class)
                .invoke(client, asked, on, Looper.getMainLooper()), 60L, TimeUnit.SECONDS);
        report("location requested");
    }

    private static String describe(Location l) {
        return String.format(java.util.Locale.ROOT, "lat=%.3f lon=%.3f mock=%b",
                l.getLatitude(), l.getLongitude(), l.isMock());
    }

    private void showMap() throws Exception {
        Context gms = createPackageContext(GMS,
                Context.CONTEXT_INCLUDE_CODE | Context.CONTEXT_IGNORE_SECURITY);
        ClassLoader l = gms.getClassLoader();
        Object creator = l.loadClass("com.google.android.gms.maps.internal.CreatorImpl")
                .getConstructor().newInstance();
        call(creator, "initV2", wrap(l, gms.getResources()), 0);
        Constructor<?> options = l.loadClass("com.google.android.gms.maps.GoogleMapOptions")
                .getConstructor();
        mMapView = call(creator, "newMapViewDelegate", wrap(l, this), options.newInstance());
        call(mMapView, "onCreate", new Bundle());
        View v = (View) l.loadClass("com.google.android.gms.dynamic.ObjectWrapper")
                .getMethod("unwrap", l.loadClass("com.google.android.gms.dynamic.IObjectWrapper"))
                .invoke(null, call(mMapView, "getView"));
        setContentView(v);
        call(mMapView, "onStart");
        call(mMapView, "onResume");
        report("map view " + v.getClass().getName());
        Class<?> ready = l.loadClass("com.google.android.gms.maps.internal.IOnMapReadyCallback");
        call(mMapView, "getMapAsync", Proxy.newProxyInstance(l, new Class<?>[] {ready},
                (proxy, m, args) -> {
                    if (m.getName().equals("onMapReady")) {
                        report("map ready " + (args[0] != null));
                        step("map type", () -> call(args[0], "setMapType", 1));
                    }
                    return null;
                }));
        new Handler(Looper.getMainLooper()).postDelayed(() -> report("map 5 s"), 5000);
    }

    @Override
    protected void onDestroy() {
        if (mMapView != null) {
            step("map end", () -> {
                call(mMapView, "onPause");
                call(mMapView, "onStop");
                call(mMapView, "onDestroy");
            });
        }
        super.onDestroy();
    }
}
