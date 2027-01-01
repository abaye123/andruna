// Runtime.exec and ProcessBuilder on Andruna (ADR 0225), the shell
// (ADR 0226) and toybox's commands (ADR 0276), run by
// tests/child_process.rs. Each result is one line on standard output.

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

public class ExecMain {
    static String readAll(InputStream in) throws IOException {
        ByteArrayOutputStream b = new ByteArrayOutputStream();
        byte[] buf = new byte[4096];
        int n;
        while ((n = in.read(buf)) > 0) {
            b.write(buf, 0, n);
        }
        return b.toString("UTF-8").trim();
    }

    static final File DIR = new File("/data/local/tmp/tools");

    /** Runs `cmd` in DIR with `in` as its input: "[line|line] status". */
    static String run(InputStream in, String... cmd) throws Exception {
        ProcessBuilder pb = new ProcessBuilder(cmd);
        pb.directory(DIR);
        pb.redirectErrorStream(true);
        Process p = pb.start();
        try (OutputStream o = p.getOutputStream()) {
            if (in != null) {
                byte[] buf = new byte[4096];
                int n;
                while ((n = in.read(buf)) > 0) {
                    o.write(buf, 0, n);
                }
            }
        }
        String out = readAll(p.getInputStream());
        return "[" + out.replace('\n', '|') + "] " + p.waitFor();
    }

    static InputStream text(String s) throws IOException {
        return new java.io.ByteArrayInputStream(s.getBytes("UTF-8"));
    }

    static final String TOKEN = "F*D^W@#FGF";

    /** One line, or null at the end or after 30 s. */
    static String within(java.util.concurrent.BlockingQueue<String> lines) throws Exception {
        String l = lines.poll(30, java.util.concurrent.TimeUnit.SECONDS);
        return l == null || l.equals("\0end") ? null : l;
    }

    /**
     * What an app's root shell library says to a shell it keeps open (report
     * 226): subshells first, whose output is discarded, then commands, each
     * followed by a token it waits for without a limit.
     */
    static void rootShell() throws Exception {
        ProcessBuilder pb = new ProcessBuilder("sh");
        pb.redirectErrorStream(true);
        Process p = pb.start();
        java.util.concurrent.BlockingQueue<String> lines =
                new java.util.concurrent.LinkedBlockingQueue<>();
        Thread reader = new Thread(() -> {
            try (java.io.BufferedReader r = new java.io.BufferedReader(
                    new java.io.InputStreamReader(p.getInputStream()))) {
                String l;
                while ((l = r.readLine()) != null) {
                    lines.add(l);
                }
            } catch (IOException e) {
                lines.add("error " + e.getMessage());
            }
            lines.add("\0end");
        });
        reader.setDaemon(true);
        reader.start();
        OutputStream o = p.getOutputStream();
        StringBuilder said = new StringBuilder();
        try {
            o.write("echo Started\n".getBytes());
            o.flush();
            said.append(within(lines));
            o.write(("(echo -17 > /proc/" + android.system.Os.getpid()
                    + "/oom_adj) &> /dev/null\n").getBytes());
            o.write("(echo -17 > /proc/$$/oom_adj) &> /dev/null\n".getBytes());
            o.flush();
            String[] commands = {"id | cat", "echo $(echo nested $(echo words))", "(exit 4)"};
            for (int n = 0; n < commands.length; n++) {
                o.write((commands[n] + "\necho " + TOKEN + " " + n + " $?\n").getBytes());
                o.flush();
                String l;
                while ((l = within(lines)) != null) {
                    said.append('|').append(l.replaceAll("^(uid=).*", "$1"));
                    if (l.startsWith(TOKEN)) {
                        break;
                    }
                }
                if (l == null) {
                    said.append("|no answer");
                    break;
                }
            }
            o.write("exit 3\n".getBytes());
            o.flush();
        } catch (IOException e) {
            said.append("|").append(e.getMessage());
        }
        boolean ended = p.waitFor(30, java.util.concurrent.TimeUnit.SECONDS);
        if (!ended) {
            p.destroyForcibly();
        }
        System.out.println("root-shell [" + said + "] " + (ended ? p.exitValue() : "running"));
    }

