//! For the camera tests with an image in place of a camera (ADR 0175): a
//! test image made here, the test hook that answers the camera source
//! question and the file picker as the user would, and the check that a
//! picture shows the image.

use std::path::{Path, PathBuf};

use andruna_ipc::{DialogBody, choice};
use andruna_media::camera_image::{Image, decode, fit, orient};
use andruna_sysd::Supervisor;
use andruna_sysd::dialogs::Claimed;

/// 800 by 600: the left half orange, the right half light blue, a white
/// band across the middle. Written as a BMP in `dir`, which must be
/// outside the Andruna data folder (sysd refuses files inside it).
pub fn test_image(dir: &Path) -> (PathBuf, Image) {
    let (w, h) = (800u32, 600u32);
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let px = if (280..320).contains(&y) {
                [255, 255, 255, 255]
            } else if x < w / 2 {
                [20, 140, 250, 255]
            } else {
                [240, 200, 120, 255]
            };
            bgra.extend_from_slice(&px);
        }
    }
    let row = w * 3;
    let mut file = b"BM".to_vec();
    for v in [54 + row * h, 0, 54, 40, w, h] {
        file.extend_from_slice(&v.to_le_bytes());
    }
    file.extend_from_slice(&[1, 0, 24, 0]);
    for v in [0u32, row * h, 2835, 2835, 0, 0] {
        file.extend_from_slice(&v.to_le_bytes());
    }
    for y in (0..h).rev() {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            file.extend_from_slice(&bgra[i..i + 3]);
        }
    }
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("andruna-camera-test-image.bmp");
    std::fs::write(&path, file).unwrap();
    (
        path,
        Image {
            width: w,
            height: h,
            bgra,
        },
    )
}

/// What the user answers when asked for a camera's source.
#[derive(Clone, Copy)]
pub enum Source<'a> {
    /// "Choose an image", then this file in the picker.
    Image(&'a Path),
    /// "Use the camera".
    Camera,
    /// "Cancel", also in the picker.
    Cancel,
}

/// The dialogs of the image in place of a camera an app's run showed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub questions: u32,
    pub pickers: u32,
}

/// Answers a dialog of the image in place of a camera as the user would,
/// and counts it. False for any other dialog (left unanswered).
pub fn answer(
    sup: &Supervisor,
    me: u32,
    c: &Claimed,
    source: Source<'_>,
    asked: &mut Asked,
) -> bool {
    let dialogs = sup.dialogs();
    match &c.body {
        DialogBody::CameraSource(_) => {
            asked.questions += 1;
            dialogs.shown(me, c.id).unwrap();
            let choice = match source {
                Source::Image(_) => choice::CAMERA_CHOOSE_IMAGE,
                Source::Camera => choice::CAMERA_USE,
                Source::Cancel => choice::DISMISSED,
            };
            dialogs.finish(me, c.id, choice).unwrap();
            true
        }
        DialogBody::FilePicker(p) => {
            asked.pickers += 1;
            assert!(p.mime_types.iter().any(|m| m == "image/*"), "{p:?}");
            dialogs.shown(me, c.id).unwrap();
            match source {
                Source::Image(image) => dialogs
                    .finish_picked(me, c.id, vec![image.display().to_string()])
                    .unwrap(),
                _ => dialogs.finish(me, c.id, choice::DISMISSED).unwrap(),
            };
            true
        }
        // The whole image, as it opens.
        DialogBody::FrameImage(f) => {
            assert!(Path::new(&f.path).is_file(), "{f:?}");
            dialogs.shown(me, c.id).unwrap();
            dialogs
                .finish_picked(me, c.id, vec!["0 0 0 65536 65536".into()])
                .unwrap();
            true
        }
        _ => false,
    }
}

/// Checks that a picture (JPEG bytes) shows `image`: the image fills the
/// part of it [`fit`] gives (its colors at the quarter points), black
/// around it, turned as the EXIF orientation `turned` says.
pub fn assert_picture_shows(jpeg: &[u8], image: &Image, turned: u16) {
    let image = &orient(image, turned);
    let pic = decode(jpeg).expect("the picture is a JPEG");
    let (x0, y0, w, h) = fit(image.width, image.height, pic.width, pic.height);
    let near = |a: [u8; 4], b: [u8; 4]| (0..3).all(|i| (a[i] as i32 - b[i] as i32).abs() <= 28);
    for (fx, fy) in [(1, 1), (3, 1), (1, 3), (3, 3)] {
        let (px, py) = (x0 + w * fx / 4, y0 + h * fy / 4);
        let (ix, iy) = (image.width * fx / 4, image.height * fy / 4);
        assert!(
            near(pic.pixel(px, py), image.pixel(ix, iy)),
            "picture {}x{} at ({px}, {py}): {:?}, the image at ({ix}, {iy}): {:?}",
            pic.width,
            pic.height,
            pic.pixel(px, py),
            image.pixel(ix, iy)
        );
    }
    let black = [0, 0, 0, 255];
    if x0 > 4 {
        assert!(near(pic.pixel(1, pic.height / 2), black), "black band");
    }
    if y0 > 4 {
        assert!(near(pic.pixel(pic.width / 2, 1), black), "black band");
    }
}

/// The newest file in `dir` of `len` bytes.
pub fn newest_file_of_size(dir: &Path, len: u64) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.metadata().is_ok_and(|m| m.is_file() && m.len() == len))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}
