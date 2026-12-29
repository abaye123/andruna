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
            refused: Box::new(|_, _| {}),
            free: |_| Ok(u64::MAX),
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
    s.trim(&mut s.state());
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

/// A share whose limits are bytes, and what the user was told.
fn limited(name: &str) -> (Share, PathBuf, Arc<Mutex<Vec<Refused>>>) {
    let (mut s, _, dir) = share(name, Ok(Outcome::Shared("Mail".into())));
    let told = Arc::new(Mutex::new(Vec::new()));
    let tell = told.clone();
    s.hooks.refused = Box::new(move |_, why| tell.lock().unwrap().push(why));
    s.limits = Limits {
        share: 100,
        all: 250,
        free: 1000,
    };
    (s, dir, told)
}

/// Writes one file of `n` bytes as the system server does: as much as it
/// may, and what does not fit ends the share.
fn send(s: &Share, c: &Caller, id: u32, n: usize) -> bool {
    let Ok((mut f, most)) = s.write(c, id, "a.bin", "") else {
        s.abandon(c, id);
        return false;
    };
    f.write_all(&vec![1; n.min(most as usize)]).unwrap();
    if n as u64 > most {
        s.abandon(c, id);
    }
    n as u64 <= most
}

fn bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return size(dir);
    };
    entries.map(|e| bytes(&e.unwrap().path())).sum()
}

