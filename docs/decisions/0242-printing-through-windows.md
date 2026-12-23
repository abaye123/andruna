# 0242 - Printing through Windows' print dialog

**Status:** accepted, 2026-12-23 (the maintainer approved printing with
Windows' own print dialog on 2026-12-22).

## Context

Apps print by giving `PrintManager.print` an adapter of their document.
Android's print spooler shows a preview, has the adapter lay the document
out as a PDF for the paper chosen and hands that to a print service. Andruna
has neither (ADR 0139), so printing did nothing, and `PdfDocument`, which
apps make those PDFs with, had no native code. Most apps print a WebView's
page, whose adapter was missing too.

An app's PDF is untrusted, and parsers of untrusted input outside the app
are Rust with fuzzing ([security](../spec/04-security.md)). pdfium is not.

## Decision

- **Windows' print dialog comes first,** over the app's window, whose
  activity pauses: printer, paper, copies and pages. The size, the
  orientation and the color the app asked for are its defaults. Closing it
  cancels the job.
- **The app's own process renders.** The system server sends the adapter
  the paper; `android.print.AndrunaPrinting`, a class added to the
  framework (patches/frameworks/base/0014), has the document laid out and
  written to a file of the app's, opens it with `PdfRenderer` and writes
  each page chosen as pixels into a file sysd gives. No process outside
  the app's container reads the PDF.
- **sysd prints pixels.** It checks that a page has exactly the size
  agreed on and draws it with GDI (broker calls `PrintOpen`, `PrintPage`,
  `PrintDraw`, `PrintEnd`). A page has the printer's resolution, but at
  most 300 dots per inch and 40 million pixels.
- **A WebView's page** is laid out for the paper by WebView2, which writes
  the PDF for `createPrintDocumentAdapter`.
- **`PdfDocument`** is part of libhwui.so now, beside `PdfRenderer`.
- **`android.software.print` is declared.** There are still no print
  services: an app that brings one cannot add a printer, and Windows'
  printers are not listed to apps.
- **An app that does not answer** has its activity back 20 seconds after the
  dialog; it may still write the document. An app may have 4 jobs open; one
  that does nothing for 15 minutes ends, and the app's adapter is told to
  stop. No thread that serves other apps waits for a printer: each job
  prints on its own.
- **All pages or none.** When the app writes fewer pages than were chosen,
  or a page does not get to the printer, the job fails and the user is told.
  The app never learns the user's printers, only the paper chosen.

## Consequences

- There is no preview. Pages are pictures: text in a file from "Microsoft
  Print to PDF" cannot be selected or searched.
- A page of another size than the paper is scaled to fit and centered.
- The app must live until its pages are rendered; when it ends before, the
  job is canceled at the printer.
- A PDF that crashes pdfium crashes the app that wrote it, nothing else.
