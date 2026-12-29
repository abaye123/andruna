package org.andruna.webview;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.webkit.ConsoleMessage;
import android.webkit.PermissionRequest;
import android.webkit.WebChromeClient;
import android.webkit.WebMessage;
import android.webkit.WebMessagePort;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;

/**
 * postUrl, web message ports and a page's camera and microphone requests
 * (ADR 0117), against the app's own server on the loopback (a secure
 * context). Every step is reported as MainActivity reports ("webview:
 * msg-...").
 *
 * Last, a capture goes on while the task moves to the back (ADR 0248: it
 * ends), and once the test brought the activity back the page captures again.
 */
public class MessageActivity extends Activity {
    /** Echoes on the port it gets; "channel" sends the app a new port. */
    private static final String PAGE = "<!doctype html><title>Messages</title><script>"
            + "var got = [];"
            + "onmessage = function (e) {"
            + "  got.push(e.data);"
            + "  var port = e.ports[0];"
            + "  if (!port) return;"
            + "  port.onmessage = function (m) {"
            + "    got.push(m.data);"
            + "    if (m.data !== 'channel') { port.postMessage('echo ' + m.data); return; }"
            + "    var c = new MessageChannel();"
            + "    c.port1.onmessage = function (x) { c.port1.postMessage('heard ' + x.data); };"
            + "    port.postMessage('take', [c.port2]);"
            + "  };"
            + "};"
            + "function capture(what) {"
            + "  navigator.mediaDevices.getUserMedia({audio: true, video: true}).then("
            + "    function (s) {"
            + "      console.log('capture ' + what + ' '"
            + "          + s.getTracks().map(function (t) { return t.kind; }).sort());"
            + "      s.getTracks().forEach(function (t) {"
            + "        if (what !== 'kept') { t.stop(); return; }"
            + "        t.onended = function () { console.log('ended ' + t.kind); };"
            + "      });"
            + "    }, function (e) { console.log('capture ' + what + ' ' + e.name); });"
            + "}</script>";

    private WebView mWeb;
    private String mOrigin;
    private boolean mPosted;
    private boolean mLoaded;
    private boolean mLeft;