#[test]
fn a_share_has_a_size_and_the_user_is_told_when_it_is_more() {
    let (s, dir, told) = limited("too-large");
    let c = caller("org.example.notes");
    // All of it in one, or in several files.
    assert!(send(&s, &c, 1, 100));
    assert_eq!(s.abandon(&c, 9), Reply::Done);
    assert!(!send(&s, &c, 2, 101));
    assert!(send(&s, &c, 3, 60) && send(&s, &c, 3, 40));
    assert_eq!(*told.lock().unwrap(), [Refused::TooLarge]);
    // Full: not even an empty one more, and told once.
    assert!(!send(&s, &c, 3, 0));
    assert_eq!(*told.lock().unwrap(), [Refused::TooLarge; 2]);
    // Nothing is shared in part.
    assert_eq!(code(&s.show(&c, 3, "", "")), ErrorCode::Invalid);
    assert_eq!(bytes(&dir), 100);
    // One that ends for another reason is no matter for the user.
    assert!(send(&s, &c, 4, 10));
    s.abandon(&c, 4);
    assert_eq!(told.lock().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shares_together_have_a_size_and_the_oldest_make_room() {
    let (s, dir, told) = limited("together");
    let c = caller("org.example.notes");
    for id in 1..=6 {
        assert!(send(&s, &c, id, 90), "{id}");
        assert!(matches!(s.show(&c, id, "", ""), Reply::ShareResult { .. }));
        assert!(bytes(&dir) <= 250);
        // The newest is there for its target.
        assert_eq!(bytes(&dir.join(&c.package).join(format!("{id:08x}"))), 90);
    }
    assert_eq!(bytes(&dir), 180);
    // A small one takes no large one's place, nor one that does not come to
    // be.
    assert!(send(&s, &c, 7, 1));
    s.show(&c, 7, "", "");
    assert!(send(&s, &c, 8, 90));
    s.abandon(&c, 8);
    assert_eq!(bytes(&dir), 181);
    // Those still written keep what they may have; the last one gets the
    // rest.
    let others: Vec<_> = (0..3)
        .map(|n| caller(&format!("org.example.o{n}")))
        .collect();
    let most = |c: &Caller| s.write(c, 1, "a.bin", "").map(|(_, most)| most).ok();
    assert_eq!(
        others.iter().map(most).collect::<Vec<_>>(),
        [Some(100), Some(100), Some(50)]
    );
    assert_eq!(most(&c), None);
    assert_eq!(*told.lock().unwrap(), [Refused::TooLarge]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a target reads stays whole, counts, and goes when it is closed.
#[test]
fn files_in_use_stay_and_count() {
    let (s, dir, told) = limited("in-use");
    let c = caller("org.example.notes");
    let of = |id: u32| dir.join(&c.package).join(format!("{id:08x}"));
    let reads = |id: u32| {
        // With and without the right to delete it beside.
        let mut o = OpenOptions::new();
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, if id == 1 { 1 } else { 7 });
        o.read(true).open(of(id).join("a.bin")).unwrap()
    };
    // The file before the one in use stays too.
    assert!(send(&s, &c, 1, 50) && send(&s, &c, 1, 40));
    s.show(&c, 1, "", "");
    let first = reads(1);
    assert!(send(&s, &c, 2, 90));
    s.show(&c, 2, "", "");
    let second = reads(2);
    assert!(send(&s, &c, 3, 90));
    s.show(&c, 3, "", "");
    // More than all may have: both were to go, and the newest stays.
    assert_eq!([bytes(&of(1)), bytes(&of(2)), bytes(&of(3))], [90; 3]);
    // They have their room, so the next may have the rest.
    let (f, most) = s.write(&c, 4, "a.bin", "").unwrap();
    assert_eq!(most, 250 - 180);
    // One that did not happen, and cannot be deleted yet, goes later too.
    drop(f);
    let mut o = OpenOptions::new();
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 1);
    let scanner = o.read(true).open(of(4).join("a.bin")).unwrap();
    s.abandon(&c, 4);
    assert!(of(4).exists());
    drop((first, second, scanner));
    assert!(send(&s, &c, 5, 100));
    assert_eq!(bytes(&dir), 190);
    assert!(!of(1).exists() && !of(2).exists() && !of(4).exists());
    assert!(told.lock().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Notes the bytes that count while the sheet is open.
struct Counting(
    Arc<Mutex<Option<std::sync::Weak<Share>>>>,
    Arc<Mutex<Vec<u64>>>,
);

impl Sheet for Counting {
    fn show(&self, _: isize, _: &Content) -> Result<Outcome, String> {
        let share = self.0.lock().unwrap().as_ref().unwrap().upgrade().unwrap();
        self.1.lock().unwrap().push(share.state().showing);
        Ok(Outcome::Closed)
    }
}

#[test]
fn files_in_an_open_sheet_count() {
    let (s, dir, _) = limited("showing");
    let (me, seen) = (Arc::default(), Arc::default());
    s.set_sheet(Box::new(Counting(Arc::clone(&me), Arc::clone(&seen))));
    let s = Arc::new(s);
    *me.lock().unwrap() = Some(Arc::downgrade(&s));
    let c = caller("org.example.notes");
    assert!(send(&s, &c, 1, 90));
    s.show(&c, 1, "", "");
    assert_eq!(*seen.lock().unwrap(), [90]);
    assert_eq!((s.state().showing, bytes(&dir)), (0, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_share_leaves_room_on_the_drive() {
    let (mut s, dir, told) = limited("free");
    let c = caller("org.example.notes");
    assert!(send(&s, &c, 1, 90));
    s.show(&c, 1, "", "");
    s.hooks.free = |_| Ok(1030);
    assert!(send(&s, &c, 2, 30));
    assert!(!send(&s, &c, 3, 31));
    assert_eq!(*told.lock().unwrap(), [Refused::NoRoom]);
    assert_eq!(
        bytes(&dir),
        120,
        "what a target has stays while there is room"
    );
    // None left: the old ones go, and nothing is written.
    s.abandon(&c, 2);
    s.hooks.free = |_| Ok(1000);
    assert!(!send(&s, &c, 4, 1));
    assert_eq!(told.lock().unwrap().len(), 3);
    assert_eq!(bytes(&dir), 0);
    // Not known is not enough.
    s.hooks.free = |_| Err(std::io::Error::other("the drive is gone"));
    assert!(s.write(&c, 5, "a.bin", "").is_err());
    let _ = std::fs::remove_dir_all(&dir);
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
