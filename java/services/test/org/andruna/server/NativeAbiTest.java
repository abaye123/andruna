package org.andruna.server;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.file.Files;
import java.util.List;
import java.util.zip.CRC32;
import java.util.zip.ZipEntry;
import java.util.zip.ZipOutputStream;

/**
 * Host test of {@link NativeAbi}: the native library ABI the system
 * server's packages report (primaryCpuAbi, nativeLibraryDir). Run by
 * {@code python java/services/build.py --test}; exits 1 on a failure.
 */
public final class NativeAbiTest {
    private static int sFailures;

    private static void same(Object got, Object want, String what) {
        if (want == null ? got != null : !want.equals(got)) {
            sFailures++;
            System.out.println("FAIL " + what + ": " + got);
        }
    }

    private static String primary(List<String> apks, String machine) {
        return NativeAbi.primary(apks, machine, (apk, e) -> {
            sFailures++;
            System.out.println("FAIL cannot read " + apk + ": " + e);
        });
    }

    /** An APK (a zip) with the given entries, stored (uncompressed) when asked. */
    private static String apk(File dir, String name, boolean stored, String... entries)
            throws IOException {
        File f = new File(dir, name);
        byte[] data = {0x7f, 'E', 'L', 'F'};
        try (ZipOutputStream z = new ZipOutputStream(new FileOutputStream(f))) {
            for (String e : entries) {
                ZipEntry ze = new ZipEntry(e);
                if (stored) {
                    CRC32 crc = new CRC32();
                    crc.update(data);
                    ze.setMethod(ZipEntry.STORED);
                    ze.setSize(data.length);
                    ze.setCrc(crc.getValue());
                }
                z.putNextEntry(ze);
                z.write(data);
                z.closeEntry();
            }
        }
        return f.getPath();
    }

    public static void main(String[] args) throws IOException {
        File dir = Files.createTempDirectory("nativeabi").toFile();
        String dex = "classes.dex";

        String arm = apk(dir, "arm.apk", false, dex, "lib/arm64-v8a/libgame.so");
        same(primary(List.of(arm), "x86_64"), "arm64-v8a",
                "an arm64-only app on x64 uses arm64-v8a");
        same(NativeAbi.instructionSet("arm64-v8a"), "arm64",
                "arm64-v8a libraries are in lib/arm64");
        same(primary(List.of(arm), "arm64-v8a"), "arm64-v8a", "an arm64-only app on ARM64");

        String both = apk(dir, "both.apk", false, dex, "lib/arm64-v8a/libgame.so",
                "lib/x86_64/libgame.so");
        same(primary(List.of(both), "x86_64"), "x86_64", "x86_64 is preferred on x64");
        same(NativeAbi.instructionSet("x86_64"), "x86_64", "x86_64 libraries in lib/x86_64");
        same(primary(List.of(both), "arm64-v8a"), "arm64-v8a", "arm64-v8a on ARM64");

        String x86only = apk(dir, "x86.apk", false, dex, "lib/x86_64/libgame.so");
        same(primary(List.of(x86only), "arm64-v8a"), null,
                "x86_64 code is not installable on ARM64");

        String mapped = apk(dir, "mapped.apk", true, dex, "lib/x86_64/libgame.so");
        same(primary(List.of(mapped), "x86_64"), "x86_64",
                "stored libraries (extractNativeLibs=false) count");

        String base = apk(dir, "base.apk", false, dex, "assets/a.txt");
        String split = apk(dir, "split_config.arm64_v8a.apk", false,
                "lib/arm64-v8a/libgame.so");
        same(primary(List.of(base, split), "x86_64"), "arm64-v8a",
                "libraries in a config split");
        same(primary(List.of(base), "x86_64"), null, "no native code");

        String nested = apk(dir, "nested.apk", false, dex, "lib/x86_64/sub/libx.so",
                "lib/x86_64/readme.txt");
        same(primary(List.of(nested), "x86_64"), null,
                "only .so files directly in lib/<abi>/ count");

        same(NativeAbi.instructionSet("armeabi-v7a"), "arm", "armeabi-v7a in lib/arm");

        // The order of ro.product.cpu.abilist on x64 (Build.SUPPORTED_ABIS,
        // ADR 0223), whose first entry Packages.abi() passes here.
        same(String.join(",", NativeAbi.installable("x86_64")), "x86_64,arm64-v8a",
                "the installable ABIs follow the ABI list on x64");
        same(String.join(",", NativeAbi.installable("arm64-v8a")), "arm64-v8a",
                "the installable ABIs follow the ABI list on ARM64");

        for (File f : dir.listFiles()) {
            f.delete();
        }
        dir.delete();
        if (sFailures > 0) {
            System.exit(1);
        }
        System.out.println("NativeAbiTest: ok");
    }
}
