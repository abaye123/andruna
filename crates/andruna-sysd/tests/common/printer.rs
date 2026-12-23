//! A printer of the tests' own, in place of Windows' print dialog (ADR
//! 0242).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_ipc::broker::PrintSetup;
use andruna_sysd::print::{Drawn, Opened, Printer, Request, Sheets};

/// The paper of [`TestPrinter`] in pixels: A4 in 50 dots per inch.
pub const W: u32 = 414;
pub const H: u32 = 585;

#[derive(Default)]
pub struct Printed {
    pub asked: Vec<Request>,
    pub pages: Vec<Vec<u8>>,
    pub ended: Vec<bool>,
}

/// In place of Windows' print dialog and a printer: pages 1 and 3 on A4;
/// the user closes the dialog of a document named "closed".
#[derive(Clone, Default)]
pub struct TestPrinter(pub Arc<Mutex<Printed>>);

impl Printer for TestPrinter {
    fn open(&self, hwnd: isize, request: &Request) -> Result<Opened, String> {
        assert_ne!(hwnd, 0);
        // The user takes a moment.
        std::thread::sleep(Duration::from_millis(500));
        self.0.lock().unwrap().asked.push(request.clone());
        if request.title == "closed" {
            return Ok(None);
        }
        let setup = PrintSetup {
            printer: "Test printer".into(),
            width: 8268,
            height: 11_693,
            left: 200,
            top: 200,
            right: 200,
            bottom: 200,
            dpi: 50,
            pixel_width: W,
            pixel_height: H,
            color: true,
            ranges: vec![(0, 0), (2, 2)],
        };
        Ok(Some((setup, Box::new(self.clone()))))
    }
}

impl Sheets for TestPrinter {
    fn draw(&mut self, pixels: Vec<u8>) -> Result<Drawn, String> {
        self.0.lock().unwrap().pages.push(pixels);
        Ok(Drawn::Done)
    }

    fn end(self: Box<Self>, finished: bool) -> Result<(), String> {
        self.0.lock().unwrap().ended.push(finished);
        Ok(())
    }
}
