package org.andruna.services;

import android.app.appsearch.GetByDocumentIdRequest;
import android.content.Context;
import android.hardware.fingerprint.FingerprintManager;
import android.media.MediaCas;
import android.media.MediaCodec;
import android.media.MediaDescrambler;
import android.media.MediaFormat;
import android.media.MediaParser;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.Uri;
import android.net.sip.SipManager;
import android.os.BatteryManager;
import android.os.HardwarePropertiesManager;
import android.os.Parcel;
import android.os.ProfilingManager;
import android.os.ProfilingResult;
import android.provider.MediaStore;
import android.se.omapi.SEService;
import android.security.identity.IdentityCredentialStore;
import android.util.StatsLog;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URL;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.ArrayList;
import java.util.List;
import java.util.TreeSet;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Public APIs whose framework classes are made of generated or library
 * sources (AIDL, HIDL, annotation processors, ExoPlayer): each one answers
 * as on a device without the hardware or the service, never with the
 * UnsupportedOperationException of a method that was not built.
 */
final class FrameworkApis {
    interface Call {
        Object run() throws Throwable;
    }

    private final MainActivity mActivity;

    FrameworkApis(MainActivity a) {
        mActivity = a;
    }

    private void api(String name, Call c) {
        String answer;
        try {
            answer = String.valueOf(c.run());
        } catch (Throwable t) {
            answer = "threw " + t.getClass().getName() + ": " + t.getMessage();
        }
        mActivity.report("api_" + name + " " + answer);
    }

    void run() {
        api("open_connection", this::openConnection);
        api("battery_constants", () -> {
            // By reflection: the compiler would copy the SDK's values.
            List<Object> v = new ArrayList<>();
            for (String n : new String[] {"BATTERY_STATUS_CHARGING", "BATTERY_STATUS_FULL",
                    "BATTERY_HEALTH_GOOD", "BATTERY_HEALTH_COLD"}) {
                v.add(BatteryManager.class.getField(n).get(null));
            }
            return v;
        });
        api("stats_log", () -> StatsLog.logStart(1) + "/" + StatsLog.logStop(1) + "/"
                + StatsLog.logEvent(1));
        api("media_parser", this::mediaParser);
        api("media_cas", () -> {
            MediaCas.PluginDescriptor[] plugins = MediaCas.enumeratePlugins();
            return "supported=" + MediaCas.isSystemIdSupported(0xF6D8) + " plugins="
                    + (plugins == null ? 0 : plugins.length);
        });
        api("media_cas_new", () -> new MediaCas(0xF6D8));
        api("media_descrambler_new", () -> new MediaDescrambler(0xF6D8));
        api("appsearch_parcel", () -> {
            Parcel p = Parcel.obtain();
            try {
                new GetByDocumentIdRequest.Builder("ns").addIds("a", "b").build()
                        .writeToParcel(p, 0);
                p.setDataPosition(0);
                GetByDocumentIdRequest r = GetByDocumentIdRequest.CREATOR.createFromParcel(p);
                return r.getNamespace() + " " + new TreeSet<>(r.getIds());
            } finally {
                p.recycle();
            }
        });
        api("mediastore_open", () -> MediaStore.openFileDescriptor(
                mActivity.getContentResolver(),
                Uri.parse("content://media/external/file/2147483000"), "r", null));
        api("fingerprint", () -> {
            FingerprintManager m = mActivity.getSystemService(FingerprintManager.class);
            return m == null ? "null" : "detected=" + m.isHardwareDetected() + " enrolled="
                    + m.hasEnrolledFingerprints();
        });
        api("identity_credential", () -> IdentityCredentialStore.getInstance(mActivity));
        api("secure_element", () -> {
            CountDownLatch connected = new CountDownLatch(1);
            SEService s = new SEService(mActivity, Runnable::run, connected::countDown);
            boolean got = connected.await(1, TimeUnit.SECONDS);
            String r = "called=" + got + " connected=" + s.isConnected();
            s.shutdown();
            return r;
        });
        api("profiling", () -> {
            ProfilingManager m = mActivity.getSystemService(ProfilingManager.class);
            if (m == null) {
                return "null";
            }
            ProfilingResult[] result = new ProfilingResult[1];
            CountDownLatch done = new CountDownLatch(1);
            m.requestProfiling(ProfilingManager.PROFILING_TYPE_STACK_SAMPLING, null, null, null,
                    Runnable::run, r -> {
                        result[0] = r;
                        done.countDown();
                    });
            return done.await(10, TimeUnit.SECONDS) ? "error=" + result[0].getErrorCode()
                    : "no answer";
        });
        api("temperatures", () -> {
            HardwarePropertiesManager m = (HardwarePropertiesManager)
                    mActivity.getSystemService(Context.HARDWARE_PROPERTIES_SERVICE);
            return m == null ? "null" : m.getDeviceTemperatures(
                    HardwarePropertiesManager.DEVICE_TEMPERATURE_CPU,
                    HardwarePropertiesManager.TEMPERATURE_CURRENT).length;
        });
        api("sip", () -> SipManager.newInstance(mActivity));
    }

