package org.andruna.server;

import android.app.ITransientNotification;
import android.app.ITransientNotificationCallback;
import android.os.Binder;
import android.os.IBinder;
import android.os.RemoteException;
import android.util.Slog;

/**
 * The two kinds of toasts in the {@link ToastQueue} (ADR 0096, 0200): a
 * text toast is a bubble sysd shows over the app's window; a custom-view
 * toast, and every toast of an app that targets Android 10 or older, is a
 * window the app's process adds when it is told to
 * ({@code TYPE_TOAST}, laid out in the app's task window with its gravity
 * and margins).
 */
final class AppToasts {
    private static final String TAG = "AndrunaNotifications";

    /** Toast.LENGTH_SHORT and LENGTH_LONG, as NotificationManagerService shows them. */
    static final int SHORT_DELAY_MS = 2000;
    static final int LONG_DELAY_MS = 3500;
    /** A text bubble's fades (sysd's toast::FADE, in and out). */
    private static final int TEXT_FADES_MS = 400;

    private AppToasts() {}

    private static int duration(int length) {
        return length == 1 /* Toast.LENGTH_LONG */ ? LONG_DELAY_MS : SHORT_DELAY_MS;
    }

    static ToastQueue.Toast text(String pkg, IBinder token, String text, int length,
            ITransientNotificationCallback callback) {
        int ms = duration(length);
        return new ToastQueue.Toast(pkg, token, ms + TEXT_FADES_MS) {
            @Override
            boolean show() {
                // Shown also when the app's process is gone, as on Android:
                // the system draws it.
                Control.reply(NotificationCodec.toastLine(pkg, text, ms));
                try {
                    if (callback != null) {
                        callback.onToastShown();
                    }
                } catch (RemoteException e) {
                    // The app is gone.
                }
                return true;
            }

            @Override
            void hide(boolean early) {
                if (early) {
                    Control.reply(NotificationCodec.toastCancelLine(pkg));
                }
                try {
                    if (callback != null) {
                        callback.onToastHidden();
                    }
                } catch (RemoteException e) {
                    // The app is gone.
                }
            }
        };
    }

    static ToastQueue.Toast window(String pkg, IBinder token, ITransientNotification callback,
            int length) {
        return new ToastQueue.Toast(pkg, token, duration(length)) {
            @Override
            boolean show() {
                try {
                    // The window token; the window service takes any.
                    callback.show(new Binder());
                    return true;
                } catch (RemoteException e) {
                    Slog.i(TAG, pkg + ": its toast is gone with its process");
                    return false;
                }
            }

            @Override
            void hide(boolean early) {
                try {
                    callback.hide();
                } catch (RemoteException e) {
                    // The app is gone, and its window with it.
                }
            }
        };
    }
}
