package org.andruna.dragother;

import android.app.Service;
import android.content.Intent;
import android.net.Uri;
import android.os.IBinder;
import android.util.Log;

import java.io.InputStream;

/** Reads an address nobody granted this app. */
public final class TryService extends Service {
    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        String r;
        try (InputStream in = getContentResolver().openInputStream(
                Uri.parse(intent.getStringExtra("address")))) {
            r = "read " + in.read();
        } catch (SecurityException e) {
            r = "denied";
        } catch (Exception e) {
            r = e.toString();
        }
        Log.w("DragOther", "drag-in: other " + r);
        stopSelf();
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
