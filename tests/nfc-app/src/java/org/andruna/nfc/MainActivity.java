package org.andruna.nfc;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.nfc.NfcAdapter;
import android.nfc.Tag;
import android.nfc.TagLostException;
import android.nfc.tech.IsoDep;
import android.nfc.tech.NfcA;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;

import java.io.IOException;
import java.util.Arrays;

/**
 * Contactless cards through NfcAdapter (ADR 0230), as an app that reads a
 * transit card does it: reader mode first, then foreground dispatch.
 *
 * <p>With the first card, in reader mode: reports its technologies, UID,
 * historical bytes and SAK, selects an application (F0 01) with
 * {@link IsoDep#transceive} and reports the response, then sends the same
 * command until the card is taken away ("lost TagLostException"). With the
 * second card, by foreground dispatch: reports the intent's action and the
 * response to the same command.
 *
 * <p>Each event is logged as a warning ("nfc-app: ..."), which sysd's log
 * keeps; crates/andruna-sysd/tests/nfc_app.rs reads them.
 */
public class MainActivity extends Activity implements NfcAdapter.ReaderCallback {
    static final byte[] SELECT = {0, (byte) 0xa4, 4, 0, 2, (byte) 0xf0, 1, 0};

    long mStart;
    NfcAdapter mAdapter;
    /** Reader mode until its card is gone, then foreground dispatch. */
    boolean mDispatch;
    boolean mResumed;

    void report(String what) {
        Log.w("NfcApp", "nfc-app: " + what + " at " + (SystemClock.uptimeMillis() - mStart)
                + " ms");
    }

    static String hex(byte[] b) {
        StringBuilder s = new StringBuilder();
        for (byte x : b) {
            s.append(String.format("%02x", x));
        }
        return s.toString();
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        mStart = SystemClock.uptimeMillis();
        PackageManager pm = getPackageManager();
        mAdapter = NfcAdapter.getDefaultAdapter(this);
        report("features nfc=" + pm.hasSystemFeature(PackageManager.FEATURE_NFC) + " hce="
                + pm.hasSystemFeature(PackageManager.FEATURE_NFC_HOST_CARD_EMULATION));
        if (mAdapter == null) {
            report("adapter null");
            report("done");
            return;
        }
        report("adapter enabled=" + mAdapter.isEnabled());
    }

    @Override
    protected void onResume() {
        super.onResume();
        mResumed = true;
        listen();
    }

    @Override
    protected void onPause() {
        super.onPause();
        mResumed = false;
        if (mAdapter != null && mDispatch) {
            mAdapter.disableForegroundDispatch(this);
        }
    }

    void listen() {
        if (mAdapter == null || !mResumed) {
            return;
        }
        if (!mDispatch) {
            mAdapter.enableReaderMode(this, this, NfcAdapter.FLAG_READER_NFC_A
                    | NfcAdapter.FLAG_READER_NFC_B | NfcAdapter.FLAG_READER_SKIP_NDEF_CHECK,
                    null);
            report("reader mode");
            return;
        }
        PendingIntent pi = PendingIntent.getActivity(this, 0,
                new Intent(this, MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
                PendingIntent.FLAG_MUTABLE);
        mAdapter.enableForegroundDispatch(this, pi, null,
                new String[][] {{IsoDep.class.getName(), NfcA.class.getName()}});
        report("foreground dispatch");
    }

    @Override
    public void onTagDiscovered(Tag tag) {
        report("tag id=" + hex(tag.getId()) + " techs=" + Arrays.toString(tag.getTechList())
                .replace("android.nfc.tech.", "").replace(", ", ","));
        IsoDep dep = IsoDep.get(tag);
        report("card hist=" + hex(dep.getHistoricalBytes()) + " sak=" + NfcA.get(tag).getSak());
        try {
            dep.connect();
            report("select " + hex(dep.transceive(SELECT)));
            dep.close();
            dep.connect();
            dep.setTimeout(500);
            // Until the card is taken away.
            while (true) {
                dep.transceive(SELECT);
                SystemClock.sleep(50);
            }
        } catch (TagLostException e) {
            report("lost TagLostException connected=" + dep.isConnected());
        } catch (IOException | RuntimeException e) {
            report("lost " + e);
        }
        runOnUiThread(() -> {
            mAdapter.disableReaderMode(this);
            mDispatch = true;
            listen();
        });
    }

    @Override
    protected void onNewIntent(Intent i) {
        super.onNewIntent(i);
        Tag tag = i.getParcelableExtra(NfcAdapter.EXTRA_TAG, Tag.class);
        byte[] id = i.getByteArrayExtra(NfcAdapter.EXTRA_ID);
        if (tag == null) {
            return;
        }
        report("intent " + i.getAction() + " id=" + (id != null ? hex(id) : "null"));
        new Thread(() -> {
            try (IsoDep dep = IsoDep.get(tag)) {
                dep.connect();
                report("dispatched select " + hex(dep.transceive(SELECT)));
            } catch (IOException | RuntimeException e) {
                report("dispatched failed " + e);
            }
            report("done");
        }).start();
    }
}
