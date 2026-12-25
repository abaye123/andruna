package org.andruna.dns;

import android.app.Activity;
import android.net.ConnectivityManager;
import android.net.DnsResolver;
import android.net.Network;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.system.ErrnoException;
import android.system.OsConstants;
import android.util.Log;

import java.io.File;
import java.net.InetAddress;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;

/**
 * Raw DNS queries of an app (crates/andruna-sysd/tests/dns_queries.rs):
 * android.net.DnsResolver, whose answers come through a descriptor in a
 * message queue, and the NDK's functions (jni/dnstest.c). Each step is
 * reported as "dns: ...". The names need no network, except those of the
 * lines that start with "online", which say what a server answered.
 */
public class MainActivity extends Activity {
    private static final String TAG = "DnsTest";
    private static final int TYPE_CNAME = 5;
    private static final int TYPE_TXT = 16;
    private static final int TYPE_DNSKEY = 48;

    private final DnsResolver mResolver = DnsResolver.getInstance();
    private final Executor mExecutor = Executors.newCachedThreadPool();

    private static native String queries();

    private static void report(String s) {
        Log.w(TAG, "dns: " + s);
    }

    /** What a callback got, as text. */
    private static class Answer<T> extends CompletableFuture<String>
            implements DnsResolver.Callback<T> {
        @Override
        public void onAnswer(T answer, int rcode) {
            String text;
            if (answer instanceof byte[]) {
                byte[] b = (byte[]) answer;
                int n = b.length;
                text = "message " + ((b[6] & 0xff) << 8 | b[7] & 0xff) + " end " + (b[n - 4] & 0xff)
                        + "." + (b[n - 3] & 0xff) + "." + (b[n - 2] & 0xff) + "." + (b[n - 1] & 0xff);
            } else {
                List<String> l = new ArrayList<>();
                for (Object a : (List<?>) answer) {
                    l.add(((InetAddress) a).getHostAddress());
                }
                text = l.toString();
            }
            complete("rcode " + rcode + " " + text);
        }

        @Override
        public void onError(DnsResolver.DnsException e) {
            Throwable c = e.getCause();
            complete("error " + e.code + " " + (c instanceof ErrnoException
                    ? OsConstants.errnoName(((ErrnoException) c).errno) : String.valueOf(c)));
        }

        String text() throws Exception {
            return get(60, TimeUnit.SECONDS);
        }
    }

    private Answer<List<InetAddress>> query(Network n, String name, int type, int flags,
            CancellationSignal cancel) {
        Answer<List<InetAddress>> a = new Answer<>();
        mResolver.query(n, name, type, flags, mExecutor, cancel, a);
        return a;
    }

    private Answer<byte[]> raw(String name, int type) {
        Answer<byte[]> a = new Answer<>();
        mResolver.rawQuery(null, name, DnsResolver.CLASS_IN, type, 0, mExecutor, null, a);
        return a;
    }

    private static int descriptors() {
        return new File("/proc/self/fd").list().length;
    }

    private void checks() throws Exception {
        // Two at once.
        Answer<List<InetAddress>> a =
                query(null, "192.0.2.7", DnsResolver.TYPE_A, DnsResolver.FLAG_EMPTY, null);
        Answer<List<InetAddress>> b =
                query(null, "192.0.2.8", DnsResolver.TYPE_A, DnsResolver.FLAG_NO_CACHE_LOOKUP, null);
        report("two " + a.text() + " and " + b.text());
        report("raw " + raw("localhost", DnsResolver.TYPE_A).text());
        report("raw six " + raw("localhost", DnsResolver.TYPE_AAAA).text());
        report("unsupported " + raw("localhost", TYPE_DNSKEY).text().substring(0, 17));

        Network active = getSystemService(ConnectivityManager.class).getActiveNetwork();
        report("active " + (active == null ? "none"
                : query(active, "192.0.2.9", DnsResolver.TYPE_A, 0, null).text()));
        report("absent " + query(Network.fromNetworkHandle(9999L << 32 | 0xcafed00dL),
                "192.0.2.7", DnsResolver.TYPE_A, 0, null).text());
        Answer<byte[]> broken = new Answer<>();
        mResolver.rawQuery(null, new byte[] {1, 2, 3}, 0, mExecutor, null, broken);
        report("broken " + broken.text());

        // Given up while they run: no answer comes, no descriptor stays.
        int before = descriptors();
        List<Answer<List<InetAddress>>> given = new ArrayList<>();
        for (int i = 0; i < 20; i++) {
            CancellationSignal cancel = new CancellationSignal();
            given.add(query(null, "nobody-has-this-name-" + i, DnsResolver.TYPE_A, 0, cancel));
            cancel.cancel();
        }
        int after = descriptors();
        Thread.sleep(500);
        int told = 0;
        for (Answer<List<InetAddress>> g : given) {
            told += g.isDone() ? 1 : 0;
        }
        report("canceled told " + told + " descriptors left " + (after - before));

        for (String line : queries().split("\n")) {
            report(line);
        }
        online();
    }

    private void online() throws Exception {
        String name = "one.one.one.one";
        try {
            HashSet<InetAddress> want = new HashSet<>(Arrays.asList(InetAddress.getAllByName(name)));
            HashSet<InetAddress> got = new HashSet<>();
            CompletableFuture<String> done = new CompletableFuture<>();
            mResolver.query(null, name, DnsResolver.FLAG_EMPTY, mExecutor, null,
                    new DnsResolver.Callback<List<InetAddress>>() {
                        @Override
                        public void onAnswer(List<InetAddress> answer, int rcode) {
                            got.addAll(answer);
                            done.complete("rcode " + rcode);
                        }

                        @Override
                        public void onError(DnsResolver.DnsException e) {
                            done.complete("error " + e);
                        }
                    });
            String r = done.get(60, TimeUnit.SECONDS);
            report("online " + r + " as getaddrinfo " + (!got.isEmpty() && want.containsAll(got)));
        } catch (java.net.UnknownHostException e) {
            report("online no name");
        }
        report("online missing " + raw("nobody.has.this.invalid", TYPE_TXT).text().substring(0, 17));
        report("online alias " + raw("www.microsoft.com", TYPE_CNAME).text().substring(0, 17));
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        System.loadLibrary("dnstest");
        new Thread(() -> {
            try {
                checks();
                report("ready");
            } catch (Throwable e) {
                report("failed " + Log.getStackTraceString(e).replace('\n', ' '));
            }
        }, "dns-test").start();
    }

    @Override
    protected void onResume() {
        super.onResume();
        finish();
    }
}
