package org.andruna.links;

import android.content.ActivityNotFoundException;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.ServiceConnection;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.net.Uri;
import android.os.Bundle;
import android.os.IBinder;
import android.view.KeyEvent;

import java.util.Iterator;

/**
 * Opens a sign-in page as apps do: O with the steps of a sign-in library
 * that looks for a browser first, T with those of the Custom Tabs client
 * library. E enables the alias for the "later" scheme, X disables it.
 */
public final class HomeActivity extends Base {
    private static final String CUSTOM_TABS_SERVICE =
            "android.support.customtabs.action.CustomTabsService";

    @Override
    public boolean onKeyDown(int code, KeyEvent event) {
        switch (code) {
            case KeyEvent.KEYCODE_O:
                signIn();
                return true;
            case KeyEvent.KEYCODE_T:
                customTab();
                return true;
            case KeyEvent.KEYCODE_E:
                later(PackageManager.COMPONENT_ENABLED_STATE_ENABLED);
                return true;
            case KeyEvent.KEYCODE_X:
                later(PackageManager.COMPONENT_ENABLED_STATE_DISABLED);
                return true;
            default:
                return super.onKeyDown(code, event);
        }
    }

    private void later(int state) {
        getPackageManager().setComponentEnabledSetting(
                new ComponentName(this, "org.andruna.links.Later"), state,
                PackageManager.DONT_KILL_APP);
        report("later " + state);
    }

    private static Uri page(String state) {
        return Uri.parse("https://signin.invalid/authorize?redirect_uri="
                + Uri.encode("org.andruna.links.test://oauth") + "&state=" + state);
    }

    /** A browser's filter: both web schemes, any host. */
    private static boolean fullBrowser(IntentFilter f) {
        if (f == null || !f.hasAction(Intent.ACTION_VIEW)
                || !f.hasCategory(Intent.CATEGORY_BROWSABLE) || f.schemesIterator() == null
                || f.authoritiesIterator() != null) {
            return false;
        }
        boolean http = false;
        boolean https = false;
        for (Iterator<String> i = f.schemesIterator(); i.hasNext();) {
            String s = i.next();
            http |= "http".equals(s);
            https |= "https".equals(s);
        }
        return http && https;
    }

    private void signIn() {
        PackageManager pm = getPackageManager();
        Intent web = new Intent(Intent.ACTION_VIEW).addCategory(Intent.CATEGORY_BROWSABLE)
                .setData(Uri.fromParts("http", "", null));
        String browser = null;
        for (ResolveInfo ri : pm.queryIntentActivities(web, PackageManager.GET_RESOLVED_FILTER
                | PackageManager.MATCH_ALL)) {
            if (fullBrowser(ri.filter)) {
                browser = ri.activityInfo.packageName;
                break;
            }
        }
        boolean tabs = browser != null && pm.resolveService(
                new Intent(CUSTOM_TABS_SERVICE).setPackage(browser), 0) != null;
        boolean signed = false;
        try {
            signed = browser != null && pm.getPackageInfo(browser,
                    PackageManager.GET_SIGNATURES).signatures.length > 0;
        } catch (PackageManager.NameNotFoundException e) {
            // Reported as unsigned.
        }
        report("browser " + (browser != null) + " signed " + signed + " tabs " + tabs);
        if (browser == null) {
            return;
        }
        startActivityForResult(new Intent(this, SigninActivity.class), 9);
        startActivity(new Intent(Intent.ACTION_VIEW, page("library")).setPackage(browser));
    }

    private void customTab() {
        PackageManager pm = getPackageManager();
        boolean service = pm.resolveService(new Intent(CUSTOM_TABS_SERVICE), 0) != null
                || !pm.queryIntentServices(new Intent(CUSTOM_TABS_SERVICE), 0).isEmpty();
        boolean bound;
        ServiceConnection none = new ServiceConnection() {
            @Override
            public void onServiceConnected(ComponentName name, IBinder service) {}

            @Override
            public void onServiceDisconnected(ComponentName name) {}
        };
        try {
            bound = bindService(new Intent(CUSTOM_TABS_SERVICE).setPackage("com.android.chrome"),
                    none, Context.BIND_AUTO_CREATE);
        } catch (RuntimeException e) {
            report("bind threw " + e);
            bound = false;
        }
        report("tabs service " + service + " bound " + bound);
        // What the library's launchUrl starts without a session.
        Bundle extras = new Bundle();
        extras.putBinder("android.support.customtabs.extra.SESSION", null);
        Intent tab = new Intent(Intent.ACTION_VIEW)
                .putExtras(extras)
                .putExtra("android.support.customtabs.extra.EXTRA_ENABLE_INSTANT_APPS", true)
                .setData(page("tab"));
        try {
            startActivity(tab);
            report("tab opened");
        } catch (ActivityNotFoundException e) {
            report("tab not opened");
        }
    }
}
