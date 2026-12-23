use std::io::Write;
use std::sync::Arc;

use windows::ApplicationModel::DataTransfer::{DataPackage, StandardDataFormats};
use windows::Storage::FileIO;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::HSTRING;

use super::*;

/// Notes what it was asked to show and answers as told.
struct Recorded {
    shown: Arc<Mutex<Vec<(isize, Content)>>>,
    answer: Result<Outcome, String>,
}

impl Sheet for Recorded {
    fn show(&self, hwnd: isize, content: &Content) -> Result<Outcome, String> {
        for f in &content.files {
            assert!(f.is_file(), "{} is there for the target", f.display());
        }
        self.shown.lock().unwrap().push((hwnd, content.clone()));
        self.answer.clone()
    }
}

type Shown = Arc<Mutex<Vec<(isize, Content)>>>;

fn share(name: &str, answer: Result<Outcome, String>) -> (Share, Shown, PathBuf) {
    let dir = std::env::temp_dir().join(format!("andruna-share-{}-{name}", std::process::id()));
    let shown = Shown::default();
    let s = Share::new(
        dir.clone(),
        Box::new(Recorded {
            shown: shown.clone(),
            answer,
        }),
        Hooks {
            window_of: Box::new(|p| (p == "org.example.notes").then_some(7)),
            label_of: Box::new(|_| "Notes".into()),
        },
    );
    (s, shown, dir)
}

fn caller(package: &str) -> Caller {
    Caller {
        uid: 10_001,
        package: package.into(),
        pid: 0,
    }
}

fn put(s: &Share, c: &Caller, id: u32, name: &str, mime: &str, data: &[u8]) {
    let (mut f, _) = s.write(c, id, name, mime).expect("a file to write");
    f.write_all(data).unwrap();
}

fn code(r: &Reply) -> ErrorCode {
    match r {
        Reply::Error { code, .. } => *code,
        r => panic!("not an error: {r:?}"),
    }
}

