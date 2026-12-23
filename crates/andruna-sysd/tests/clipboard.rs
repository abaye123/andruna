//! The clipboard service on the real Windows clipboard, checked from a
//! separate Windows process (PowerShell and Windows Forms, as any Windows
//! program sees it). One test: the clipboard is global, so its steps run
//! in order; the user's text is put back at the end.

use std::io::Read;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::broker::{Caller, Clip, ClipImage, ClipItem};
use andruna_sysd::clipboard::Clipboard;

const FOCUSED: &str = "com.example.focused";

fn caller(p: &str) -> Caller {
    Caller {
        uid: 10_077,
        package: p.into(),
        pid: 0,
    }
}

/// Runs PowerShell (STA, as Windows Forms' clipboard needs) and returns
/// its standard output as UTF-8.
fn ps(script: &str) -> String {
    let full = format!(
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; {script}"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &full])
        .output()
        .expect("powershell");
    assert!(
        out.status.success(),
        "powershell failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end_matches(['\r', '\n'])
        .to_string()
}

/// Raw clipboard access for the checks (Windows Forms reads and writes
/// `HTML Format` in the ANSI code page, not UTF-8 as browsers do).
const RAW: &str = r#"Add-Type @'
using System; using System.Runtime.InteropServices;
public static class RawClip {
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern uint RegisterClipboardFormatW(string n);
  [DllImport("user32.dll")] static extern bool OpenClipboard(IntPtr h);
  [DllImport("user32.dll")] static extern bool CloseClipboard();
  [DllImport("user32.dll")] static extern IntPtr GetClipboardData(uint f);
  [DllImport("kernel32.dll")] static extern IntPtr GlobalLock(IntPtr h);
  [DllImport("kernel32.dll")] static extern bool GlobalUnlock(IntPtr h);
  [DllImport("kernel32.dll")] static extern UIntPtr GlobalSize(IntPtr h);
  [DllImport("user32.dll")] static extern bool EmptyClipboard();
  [DllImport("user32.dll")] static extern IntPtr SetClipboardData(uint f, IntPtr h);
  [DllImport("kernel32.dll")] static extern IntPtr GlobalAlloc(uint flags, UIntPtr n);
  static void Set(uint f, byte[] b) {
    IntPtr h = GlobalAlloc(2, (UIntPtr)b.Length); IntPtr p = GlobalLock(h);
    Marshal.Copy(b, 0, p, b.Length); GlobalUnlock(h); SetClipboardData(f, h);
  }
  public static string Put(string text, string html) {
    if (!OpenClipboard(IntPtr.Zero)) return "cannot open";
    try {
      EmptyClipboard();
      Set(13, System.Text.Encoding.Unicode.GetBytes(text + "\0"));
      Set(RegisterClipboardFormatW("HTML Format"), System.Text.Encoding.UTF8.GetBytes(html + "\0"));
      return "ok";
    } finally { CloseClipboard(); }
  }
  public static string Html() {
    if (!OpenClipboard(IntPtr.Zero)) return "cannot open";
    try {
      IntPtr h = GetClipboardData(RegisterClipboardFormatW("HTML Format"));
      if (h == IntPtr.Zero) return "none";
      int n = (int)GlobalSize(h); IntPtr p = GlobalLock(h);
      byte[] b = new byte[n]; Marshal.Copy(p, b, 0, n); GlobalUnlock(h);
      int end = Array.IndexOf(b, (byte)0); if (end < 0) end = n;
      return System.Text.Encoding.UTF8.GetString(b, 0, end);
    } finally { CloseClipboard(); }
  }
}
'@
"#;

/// A 2 x 1 BMP file: a red and a blue pixel.
fn bmp() -> Vec<u8> {
    let mut v = Vec::new();
    let pixels: [u8; 8] = [0, 0, 255, 255, 0, 0, 0, 0]; // BGR + pad: red, blue
    v.extend_from_slice(b"BM");
    v.extend_from_slice(&(14u32 + 40 + 8).to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&54u32.to_le_bytes());
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&2i32.to_le_bytes());
    v.extend_from_slice(&1i32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&24u16.to_le_bytes());
    v.extend_from_slice(&[0u8; 24]);
    v.extend_from_slice(&pixels[..6]);
    v.extend_from_slice(&[0, 0]);
    v
}

/// Whether a test may replace the text the user copied: on GitHub, or when
/// asked for with `ANDRUNA_TEST_CLIPBOARD=1`. Putting it back afterwards is
/// not enough: a test that fails loses it, and so do images and long texts.
fn may_use_the_clipboard() -> bool {
    let may = std::env::var_os("GITHUB_ACTIONS").is_some()
        || std::env::var_os("ANDRUNA_TEST_CLIPBOARD").is_some_and(|v| v == "1");
    if !may {
        eprintln!("skipped: replaces the user's clipboard (ANDRUNA_TEST_CLIPBOARD=1 runs it)");
    }
    may
}

#[test]
fn the_windows_clipboard_round_trips() {
    if !may_use_the_clipboard() {
        return;
    }
    // Windows refuses the clipboard to every program while the session
    // is locked or disconnected.
    if ps("try { [void][Windows.Forms.Clipboard]::ContainsText(); 'ok' } catch { 'refused' }")
        != "ok"
    {
        assert!(
            std::env::var_os("ANDRUNA_REQUIRE_CLIPBOARD").is_none(),
            "the Windows clipboard is not available"
        );
        eprintln!("skipped: the Windows clipboard is not available (session locked?)");
        return;
    }
    let saved = ps("Get-Clipboard -Raw");
    let images = std::env::temp_dir().join(format!("andruna-clip-{}", std::process::id()));
    let c = Arc::new(Clipboard::windows(images));
    c.set_focus(Box::new(|p| p == FOCUSED));
    let told: Arc<Mutex<Vec<Vec<Caller>>>> = Arc::default();
    let t2 = told.clone();
    c.set_notice_sink(Box::new(move |v| t2.lock().unwrap().push(v)));
    c.watch(&caller(FOCUSED), true).unwrap();
    c.watch(&caller("com.example.background"), true).unwrap();

    // 1. An app copies Hebrew text with HTML: Windows programs paste it.
    let hebrew = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd} - Hello (RTL \u{202b}\u{5d0}\u{202c})";
    let html =
        "<p dir=\"rtl\">\u{5e9}\u{5dc}\u{5d5}\u{5dd} <b>\u{5e2}\u{5d5}\u{5dc}\u{5dd}</b></p>";
    c.set(
        &caller("com.example.background"),
        Clip {
            label: "note".into(),
            mime_types: vec!["text/plain".into(), "text/html".into()],
            items: vec![ClipItem {
                text: Some(hebrew.into()),
                html: Some(html.into()),
                ..ClipItem::default()
            }],
            ..Clip::default()
        },
    )
    .unwrap();
    assert_eq!(ps("Get-Clipboard -Raw"), hebrew);
    // The raw `HTML Format` bytes as UTF-8 (Windows Forms would decode
    // them in the ANSI code page).
    let got_html = ps(&format!("{RAW}[RawClip]::Html()"));
    assert!(got_html.contains(html), "{got_html}");
    assert!(got_html.contains("StartFragment:"), "{got_html}");
    // Not sensitive: clipboard history may keep it.
    let formats = ps("[Windows.Forms.Clipboard]::GetDataObject().GetFormats() -join ','");
    assert!(
        !formats.contains("CanIncludeInClipboardHistory"),
        "{formats}"
    );
    // The focused app reads the clip as set; another app reads nothing.
    let back = c.get(&caller(FOCUSED)).unwrap().unwrap();
    assert_eq!(back.label, "note");
    assert_eq!(back.source, "com.example.background");
    assert_eq!(back.items[0].text.as_deref(), Some(hebrew));
    assert_eq!(c.get(&caller("com.example.background")).unwrap(), None);
    assert_eq!(told.lock().unwrap().last().unwrap(), &vec![caller(FOCUSED)]);

    // 2. A Windows program copies Hebrew text: the focused app reads it,
    // and its listener is told.
    let before = told.lock().unwrap().len();
    let from_windows = "\u{5d8}\u{5e7}\u{5e1}\u{5d8} \u{5de}-Windows";
    ps(&format!("Set-Clipboard -Value '{from_windows}'"));
    let clip = c.get(&caller(FOCUSED)).unwrap().unwrap();
    assert_eq!(clip.items[0].text.as_deref(), Some(from_windows));
    assert_eq!(clip.source, "");
    assert_eq!(clip.mime_types, ["text/plain"]);
    let t = Instant::now();
    while told.lock().unwrap().len() == before && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(told.lock().unwrap().len() > before, "no change notice");

    // 3. HTML from a Windows program, as a browser writes it (UTF-8, no
    // offsets for the HTML, a source URL).
    assert_eq!(
        ps(&format!(
            "{RAW}[RawClip]::Put('plain \u{5d0}', \"Version:0.9`r`nStartHTML:-1`r`nEndHTML:-1`r`nStartFragment:-1`r`nEndFragment:-1`r`nSourceURL:https://example.org/`r`n<html><body><!--StartFragment--><i>\u{5d0}</i><!--EndFragment--></body></html>\")"
        )),
        "ok"
    );

    let clip = c.get(&caller(FOCUSED)).unwrap().unwrap();
    assert_eq!(clip.items[0].text.as_deref(), Some("plain \u{5d0}"));
    assert_eq!(clip.items[0].html.as_deref(), Some("<i>\u{5d0}</i>"));
    assert_eq!(clip.mime_types, ["text/plain", "text/html"]);

    // 4. A Windows program copies an image (a bitmap, CF_DIB): the
    // focused app gets an image URI that opens as PNG.
    ps(
        "$b = New-Object Drawing.Bitmap 3, 2; $b.SetPixel(0, 0, [Drawing.Color]::FromArgb(255, 10, 200, 30)); [Windows.Forms.Clipboard]::SetImage($b)",
    );
    let clip = c.get(&caller(FOCUSED)).unwrap().unwrap();
    let item = clip
        .items
        .iter()
        .find(|i| i.uri.is_some())
        .expect("an image item");
    assert!(
        clip.mime_types.contains(&"image/png".to_string()),
        "{clip:?}"
    );
    let (mut f, n) = c
        .open_image(&caller(FOCUSED), item.uri.as_ref().unwrap())
        .unwrap();
    let mut png = Vec::new();
    f.read_to_end(&mut png).unwrap();
    assert_eq!(png.len() as u64, n);
    assert_eq!(&png[1..4], b"PNG");
    // Width and height from the IHDR chunk.
    assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 3);
    assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 2);

    // 5. An app copies an image (BMP bytes the system server read): a
    // Windows program pastes a bitmap with its pixels.
    c.set(
        &caller(FOCUSED),
        Clip {
            sensitive: true,
            mime_types: vec!["image/bmp".into()],
            items: vec![ClipItem {
                uri: Some("content://com.example.focused.files/a.bmp".into()),
                image: Some(ClipImage {
                    mime_type: "image/bmp".into(),
                    bytes: bmp(),
                }),
                ..ClipItem::default()
            }],
            ..Clip::default()
        },
    )
    .unwrap();
    let seen = ps(
        "$i = [Windows.Forms.Clipboard]::GetImage(); $p = $i.GetPixel(0, 0); $q = $i.GetPixel(1, 0); \"$($i.Width)x$($i.Height) $($p.R),$($p.G),$($p.B) $($q.R),$($q.G),$($q.B)\"",
    );
    assert_eq!(seen, "2x1 255,0,0 0,0,255");
    // Sensitive: kept out of Windows clipboard history and cloud clipboard.
    let formats = ps("[Windows.Forms.Clipboard]::GetDataObject().GetFormats() -join ','");
    assert!(
        formats.contains("CanIncludeInClipboardHistory"),
        "{formats}"
    );
    assert!(formats.contains("CanUploadToCloudClipboard"), "{formats}");
    assert!(formats.contains("PNG"), "{formats}");
    // The URI goes along as text.
    assert_eq!(
        ps("Get-Clipboard -Raw"),
        "content://com.example.focused.files/a.bmp"
    );

    // 6. Clearing empties the clipboard.
    c.clear(&caller(FOCUSED)).unwrap();
    assert_eq!(c.get(&caller(FOCUSED)).unwrap(), None);
    assert_eq!(c.has(&caller(FOCUSED)).unwrap(), (false, false));

    if !saved.is_empty() {
        ps(&format!(
            "Set-Clipboard -Value '{}'",
            saved.replace('\'', "''")
        ));
    }
}
