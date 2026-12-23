/*
 * A WebView's page as a document to print (ADR 0242).
 */
package org.andruna.webkit;

import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.print.PageRange;
import android.print.PrintAttributes;
import android.print.PrintDocumentAdapter;
import android.print.PrintDocumentInfo;
import android.webkit.ValueCallback;

import java.io.FileOutputStream;
import java.io.IOException;
import java.io.OutputStream;

/**
 * {@code WebView.createPrintDocumentAdapter}: WebView2 lays the page out
 * for the paper and writes the PDF. As in Android's WebView, how many pages
 * it has is not known before it is written.
 */
final class PagePrinter extends PrintDocumentAdapter {
    /** Makes the PDF of the page for a paper. */
    interface Source {
        /**
         * {@code pages} as "1-3,5", empty for all; {@code done} gets the
         * token to read the PDF with, or null, on any thread.
         */
        void pdf(PrintAttributes paper, String pages, ValueCallback<Long> done);
    }

    private final Source mSource;
    private final String mName;
    private PrintAttributes mPaper;

    PagePrinter(Source source, String name) {
        mSource = source;
        mName = name;
    }

    @Override
    public void onLayout(PrintAttributes was, PrintAttributes now, CancellationSignal cancel,
            LayoutResultCallback callback, Bundle metadata) {
        if (now.getMediaSize() == null) {
            callback.onLayoutFailed(null);
            return;
        }
        mPaper = now;
        // The page may have changed since an earlier layout.
        callback.onLayoutFinished(new PrintDocumentInfo.Builder(mName).build(), true);
    }

    @Override
    public void onWrite(PageRange[] pages, ParcelFileDescriptor to, CancellationSignal cancel,
            WriteResultCallback callback) {
        if (mPaper == null || pages == null || pages.length == 0) {
            callback.onWriteFailed(null);
            return;
        }
        mSource.pdf(mPaper, ranges(pages), token -> {
            // Not on the thread the host's events are read on.
            Thread t = new Thread(() -> write(token, to, cancel, pages, callback),
                    "AndrunaWebViewPrint");
            t.start();
        });
    }

    private static void write(Long token, ParcelFileDescriptor to, CancellationSignal cancel,
            PageRange[] pages, WriteResultCallback callback) {
        if (token == null) {
            callback.onWriteFailed(null);
            return;
        }
        try (OutputStream out = new FileOutputStream(to.getFileDescriptor())) {
            byte[] piece;
            while ((piece = HostBridge.pdf(token, cancel.isCanceled())) != null) {
                out.write(piece);
            }
        } catch (IOException e) {
            HostBridge.pdf(token, true);
            callback.onWriteFailed(e.getMessage());
            return;
        }
        if (cancel.isCanceled()) {
            callback.onWriteCancelled();
        } else {
            callback.onWriteFinished(pages);
        }
    }

    /** The pages as WebView2 takes them, counted from 1; empty for all. */
    static String ranges(PageRange[] pages) {
        StringBuilder s = new StringBuilder();
        for (PageRange r : pages) {
            if (r.equals(PageRange.ALL_PAGES)) {
                return "";
            }
            if (s.length() > 0) {
                s.append(',');
            }
            s.append(r.getStart() + 1).append('-');
            // Up to the last page, whichever that is.
            if (r.getEnd() != Integer.MAX_VALUE) {
                s.append(r.getEnd() + 1);
            }
        }
        return s.toString();
    }
}
