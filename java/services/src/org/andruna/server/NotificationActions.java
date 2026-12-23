package org.andruna.server;

import android.app.Notification;
import android.app.RemoteInput;
import android.content.Intent;
import android.os.Bundle;

import java.util.ArrayList;
import java.util.List;

/**
 * A notification's actions (ADR 0207): which of them Windows shows, and
 * what a press on one sends, as Android's System UI decides both.
 */
final class NotificationActions {
    private NotificationActions() {}

    /**
     * The actions to offer: the first three, as Android's template has them
     * ({@code Notification.MAX_ACTION_BUTTONS}), then the contextual ones
     * (what an app suggests for the content) in the places that are left of
     * Windows' five. An action without a title or without an intent has no
     * button, so it takes no place.
     */
    static List<NotificationCodec.Action> offered(Notification n) {
        List<NotificationCodec.Action> own = new ArrayList<>();
        List<NotificationCodec.Action> suggested = new ArrayList<>();
        Notification.Action[] all = n.actions != null ? n.actions : new Notification.Action[0];
        for (int i = 0; i < all.length && i <= NotificationCodec.MAX_ACTION_INDEX; i++) {
            NotificationCodec.Action a = describe(all[i], i);
            if (a != null) {
                (all[i].isContextual() ? suggested : own).add(a);
            }
        }
        List<NotificationCodec.Action> out = new ArrayList<>(
                own.subList(0, Math.min(own.size(), Notification.MAX_ACTION_BUTTONS)));
        for (NotificationCodec.Action a : suggested) {
            if (out.size() < NotificationCodec.MAX_ACTIONS) {
                out.add(a);
            }
        }
        return out;
    }

    /**
     * The action {@code index} of {@code n} if it is the one the user saw
     * under {@code key}; null when the app changed the notification since.
     */
    static Notification.Action find(Notification n, int index, int key) {
        if (n.actions == null || index < 0 || index >= n.actions.length) {
            return null;
        }
        NotificationCodec.Action a = describe(n.actions[index], index);
        return a != null && a.key == key ? n.actions[index] : null;
    }

    /** The buttons of {@code n} that can be sent after a system server start. */
    static List<NotificationStore.Press> keep(Notification n) {
        List<NotificationStore.Press> out = new ArrayList<>();
        for (NotificationCodec.Action o : offered(n)) {
            Notification.Action a = n.actions[o.index];
            KeptIntent intent = NotificationState.small(
                    IntentSenders.keep(a.actionIntent.getTarget()));
            if (intent != null) {
                RemoteInput text = textInput(a);
                out.add(new NotificationStore.Press(o.index, o.key, a.isAuthenticationRequired(),
                        text != null ? text.getResultKey() : null, intent));
            }
        }
        return out;
    }

    private static NotificationCodec.Action describe(Notification.Action a, int index) {
        if (a == null || a.actionIntent == null || a.title == null
                || a.title.toString().isBlank()) {
            return null;
        }
        RemoteInput text = textInput(a);
        CharSequence label = text != null ? text.getLabel() : null;
        return new NotificationCodec.Action(index, a.title.toString(),
                text == null ? null : label != null ? label.toString() : "");
    }

    /**
     * The input a typed text goes to, as System UI picks it: the last one
     * that takes any text. An action whose inputs take only choices or data
     * is a plain button there too.
     */
    static RemoteInput textInput(Notification.Action a) {
        RemoteInput found = null;
        if (a.getRemoteInputs() != null) {
            for (RemoteInput i : a.getRemoteInputs()) {
                if (i.getAllowFreeFormInput()) {
                    found = i;
                }
            }
        }
        return found;
    }

    /**
     * What a press adds to the action's intent: the foreground priority
     * Android gives what the user waits for, and {@code text} as the result
     * of the action's input.
     */
    static Intent fillIn(Notification.Action a, String text) {
        RemoteInput input = textInput(a);
        return fillIn(a.getRemoteInputs(), input != null ? input.getResultKey() : null, text);
    }

    /** The same for a button kept from an earlier system server. */
    static Intent fillIn(NotificationStore.Press p, String text) {
        return fillIn(p.input != null
                ? new RemoteInput[] {new RemoteInput.Builder(p.input).build()} : null, p.input, text);
    }

    private static Intent fillIn(RemoteInput[] inputs, String key, String text) {
        Intent fill = new Intent().addFlags(Intent.FLAG_RECEIVER_FOREGROUND);
        if (key != null && text != null) {
            Bundle results = new Bundle();
            results.putString(key, text);
            RemoteInput.addResultsToIntent(inputs, fill, results);
            RemoteInput.setResultsSource(fill, RemoteInput.SOURCE_FREE_FORM_INPUT);
        }
        return fill;
    }
}
