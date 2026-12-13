package org.andruna.webview;

import android.util.Base64;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.security.KeyFactory;
import java.security.KeyStore;
import java.security.PrivateKey;
import java.security.cert.Certificate;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.security.spec.PKCS8EncodedKeySpec;

import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLPeerUnverifiedException;
import javax.net.ssl.SSLServerSocket;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509TrustManager;

/**
 * The app's own servers on the loopback for AuthActivity: an HTTP server
 * (a start page, an attachment, a page behind Basic authentication) and a
 * TLS server with a certificate WebView2 does not trust that asks for a
 * client certificate (from the test root) and says whether it got one.
 */
final class AuthServers {
    static final String USER = "andruna";
    static final String PASSWORD = "s3cret pass";
    static final String REALM = "Andruna Basic";

    private AuthServers() {}

    /** Starts the HTTP server; its port. */
    static int http() throws IOException {
        ServerSocket server = new ServerSocket(0, 16, InetAddress.getByName("127.0.0.1"));
        Thread t = new Thread(() -> {
            while (true) {
                try {
                    Socket s = server.accept();
                    new Thread(() -> serveHttp(s), "auth-http").start();
                } catch (IOException e) {
                    return;
                }
            }
        }, "auth-http-server");
        t.setDaemon(true);
        t.start();
        return server.getLocalPort();
    }

    /** The request line and the Authorization header of a request. */
    private static String[] readHead(InputStream in) throws IOException {
        StringBuilder line = new StringBuilder();
        String first = null;
        String authorization = "";
        for (int b; (b = in.read()) >= 0; ) {
            if (b == '\n') {
                String l = line.toString().trim();
                line.setLength(0);
                if (l.isEmpty()) {
                    return new String[] {first, authorization};
                }
                if (first == null) {
                    first = l;
                } else if (l.toLowerCase().startsWith("authorization:")) {
                    authorization = l.substring("authorization:".length()).trim();
                }
            } else {
                line.append((char) b);
            }
        }
        return null;
    }

    private static void serveHttp(Socket s) {
        String expected = "Basic " + Base64.encodeToString(
                (USER + ":" + PASSWORD).getBytes(StandardCharsets.UTF_8), Base64.NO_WRAP);
        try (Socket c = s) {
            InputStream in = c.getInputStream();
            OutputStream out = c.getOutputStream();
            while (true) {
                String[] head = readHead(in);
                if (head == null || head[0] == null) return;
                String path = head[0].split(" ")[1];
                if (path.startsWith("/report.bin")) {
                    byte[] body = new byte[4096];
                    write(out, "200 OK", "Content-Type: application/octet-stream\r\n"
                            + "Content-Disposition: attachment; filename=\"report.bin\"\r\n", body);
                } else if (path.startsWith("/basic") && expected.equals(head[1])) {
                    write(out, "200 OK", "Content-Type: text/html\r\n",
                            "<title>Signed in</title><p>welcome".getBytes(StandardCharsets.UTF_8));
                } else if (path.startsWith("/basic")) {
                    write(out, "401 Unauthorized", "Content-Type: text/html\r\n"
                            + "WWW-Authenticate: Basic realm=\"" + REALM + "\"\r\n",
                            "<title>Refused</title><p>sign in".getBytes(StandardCharsets.UTF_8));
                } else {
                    write(out, "200 OK", "Content-Type: text/html\r\n",
                            "<title>Start</title><p>start".getBytes(StandardCharsets.UTF_8));
                }
            }
        } catch (IOException e) {
            // The connection ended.
        }
    }

    private static void write(OutputStream out, String status, String headers, byte[] body)
            throws IOException {
        out.write(("HTTP/1.1 " + status + "\r\n" + headers + "Content-Length: " + body.length
                + "\r\nCache-Control: no-store\r\n\r\n").getBytes(StandardCharsets.UTF_8));
        out.write(body);
        out.flush();
    }

    /** Starts the TLS server; its port. */
    static int tls() throws Exception {
        CertificateFactory cf = CertificateFactory.getInstance("X.509");
        Certificate cert = cf.generateCertificate(new ByteArrayInputStream(
                Base64.decode(TestKeys.SERVER_CERT, Base64.DEFAULT)));
        X509Certificate root = (X509Certificate) cf.generateCertificate(new ByteArrayInputStream(
                Base64.decode(TestKeys.ROOT_CERT, Base64.DEFAULT)));
        PrivateKey key = KeyFactory.getInstance("EC").generatePrivate(
                new PKCS8EncodedKeySpec(Base64.decode(TestKeys.SERVER_KEY, Base64.DEFAULT)));
        KeyStore ks = KeyStore.getInstance(KeyStore.getDefaultType());
        ks.load(null, null);
        ks.setKeyEntry("server", key, new char[0], new Certificate[] {cert});
        KeyManagerFactory kmf =
                KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        kmf.init(ks, new char[0]);
        // Client certificates of the test root are asked for; none is
        // required.
        TrustManager tm = new X509TrustManager() {
            @Override
            public void checkClientTrusted(X509Certificate[] chain, String authType) {}

            @Override
            public void checkServerTrusted(X509Certificate[] chain, String authType) {}

            @Override
            public X509Certificate[] getAcceptedIssuers() {
                return new X509Certificate[] {root};
            }
        };
        SSLContext ctx = SSLContext.getInstance("TLS");
        ctx.init(kmf.getKeyManagers(), new TrustManager[] {tm}, null);
        SSLServerSocket server = (SSLServerSocket) ctx.getServerSocketFactory()
                .createServerSocket(0, 16, InetAddress.getByName("127.0.0.1"));
        server.setWantClientAuth(true);
        Thread t = new Thread(() -> {
            while (true) {
                try {
                    SSLSocket s = (SSLSocket) server.accept();
                    new Thread(() -> serveTls(s), "auth-tls").start();
                } catch (IOException e) {
                    return;
                }
            }
        }, "auth-tls-server");
        t.setDaemon(true);
        t.start();
        return server.getLocalPort();
    }

    private static void serveTls(SSLSocket s) {
        try (SSLSocket c = s) {
            InputStream in = c.getInputStream();
            OutputStream out = c.getOutputStream();
            while (true) {
                String[] head = readHead(in);
                if (head == null || head[0] == null) return;
                String client;
                try {
                    client = ((X509Certificate) c.getSession().getPeerCertificates()[0])
                            .getSubjectX500Principal().getName();
                } catch (SSLPeerUnverifiedException e) {
                    client = "none";
                }
                write(out, "200 OK", "Content-Type: text/html\r\n",
                        ("<title>TLS client=" + client + "</title><p>tls")
                                .getBytes(StandardCharsets.UTF_8));
            }
        } catch (IOException e) {
            // A refused handshake ends that connection only.
        }
    }
}