    /** Network.openConnection to a server of this process. */
    private Object openConnection() throws Throwable {
        Network n = mActivity.getSystemService(ConnectivityManager.class).getActiveNetwork();
        if (n == null) {
            return "no network";
        }
        try (ServerSocket server = new ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))) {
            new Thread(() -> serve(server)).start();
            HttpURLConnection c = (HttpURLConnection) n.openConnection(
                    new URL("http://127.0.0.1:" + server.getLocalPort() + "/probe"));
            c.setConnectTimeout(10_000);
            c.setReadTimeout(10_000);
            ByteArrayOutputStream body = new ByteArrayOutputStream();
            try (InputStream in = c.getInputStream()) {
                for (int b; (b = in.read()) >= 0;) {
                    body.write(b);
                }
            }
            return c.getResponseCode() + " " + body.toString("US-ASCII");
        }
    }

    private void serve(ServerSocket server) {
        try (Socket s = server.accept()) {
            InputStream in = s.getInputStream();
            StringBuilder request = new StringBuilder();
            for (int c; request.indexOf("\r\n\r\n") < 0 && (c = in.read()) >= 0;) {
                request.append((char) c);
            }
            s.getOutputStream().write(("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n"
                    + "Connection: close\r\n\r\nhello").getBytes("US-ASCII"));
        } catch (IOException e) {
            mActivity.report("api_open_connection_server " + e);
        }
    }

    /** A second of 8 kHz mono PCM in a WAV file, parsed by MediaParser. */
    private Object mediaParser() throws Throwable {
        int size = 16_000;
        byte[] file = ByteBuffer.allocate(44 + size).order(ByteOrder.LITTLE_ENDIAN)
                .put("RIFF".getBytes("US-ASCII")).putInt(36 + size)
                .put("WAVEfmt ".getBytes("US-ASCII")).putInt(16).putShort((short) 1)
                .putShort((short) 1).putInt(8000).putInt(size).putShort((short) 2)
                .putShort((short) 16).put("data".getBytes("US-ASCII")).putInt(size).array();
        Samples out = new Samples();
        MediaParser p = MediaParser.create(out);
        try {
            Bytes in = new Bytes(file);
            while (p.advance(in)) { }
            return p.getParserName() + " " + out.mTrack + " bytes=" + out.mBytes;
        } finally {
            p.release();
        }
    }

    private static final class Samples implements MediaParser.OutputConsumer {
        private final byte[] mScratch = new byte[4096];
        String mTrack = "none";
        int mBytes;

        @Override
        public void onSeekMapFound(MediaParser.SeekMap map) { }

        @Override
        public void onTrackCountFound(int count) { }

        @Override
        public void onTrackDataFound(int i, MediaParser.TrackData data) {
            mTrack = data.mediaFormat.getString(MediaFormat.KEY_MIME) + "@"
                    + data.mediaFormat.getInteger(MediaFormat.KEY_SAMPLE_RATE);
        }

        @Override
        public void onSampleDataFound(int i, MediaParser.InputReader in) throws IOException {
            mBytes += Math.max(0,
                    in.read(mScratch, 0, (int) Math.min(mScratch.length, in.getLength())));
        }

        @Override
        public void onSampleCompleted(int i, long timeUs, int flags, int n, int offset,
                MediaCodec.CryptoInfo info) { }
    }

    private static final class Bytes implements MediaParser.SeekableInputReader {
        private final byte[] mFile;
        private int mAt;

        Bytes(byte[] file) {
            mFile = file;
        }

        @Override
        public int read(byte[] buffer, int offset, int length) {
            if (mAt >= mFile.length) {
                return -1;
            }
            int n = Math.min(length, mFile.length - mAt);
            System.arraycopy(mFile, mAt, buffer, offset, n);
            mAt += n;
            return n;
        }

        @Override
        public long getPosition() {
            return mAt;
        }

        @Override
        public long getLength() {
            return mFile.length;
        }

        @Override
        public void seekToPosition(long position) {
            mAt = (int) position;
        }
    }
}
