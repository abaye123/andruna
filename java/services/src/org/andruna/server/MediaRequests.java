package org.andruna.server;

import android.app.ActivityManager;
import android.app.PendingIntent;
import android.content.ClipData;
import android.content.ComponentName;
import android.content.ContentValues;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.provider.MediaStore;
import android.util.Slog;

import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.UUID;
import java.util.function.Consumer;

/**
 * {@code MediaStore.createWriteRequest}, {@code createTrashRequest}, {@code
 * createFavoriteRequest} and {@code createDeleteRequest} (ADR 0255): the
 * pending intent an app starts to have the user asked about items of other
 * apps. On Android it opens a page of the media provider; here sysd shows
 * the question ({@link MediaStoreProvider#request}).
 */
final class MediaRequests {
    private static final String TAG = "AndrunaMediaStore";

    // MediaStore.CREATE_*_REQUEST_CALL and its extras.
    static final String WRITE_CALL = "create_write_request";
    static final String TRASH_CALL = "create_trash_request";
    static final String FAVORITE_CALL = "create_favorite_request";
    static final String DELETE_CALL = "create_delete_request";
    private static final String EXTRA_CLIP_DATA = "clip_data";
    private static final String EXTRA_CONTENT_VALUES = "content_values";
    static final String EXTRA_RESULT = "result";

    static final int WRITE = 0;
    static final int TRASH = 1;
    static final int FAVORITE = 2;
    static final int DELETE = 3;

    /** As sysd's MAX_ASKED. */
    private static final int MAX_ITEMS = 2000;
    private static final int MAX_REFUSALS = 100;

    /** The media provider's page. */
    private static final ComponentName PAGE = new ComponentName(
            "com.android.providers.media.module",
            "com.android.providers.media.PermissionActivity");
    private static final String ACTION = "andruna.media.action";
    private static final String ON = "andruna.media.on";

    private final MediaStoreProvider mStore;
    private final IntentSenders mSenders;

    MediaRequests(MediaStoreProvider store, IntentSenders senders) {
        mStore = store;
        mSenders = senders;
    }

    static boolean matches(Intent intent) {
        return intent != null && PAGE.equals(intent.getComponent());
    }

    /** The answer to a {@code MediaStore.create*Request} call. */
    PendingIntent create(BrokerCodec.Caller app, String method, Bundle extras) {
        ClipData clip = extras != null ? extras.getParcelable(EXTRA_CLIP_DATA, ClipData.class)
                : null;
        ContentValues values = extras != null
                ? extras.getParcelable(EXTRA_CONTENT_VALUES, ContentValues.class) : null;
        List<Uri> uris = new ArrayList<>();
        for (int i = 0; clip != null && i < clip.getItemCount(); i++) {
            uris.add(clip.getItemAt(i).getUri());
        }
        int action = switch (method) {
            case WRITE_CALL -> WRITE;
            case TRASH_CALL -> TRASH;
            case FAVORITE_CALL -> FAVORITE;
            case DELETE_CALL -> DELETE;
            default -> throw new IllegalArgumentException(method);
        };
        Boolean on = null;
        if (action == TRASH || action == FAVORITE) {
            Integer v = values == null ? null : values.getAsInteger(action == TRASH
                    ? MediaStore.MediaColumns.IS_TRASHED : MediaStore.MediaColumns.IS_FAVORITE);
            if (v == null) {
                throw new IllegalArgumentException("no value to set");
            }
            on = v != 0;
        }
        return create(app, action, uris, on);
    }

    private final java.util.concurrent.atomic.AtomicInteger mRefusals =
            new java.util.concurrent.atomic.AtomicInteger();

    /**
     * What a refused write to {@code uri} gives the app to ask the user with.
     * Of these an app has {@link #MAX_REFUSALS}; an older one is cancelled.
     */
    PendingIntent refusal(BrokerCodec.Caller app, Uri uri) {
        return create(app, WRITE, List.of(uri), null, "refused-"
                + Math.floorMod(mRefusals.getAndIncrement(), MAX_REFUSALS));
    }

    private PendingIntent create(BrokerCodec.Caller app, int action, List<Uri> uris, Boolean on) {
        // Each request is one of its own.
        return create(app, action, uris, on, UUID.randomUUID().toString());
    }

    private PendingIntent create(BrokerCodec.Caller app, int action, List<Uri> uris, Boolean on,
            String identifier) {
        if (uris.isEmpty() || uris.size() > MAX_ITEMS) {
            throw new IllegalArgumentException(uris.size() + " items in a request");
        }
        for (Uri u : uris) {
            MediaStoreProvider.Target t = MediaStoreProvider.parse(u);
            if (t == null || t.id < 0) {
                throw new IllegalArgumentException("All requested items must be referenced by"
                        + " specific ID: " + u);
            }
        }
        Intent intent = new Intent().setComponent(PAGE)
                .setIdentifier(identifier)
                .putExtra(ACTION, action)
                .putExtra(ON, on == null || on)
                .putParcelableArrayListExtra(EXTRA_CLIP_DATA, new ArrayList<>(uris));
        IntentSenders.Sender s = mSenders.get(ActivityManager.INTENT_SENDER_ACTIVITY,
                app.packageName, app.uid, 0, new Intent[] {intent},
                PendingIntent.FLAG_ONE_SHOT | PendingIntent.FLAG_CANCEL_CURRENT
                        | PendingIntent.FLAG_IMMUTABLE);
        return s != null ? new PendingIntent(s) : null;
    }

    /**
     * Asks the user of {@code app}, whose request {@code intent} is, on a
     * thread of its own; {@code answer} gets whether it was allowed and
     * done.
     */
    void ask(BrokerCodec.Caller app, Intent intent, Consumer<Boolean> answer) {
        if (!AccountPicker.entered(app.uid)) {
            Slog.w(TAG, app.packageName + " asks too much at once");
            answer.accept(false);
            return;
        }
        Thread t = new Thread(() -> {
            boolean yes = false;
            try {
                List<Uri> uris = intent.getParcelableArrayListExtra(EXTRA_CLIP_DATA, Uri.class);
                if (uris != null && !uris.isEmpty() && uris.size() <= MAX_ITEMS) {
                    yes = mStore.request(app, intent.getIntExtra(ACTION, -1), uris,
                            intent.getBooleanExtra(ON, true));
                }
            } catch (IOException | RuntimeException e) {
                Slog.w(TAG, "media request of " + app.packageName + ": " + e.getMessage());
            } finally {
                AccountPicker.left(app.uid);
                answer.accept(yes);
            }
        }, "andruna-media-request-" + app.packageName);
        t.setDaemon(true);
        t.start();
    }
}