    static void tools() throws Exception {
        DIR.mkdirs();
        System.out.println("files " + run(null, "sh", "-c",
                "echo one > a; echo two > b; cat a b > c; ls; wc -l c; grep -n two c; sort -r c"));
        System.out.println("rename " + run(null, "sh", "-c", "mv c d; cp d e; rm d; ls -1 e"));
        // Commands that start a program: in a child, and in their own place.
        System.out.println("xargs " + run(text("x y"), "xargs", "echo", "got"));
        System.out.println("find " + run(null, "find", ".", "-name", "a", "-exec", "cat", "{}", ";"));
        System.out.println("env " + run(null, "env", "TOOL=value", "printenv", "TOOL"));
        System.out.println("nice " + run(null, "nice", "-n", "5", "sh", "-c", "echo in; exit 9"));
        System.out.println("env-missing " + run(null, "env", "no-such-program"));
        // tar runs gzip, and itself again when it cannot rewind its input.
        System.out.println("tar " + run(null, "tar", "-czf", "t.tgz", "a", "b"));
        try (InputStream in = new FileInputStream(new File(DIR, "t.tgz"))) {
            System.out.println("untar " + run(in, "tar", "-t"));
        }
        System.out.println("md5sum " + run(text("abc"), "md5sum"));
        // A shell that stays open and is asked who it is, as an app does that
        // looks for a root shell; it waits for the answer.
        Process kept = Runtime.getRuntime().exec("sh");
        java.io.BufferedReader told = new java.io.BufferedReader(
                new java.io.InputStreamReader(kept.getInputStream()));
        OutputStream ask = kept.getOutputStream();
        ask.write("echo there\n".getBytes());
        ask.flush();
        String there = told.readLine();
        ask.write("id; echo end\n".getBytes());
        ask.flush();
        String id = told.readLine();
        ask.write("exit 3\n".getBytes());
        ask.flush();
        System.out.println("kept [" + there + "|" + id.replaceAll("[0-9(].*", "") + "] "
                + kept.waitFor());
        rootShell();
        // Every command that is installed is one toybox has.
        java.util.List<String> known = java.util.Arrays.asList(
                run(null, "toybox").replaceAll("[|]", " ").replaceAll("^\\[|\\] 0$", "").split(" +"));
        java.util.List<String> unknown = new java.util.ArrayList<>();
        int installed = 0;
        for (String n : new File("/system/bin").list()) {
            if (n.equals("getprop") || n.equals("sh") || n.equals("mksh") || n.equals("toybox")) {
                continue;
            }
            installed++;
            if (!known.contains(n)) {
                unknown.add(n);
            }
        }
        System.out.println("installed " + (installed > 150) + " " + unknown);
    }

    public static void main(String[] args) throws Exception {
        // As the app of report #103 does: the program found on PATH.
        Process p = Runtime.getRuntime().exec(new String[] {"getprop", "ro.build.version.sdk"});
        String out = readAll(p.getInputStream());
        int code = p.waitFor();
        System.out.println("exec [" + out + "] " + code);

        // ProcessBuilder with standard error in the output.
        ProcessBuilder pb = new ProcessBuilder("/system/bin/getprop", "-Z");
        pb.redirectErrorStream(true);
        Process q = pb.start();
        String err = readAll(q.getInputStream());
        int c2 = q.waitFor();
        System.out.println("builder " + c2 + " " + (err.contains("not supported") ? "message" : "[" + err + "]"));

        // The shell: a built-in, then a program it starts (ADR 0226).
        Process sh = Runtime.getRuntime().exec(
                new String[] {"sh", "-c", "echo hi; getprop ro.build.version.sdk"});
        String shOut = readAll(sh.getInputStream());
        int c3 = sh.waitFor();
        System.out.println("shell [" + shOut.replace('\n', '|') + "] " + c3);

        // The exit status of the shell's last program, and of exit.
        Process st = Runtime.getRuntime().exec(
                new String[] {"/system/bin/sh", "-c", "getprop -Z 2>/dev/null"});
        readAll(st.getInputStream());
        int c4 = st.waitFor();
        Process ex = Runtime.getRuntime().exec(new String[] {"/system/bin/sh", "-c", "exit 7"});
        int c5 = ex.waitFor();
        System.out.println("shell-status " + c4 + " " + c5);

        // A program that does not exist: IOException with the errno.
        try {
            Runtime.getRuntime().exec("/system/bin/no-such-program");
            System.out.println("missing started");
        } catch (IOException e) {
            String m = String.valueOf(e.getMessage());
            System.out.println("missing " + (m.contains("error=2") ? "ENOENT" : m));
        }
        tools();
        System.out.println("exec done");
    }
}