    private static void report(String s) {
        MainActivity.report(s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        mWeb = new WebView(this);
        setContentView(mWeb);
        mWeb.getSettings().setJavaScriptEnabled(true);
        mWeb.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onConsoleMessage(ConsoleMessage m) {
                console(m.message());
                return true;
            }
        });
        mWeb.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String url) {
                if (url.equals(mOrigin + "/post") && !mPosted) {
                    mPosted = true;
                    view.evaluateJavascript("document.title", t -> {
                        report("msg-post " + t);
                        view.loadUrl(mOrigin + "/page");
                    });
                } else if (url.equals(mOrigin + "/page") && !mLoaded) {
                    mLoaded = true;
                    messages();
                }
            }
        });
        new Thread(() -> {
            try {
                ServerSocket server =
                        new ServerSocket(0, 16, InetAddress.getByName("127.0.0.1"));
                runOnUiThread(() -> {
                    mOrigin = "http://127.0.0.1:" + server.getLocalPort();
                    mWeb.postUrl(mOrigin + "/post",
                            "a=1&b=%D7%A9".getBytes(StandardCharsets.UTF_8));
                });
                while (true) {
                    Socket s = server.accept();
                    new Thread(() -> serve(s), "msg-connection").start();
                }
            } catch (IOException e) {
                report("msg-server failed " + e);
            }
        }, "msg-server").start();
    }

    /** Answers a POST with its content type and body as the title. */
    private static void serve(Socket s) {
        try (Socket c = s) {
            InputStream in = c.getInputStream();
            StringBuilder line = new StringBuilder();
            String first = null;
            String type = "none";
            int length = 0;
            for (int b; (b = in.read()) >= 0; ) {
                if (b != '\n') {
                    line.append((char) b);
                    continue;
                }
                String l = line.toString().trim();
                line.setLength(0);
                if (l.isEmpty()) break;
                String lower = l.toLowerCase();
                if (first == null) first = l;
                if (lower.startsWith("content-type:")) type = l.substring(13).trim();
                if (lower.startsWith("content-length:")) {
                    length = Integer.parseInt(l.substring(15).trim());
                }
            }
            if (first == null) return;
            byte[] body = new byte[length];
            for (int n = 0, r; n < length && (r = in.read(body, n, length - n)) > 0; ) n += r;
            String page = PAGE;
            if (first.contains("/post ")) {
                page = "<title>" + first.split(" ")[0] + " " + type + " "
                        + new String(body, StandardCharsets.UTF_8).replace("&", "&amp;")
                        + "</title>";
            }
            byte[] b = page.getBytes(StandardCharsets.UTF_8);
            OutputStream out = c.getOutputStream();
            out.write(("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: " + b.length
                    + "\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n")
                    .getBytes(StandardCharsets.UTF_8));
            out.write(b);
            out.flush();
        } catch (IOException e) {
            // The connection ended.
        }
    }

    private static void refused(String what, Runnable r) {
        try {
            r.run();
            report("msg-refused " + what + ": not refused");
        } catch (IllegalStateException e) {
            report("msg-refused " + what + ": " + e.getMessage());
        }
    }

    private static WebMessagePort.WebMessageCallback on(PortMessage f) {
        return new WebMessagePort.WebMessageCallback() {
            @Override
            public void onMessage(WebMessagePort port, WebMessage message) {
                f.onMessage(port, message);
            }
        };
    }

    private interface PortMessage {
        void onMessage(WebMessagePort port, WebMessage message);
    }

    private void messages() {
        // A channel with both ends in the app: what was sent waits for the
        // callback, which runs on its handler's thread.
        WebMessagePort[] own = mWeb.createWebMessageChannel();
        own[0].postMessage(new WebMessage("early"));
        HandlerThread thread = new HandlerThread("msg-port");
        thread.start();
        own[1].setWebMessageCallback(on((p, m) -> report("msg-own " + m.getData() + " on "
                + Thread.currentThread().getName() + " ports=" + (m.getPorts() != null))),
                new Handler(thread.getLooper()));

        // Only the page of the target origin gets a message.
        mWeb.postWebMessage(new WebMessage("elsewhere"), Uri.parse("https://example.com"));
        WebMessagePort[] c = mWeb.createWebMessageChannel();
        refused("source", () -> c[0].postMessage(
                new WebMessage("x", new WebMessagePort[] {c[0]})));
        refused("started", () -> mWeb.postWebMessage(
                new WebMessage("x", new WebMessagePort[] {own[0]}), Uri.parse("*")));
        c[0].postMessage(new WebMessage("before"));
        mWeb.postWebMessage(new WebMessage("port", new WebMessagePort[] {c[1]}),
                Uri.parse(mOrigin));
        refused("transferred", () -> c[1].postMessage(new WebMessage("x")));
        c[0].setWebMessageCallback(on((p, m) -> {
            if (m.getPorts() == null) {
                report("msg-port " + m.getData());
                if (m.getData().equals("echo before")) p.postMessage(new WebMessage("channel"));
                return;
            }
            WebMessagePort sent = m.getPorts()[0];
            report("msg-port " + m.getData() + " ports=" + m.getPorts().length);
            sent.setWebMessageCallback(on((q, n) -> {
                report("msg-sent-port " + n.getData());
                q.close();
                refused("closed", () -> q.postMessage(new WebMessage("x")));
                mWeb.evaluateJavascript("got", g -> {
                    report("msg-got " + g);
                    capture("unheld");
                });
            }));
            sent.postMessage(new WebMessage("hello"));
        }));
    }

    /** The page asks for both devices; {@link #console} goes on. */
    private void capture(String what) {
        boolean ask = !what.equals("default");
        mWeb.setWebChromeClient(!ask ? new WebChromeClient() {
            @Override
            public boolean onConsoleMessage(ConsoleMessage m) {
                console(m.message());
                return true;
            }
        } : new WebChromeClient() {
            @Override
            public boolean onConsoleMessage(ConsoleMessage m) {
                console(m.message());
                return true;
            }

            @Override
            public void onPermissionRequest(PermissionRequest r) {
                String[] resources = r.getResources();
                Arrays.sort(resources);
                report("msg-permission " + what + " " + r.getOrigin() + " "
                        + String.join(",", resources));
                if (what.equals("denied")) {
                    r.deny();
                } else if (what.equals("part")) {
                    r.grant(new String[] {PermissionRequest.RESOURCE_VIDEO_CAPTURE});
                } else {
                    r.grant(resources);
                }
                refused("again", r::deny);
            }
        });
        mWeb.evaluateJavascript("capture('" + what + "')", null);
    }

    private void console(String m) {
        if (m.startsWith("ended ")) report("msg-" + m + " left=" + mLeft);
        if (!m.startsWith("capture ")) return;
        report("msg-" + m);
        switch (m.split(" ")[1]) {
            case "unheld":
                // The test allows both permissions now.
                whenHeld();
                break;
            case "held":
                capture("part");
                break;
            case "part":
                capture("denied");
                break;
            case "denied":
                capture("default");
                break;
            case "default":
                capture("kept");
                break;
            case "kept":
                // Long enough that an end without a reason would be seen.
                mWeb.postDelayed(() -> {
                    mLeft = true;
                    report("msg-leaves " + moveTaskToBack(true));
                }, 3000);
                break;
            default:
                report("msg-done");
        }
    }

    @Override
    protected void onRestart() {
        super.onRestart();
        if (mLeft) capture("back");
    }

    private void whenHeld() {
        if (checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED
                && checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                        == PackageManager.PERMISSION_GRANTED) {
            capture("held");
        } else {
            mWeb.postDelayed(this::whenHeld, 200);
        }
    }

    @Override
    protected void onDestroy() {
        if (mWeb != null) mWeb.destroy();
        super.onDestroy();
    }
}
