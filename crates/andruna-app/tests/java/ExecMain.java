// Runtime.exec and ProcessBuilder on Andruna (ADR 0225), and the shell
// (ADR 0226), run by tests/child_process.rs. Each result is one line on
// standard output.

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;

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
        System.out.println("exec done");
    }
}
