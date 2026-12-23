package org.andruna.pdf;

import android.app.Activity;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.Rect;
import android.graphics.pdf.PdfDocument;
import android.graphics.pdf.PdfRenderer;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.print.PageRange;
import android.print.PrintAttributes;
import android.print.PrintDocumentAdapter;
import android.print.PrintDocumentInfo;
import android.print.PrintJob;
import android.print.PrintManager;
import android.print.pdf.PrintedPdfDocument;
import android.util.Log;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.Arrays;

/**
 * android.graphics.pdf.PdfRenderer (ADR 0168) on assets/pages.pdf, written
 * by build.py: page 1 is 200 x 100 points, its left half red, its top right
 * quarter blue and its bottom right quarter unpainted; page 2 is 300 x 400
 * points with a green 100 point square at (100, 150)-(200, 250) in PDF
 * coordinates. On start it reports:
 *
 * <ol>
 *   <li>the page count and each page's size;</li>
 *   <li>page 1 rendered for display into a 200 x 100 bitmap filled with
 *       gray first, without clip or matrix: the pixels at the center of
 *       the red half, the blue quarter and the unpainted quarter (which
 *       keeps the gray, as PDFium does not paint a background);</li>
 *   <li>the same with a clip of the right half, without a matrix: the
 *       page is stretched into the clip and the left half keeps the
 *       gray;</li>
 *   <li>the same with a matrix that scales by 2, into a 400 x 200
 *       bitmap;</li>
 *   <li>page 2 rendered for print, with a matrix that scales by 0.5 and
 *       moves the page 10 pixels right, into a 160 x 200 bitmap;</li>
 *   <li>what the renderer does after close and for a page index out of
 *       range, and for a file that is not a PDF;</li>
 *   <li>a PDF written with PdfDocument (ADR 0242), read back;</li>
 *   <li>what printing does: a document printed, one whose dialog is
 *       closed, and one the app cannot lay out.</li>
 * </ol>
 *
 * Each report is logged at warning level (which sysd keeps), prefixed
 * "pdf: "; crates/andruna-sysd/tests/pdf_app.rs reads them.
 */
public class MainActivity extends Activity {
    static final String TAG = "PdfApp";
    static final int GRAY = 0xff808080;

    static void report(String s) {
        Log.w(TAG, "pdf: " + s);
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        new Thread(() -> {
            try {
                run();
                report("done");
            } catch (Throwable t) {
                Log.e(TAG, "failed", t);
                report("failed " + t);
            }
        }).start();
    }

    static String hex(int c) {
        return String.format("%08x", c);
    }

    static Bitmap gray(int w, int h) {
        Bitmap b = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
        b.eraseColor(GRAY);
        return b;
    }

    /** "x,y=aarrggbb" for each point. */
    static String pixels(Bitmap b, int... xy) {
        StringBuilder s = new StringBuilder();
        for (int i = 0; i < xy.length; i += 2) {
            if (s.length() > 0) {
                s.append(' ');
            }
            s.append(xy[i]).append(',').append(xy[i + 1]).append('=')
                    .append(hex(b.getPixel(xy[i], xy[i + 1])));
        }
        return s.toString();
    }

    File copyAsset(String name) throws IOException {
        File f = new File(getCacheDir(), name);
        try (InputStream in = getAssets().open(name);
                OutputStream out = new FileOutputStream(f)) {
            byte[] buf = new byte[8192];
            int n;
            while ((n = in.read(buf)) > 0) {
                out.write(buf, 0, n);
            }
        }
        return f;
    }

    void run() throws Exception {
        File file = copyAsset("pages.pdf");
        ParcelFileDescriptor fd =
                ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY);
        PdfRenderer renderer = new PdfRenderer(fd);
        int count = renderer.getPageCount();
        StringBuilder sizes = new StringBuilder("pages " + count);
        for (int i = 0; i < count; i++) {
            try (PdfRenderer.Page p = renderer.openPage(i)) {
                sizes.append(" ").append(p.getIndex()).append(":")
                        .append(p.getWidth()).append("x").append(p.getHeight());
            }
        }
        report(sizes.toString());

