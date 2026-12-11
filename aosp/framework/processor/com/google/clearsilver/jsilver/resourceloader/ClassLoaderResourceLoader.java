package com.google.clearsilver.jsilver.resourceloader;

import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;

/** Build tool only; see {@link com.google.clearsilver.jsilver.JSilver}. */
public final class ClassLoaderResourceLoader {
    private final ClassLoader mLoader;
    private final String mPath;

    public ClassLoaderResourceLoader(ClassLoader loader, String path) {
        mLoader = loader;
        mPath = path;
    }

    public String load(String name) throws IOException {
        try (InputStream in = mLoader.getResourceAsStream(mPath + "/" + name)) {
            if (in == null) {
                throw new IOException("no resource " + mPath + "/" + name);
            }
            return new String(in.readAllBytes(), StandardCharsets.UTF_8);
        }
    }
}