#[test]
fn files_and_text_reach_the_sheet_and_stay_for_the_target() {
    let (s, shown, dir) = share("given", Ok(Outcome::Shared("Mail".into())));
    let c = caller("org.example.notes");
    put(&s, &c, 5, "..\\a/b?.png", "image/png", b"one");
    put(&s, &c, 5, "note", "text/plain", b"two");
    put(&s, &c, 5, "note", "text/plain", b"three");
    assert_eq!(
        s.show(&c, 5, "", "\n a word \nmore"),
        Reply::ShareResult {
            shared: true,
            target: "Mail".into()
        }
    );
    let (hwnd, got) = shown.lock().unwrap().remove(0);
    assert_eq!(hwnd, 7);
    assert_eq!(got.title, "a word");
    assert_eq!(got.text, "\n a word \nmore");
    assert_eq!(got.source, "Notes");
    let names: Vec<_> = got
        .files
        .iter()
        .map(|f| f.file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(names, ["_a_b_.png", "note.txt", "note-1.txt"]);
    for (f, data) in got.files.iter().zip([&b"one"[..], b"two", b"three"]) {
        assert!(f.starts_with(&dir));
        assert_eq!(std::fs::read(f).unwrap(), data);
    }
    // Shared once: the number means nothing any more.
    assert_eq!(code(&s.show(&c, 5, "", "")), ErrorCode::Invalid);
    s.sweep();
    assert!(got.files[0].is_file(), "the target may still read it");
    // sysd starts again.
    drop(share("given", Ok(Outcome::Closed)));
    assert!(!got.files[0].exists());
}

#[test]
fn nothing_stays_of_a_share_that_did_not_happen() {
    let c = caller("org.example.notes");
    for (name, answer) in [
        ("closed", Ok(Outcome::Closed)),
        ("failed", Err("no sheet".to_string())),
    ] {
        let (s, _, dir) = share(name, answer.clone());
        put(&s, &c, 1, "a.txt", "text/plain", b"x");
        let r = s.show(&c, 1, "subject", "");
        match answer {
            Ok(_) => assert_eq!(
                r,
                Reply::ShareResult {
                    shared: false,
                    target: String::new()
                }
            ),
            Err(_) => assert_eq!(code(&r), ErrorCode::Io),
        }
        assert!(!dir.join("org.example.notes").join("00000001").exists());
    }
    let (s, shown, dir) = share("abandoned", Ok(Outcome::Closed));
    put(&s, &c, 2, "a.txt", "text/plain", b"x");
    // Another app has no say in it.
    s.abandon(&caller("org.example.other"), 2);
    assert!(dir.join(r"org.example.notes\00000002\a.txt").is_file());
    assert_eq!(s.abandon(&c, 2), Reply::Done);
    assert!(!dir.join(r"org.example.notes\00000002").exists());
    // An app without a window.
    let other = caller("org.example.other");
    put(&s, &other, 3, "a.txt", "text/plain", b"x");
    assert_eq!(code(&s.show(&other, 3, "", "t")), ErrorCode::NoDialogHost);
    assert!(!dir.join(r"org.example.other\00000003").exists());
    assert!(shown.lock().unwrap().is_empty());
}

#[test]
fn a_title_is_always_found() {
    let f = [PathBuf::from(r"C:\x\holiday.png")];
    assert_eq!(title(" subject ", "text", &f, "Notes"), "subject");
    assert_eq!(title("", "", &f, "Notes"), "holiday.png");
    assert_eq!(title("", " \n", &[], "Notes"), "Notes");
    assert_eq!(
        title("", &"\u{5d0}".repeat(200), &[], "").chars().count(),
        80
    );
    assert_eq!(file_name("", "image/png"), "file.png");
    assert_eq!(file_name("con", ""), "downloadfilecon");
}

fn apartment() {
    // SAFETY: joins this test's thread to the multithreaded apartment; one
    // that joined already is fine.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
}

/// What Windows' own object gives a target, as the sheet's
/// `DataRequested` fills it.
#[test]
fn windows_reads_back_what_is_shared() {
    apartment();
    let dir = std::env::temp_dir().join(format!("andruna-share-{}-package", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("\u{5d0} note.txt");
    std::fs::write(&file, "from the file").unwrap();
    let content = Content {
        title: "a title".into(),
        text: "a shared word \u{5d0}".into(),
        source: "Notes".into(),
        files: vec![file],
    };
    let data = DataPackage::new().unwrap();
    let files = win::storage_files(&content.files).unwrap();
    win::fill(&data, &content, &files).unwrap();
    let view = data.GetView().unwrap();
    assert_eq!(view.Properties().unwrap().Title().unwrap(), "a title");
    assert!(
        view.Contains(&StandardDataFormats::Text().unwrap())
            .unwrap()
    );
    assert_eq!(
        view.GetTextAsync().unwrap().join().unwrap(),
        HSTRING::from(&content.text)
    );
    let got = view.GetStorageItemsAsync().unwrap().join().unwrap();
    assert_eq!(got.Size().unwrap(), 1);
    let item = got.GetAt(0).unwrap();
    assert_eq!(item.Name().unwrap(), "\u{5d0} note.txt");
    let file: windows::Storage::IStorageFile = windows::core::Interface::cast(&item).unwrap();
    assert_eq!(
        FileIO::ReadTextAsync(&file).unwrap().join().unwrap(),
        "from the file"
    );
    let _ = std::fs::remove_dir_all(&dir);

    // Text alone has no files.
    let data = DataPackage::new().unwrap();
    let text = Content {
        files: Vec::new(),
        ..content
    };
    win::fill(&data, &text, &[]).unwrap();
    let files = StandardDataFormats::StorageItems().unwrap();
    assert!(!data.GetView().unwrap().Contains(&files).unwrap());
}

/// Windows gives a share manager for sysd's stand-in window. Nothing is
/// shown: only `ShowShareUIForWindow` opens the sheet.
#[test]
fn windows_has_a_share_manager_for_the_stand_in_window() {
    std::thread::spawn(|| {
        // SAFETY: this thread's own apartment, until it ends.
        unsafe {
            RoInitialize(windows::Win32::System::WinRT::RO_INIT_SINGLETHREADED).unwrap();
        }
        // SAFETY: no parameters; the desktop's own window.
        let app = unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() };
        let stand = win::Stand::over(app).unwrap();
        win::manager(stand.0).expect("a manager for a window of this process");
        // A window that is not there has none, with an error and no crash.
        assert!(win::manager(HWND(0x7fff_fff0 as *mut _)).is_err());
        eprintln!(
            "manager for another process's window: {:?}",
            win::manager(app).map(|_| ())
        );
    })
    .join()
    .unwrap();
}