        try (PdfRenderer.Page p = renderer.openPage(0)) {
            Bitmap b = gray(200, 100);
            p.render(b, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY);
            report("display " + pixels(b, 50, 50, 150, 25, 150, 75));

            b = gray(200, 100);
            p.render(b, new Rect(100, 0, 200, 100), null,
                    PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY);
            // Without a matrix the page is stretched into the clip: the
            // red half at x 100..150, the blue quarter at 150..200.
            report("clip " + pixels(b, 50, 50, 125, 50, 175, 25, 175, 75));

            b = gray(400, 200);
            Matrix m = new Matrix();
            m.setScale(2, 2);
            p.render(b, null, m, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY);
            report("matrix " + pixels(b, 100, 100, 199, 10, 201, 10, 300, 50, 300, 150));
        }

        try (PdfRenderer.Page p = renderer.openPage(1)) {
            // 300 x 400 points to 150 x 200 pixels, 10 pixels right. The
            // green square spans x 60..110 and y 75..125 (y down).
            Bitmap b = gray(160, 200);
            Matrix m = new Matrix();
            m.setScale(0.5f, 0.5f);
            m.postTranslate(10, 0);
            p.render(b, null, m, PdfRenderer.Page.RENDER_MODE_FOR_PRINT);
            report("print " + pixels(b, 85, 100, 5, 100, 30, 100, 85, 60));
        }

        try {
            renderer.openPage(2);
            report("page 2 opened");
        } catch (IllegalArgumentException e) {
            report("page 2 IllegalArgumentException");
        }

        renderer.close();
        try {
            renderer.getPageCount();
            report("after close allowed");
        } catch (IllegalStateException e) {
            report("after close IllegalStateException");
        }

        File junk = new File(getCacheDir(), "junk.pdf");
        try (OutputStream out = new FileOutputStream(junk)) {
            out.write("this is not a PDF document".getBytes("UTF-8"));
        }
        try {
            new PdfRenderer(
                    ParcelFileDescriptor.open(junk, ParcelFileDescriptor.MODE_READ_ONLY));
            report("junk opened");
        } catch (IOException e) {
            report("junk IOException");
        }

        written();
        print("printed", false);
        print("closed", false);
        print("broken", true);
        print("missing", false);
        print("silent", false);
    }

    static final int[] COLORS = {0xffff0000, 0xff00ff00, 0xff0000ff};

    /** The left half of the page in {@code color}. */
    static void paint(Canvas c, int width, int height, int color) {
        Paint p = new Paint();
        p.setColor(color);
        c.drawRect(0, 0, width / 2f, height, p);
    }

    void written() throws Exception {
        File f = new File(getCacheDir(), "written.pdf");
        PdfDocument doc = new PdfDocument();
        for (int i = 0; i < COLORS.length; i++) {
            PdfDocument.Page page = doc.startPage(
                    new PdfDocument.PageInfo.Builder(200, 100, i + 1).create());
            paint(page.getCanvas(), 200, 100, COLORS[i]);
            doc.finishPage(page);
        }
        try (OutputStream out = new FileOutputStream(f)) {
            doc.writeTo(out);
        }
        doc.close();
        StringBuilder s = new StringBuilder("written");
        try (PdfRenderer r = new PdfRenderer(
                ParcelFileDescriptor.open(f, ParcelFileDescriptor.MODE_READ_ONLY))) {
            for (int i = 0; i < r.getPageCount(); i++) {
                try (PdfRenderer.Page p = r.openPage(i)) {
                    Bitmap b = gray(p.getWidth(), p.getHeight());
                    p.render(b, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY);
                    s.append(' ').append(p.getWidth()).append('x').append(p.getHeight())
                            .append(':').append(pixels(b, 50, 50, 150, 50));
                }
            }
        }
        report(s.toString());
    }

    /** What the document's adapter was asked, in order. */
    final StringBuffer mAsked = new StringBuffer();
    volatile boolean mFinished;

    /** Three pages, their left halves in COLORS. */
    final class Pages extends PrintDocumentAdapter {
        final String mName;
        final boolean mBroken;
        PrintedPdfDocument mDocument;

        Pages(String name, boolean broken) {
            mName = name;
            mBroken = broken;
        }

        @Override
        public void onStart() {
            mAsked.append(" start");
        }

        @Override
        public void onLayout(PrintAttributes old, PrintAttributes now,
                CancellationSignal cancel, LayoutResultCallback callback, Bundle extras) {
            PrintAttributes.MediaSize m = now.getMediaSize();
            mAsked.append(" layout ").append(m.getId()).append(' ').append(m.isPortrait())
                    .append(' ').append(now.getResolution().getHorizontalDpi())
                    .append(' ').append(now.getMinMargins().getLeftMils())
                    .append(' ').append(now.getColorMode());
            if (mBroken) {
                callback.onLayoutFailed("no layout");
                return;
            }
            mDocument = new PrintedPdfDocument(MainActivity.this, now);
            callback.onLayoutFinished(new PrintDocumentInfo.Builder("pages.pdf")
                    .setContentType(PrintDocumentInfo.CONTENT_TYPE_DOCUMENT)
                    .setPageCount(COLORS.length).build(), true);
        }

        @Override
        public void onWrite(PageRange[] pages, ParcelFileDescriptor to,
                CancellationSignal cancel, WriteResultCallback callback) {
            mAsked.append(" write");
            for (PageRange r : pages) {
                mAsked.append(' ').append(r.getStart()).append('-').append(r.getEnd());
            }
            if (mName.equals("silent")) {
                // Never answers.
                return;
            }
            for (int i = 0; i < COLORS.length; i++) {
                for (PageRange r : pages) {
                    if (i >= r.getStart() && i <= r.getEnd()) {
                        // The margins are the printer's: the page's own
                        // canvas covers the whole paper.
                        PdfDocument.Page p = mDocument.startPage(
                                new PdfDocument.PageInfo.Builder(
                                        mDocument.getPageWidth(), mDocument.getPageHeight(), i)
                                        .create());
                        paint(p.getCanvas(), mDocument.getPageWidth(),
                                mDocument.getPageHeight(), COLORS[i]);
                        mDocument.finishPage(p);
                    }
                }
            }
            // Not on the main thread, as apps do.
            new Thread(() -> {
                try (OutputStream out = new FileOutputStream(to.getFileDescriptor())) {
                    mDocument.writeTo(out);
                } catch (IOException e) {
                    callback.onWriteFailed(e.toString());
                    return;
                }
                callback.onWriteFinished(mName.equals("missing")
                        ? new PageRange[] {new PageRange(0, 0)} : pages);
            }).start();
        }

        @Override
        public void onFinish() {
            mAsked.append(" finish");
            mFinished = true;
        }
    }

    @Override
    protected void onPause() {
        super.onPause();
        mAsked.append(" paused");
    }

    @Override
    protected void onResume() {
        super.onResume();
        mAsked.append(" resumed");
    }

    void print(String name, boolean broken) throws Exception {
        mAsked.setLength(0);
        mFinished = false;
        PrintManager print = getSystemService(PrintManager.class);
        PrintJob[] job = new PrintJob[1];
        runOnUiThread(() -> {
            PrintJob j = print.print(name, new Pages(name, broken), new PrintAttributes.Builder()
                    .setMediaSize(PrintAttributes.MediaSize.ISO_A4.asLandscape()).build());
            synchronized (job) {
                job[0] = j;
                job.notifyAll();
            }
        });
        synchronized (job) {
            while (job[0] == null) {
                job.wait();
            }
        }
        long end = System.currentTimeMillis() + 60_000;
        PrintJob j = job[0];
        boolean ends = !name.equals("silent");
        while (ends && (!(j.isCompleted() || j.isCancelled() || j.isFailed()) || !mFinished)
                || !mAsked.toString().contains("resumed")) {
            if (System.currentTimeMillis() > end) {
                report("failed: " + name + " stays " + j.getInfo() + mAsked);
                return;
            }
            Thread.sleep(20);
        }
        report(name + " completed=" + j.isCompleted() + " canceled=" + j.isCancelled()
                + " failed=" + j.isFailed() + " jobs=" + print.getPrintJobs().size());
        // The activity's own events are apart: they come from another process.
        String asked = mAsked.toString();
        report(name + " asked" + asked.replace(" paused", "").replace(" resumed", ""));
        report(name + " activity" + (asked.contains(" paused") ? " paused" : "")
                + (asked.contains(" resumed") ? " resumed" : ""));
    }
}
