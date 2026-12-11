//! A TextureView shows the frame of a producer that draws once and leaves
//! (ADR 0120): `tests/window-activity/window_textures.apk`
//! (`TexturesActivity`) fills its window again and again with TextureViews
//! whose threads swap once and destroy their EGL surface at every point of
//! the frame in which HWUI takes the buffer. The test looks at every cell
//! on screen in each round, and the app at every view's layer.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

#![cfg(windows)]

use std::path::Path;
use std::time::{Duration, Instant};

use andruna_compositor::sys::gfx::Image;

mod common;

use common::app_world::World;

/// TexturesActivity.COLUMNS, ROWS, ROUNDS, COLOR and BACKGROUND.
const COLUMNS: u32 = 8;
const ROWS: u32 = 6;
const ROUNDS: usize = 10;
const COLOR: (u8, u8, u8) = (0x4C, 0xAF, 0x50);
const BACKGROUND: (u8, u8, u8) = (0x00, 0x89, 0x7B);

fn write_png(path: &Path, img: &Image) {
    let file = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.width, img.height);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let rgb: Vec<u8> = img
        .bgra
        .chunks_exact(4)
        .flat_map(|p| [p[2], p[1], p[0]])
        .collect();
    enc.write_header().unwrap().write_image_data(&rgb).unwrap();
}

/// The cells of the grid that do not show [`COLOR`] in their middle. The
/// grid is what has one of the app's two colors in the first column.
fn cells_without_frame(img: &Image) -> Vec<u32> {
    let is = |x: u32, y: u32, c: (u8, u8, u8)| {
        let p = &img.bgra[((y * img.width + x) * 4) as usize..][..3];
        [(p[2], c.0), (p[1], c.1), (p[0], c.2)]
            .iter()
            .all(|(a, b)| a.abs_diff(*b) <= 12)
    };
    let x0 = img.width / (2 * COLUMNS);
    let mut grid = (0..img.height).filter(|y| is(x0, *y, COLOR) || is(x0, *y, BACKGROUND));
    let top = grid.next().expect("the app's grid");
    let height = grid.next_back().expect("the app's grid") + 1 - top;
    (0..COLUMNS * ROWS)
        .filter(|i| {
            let x = img.width * (2 * (i % COLUMNS) + 1) / (2 * COLUMNS);
            let y = top + height * (2 * (i / COLUMNS) + 1) / (2 * ROWS);
            !is(x, y, COLOR)
        })
        .collect()
}

#[test]
fn a_frame_drawn_once_is_shown() {
    let Some(world) = World::new("texture-frames") else {
        return;
    };
    let package = world.install(r"window-activity\window_textures.apk");
    let supervisor = world.supervisor();
    supervisor.start(&package).expect("start");
    let mut lost = Vec::new();
    for round in 0..ROUNDS {
        let end = Instant::now() + Duration::from_secs(120);
        let drawn = format!("round {round} drawn");
        while !world
            .reports(&package, "textures")
            .iter()
            .any(|r| *r == drawn)
        {
            assert!(Instant::now() < end, "no `{drawn}`");
            std::thread::sleep(Duration::from_millis(20));
        }
        let window = supervisor
            .windows()
            .window_of(&package)
            .expect("a task window");
        let shot = supervisor.windows().screenshot(window).expect("screenshot");
        let cells = cells_without_frame(&shot);
        if !cells.is_empty() {
            write_png(&world.root.join(format!("round_{round}.png")), &shot);
            lost.push(format!("round {round}: cells {cells:?}"));
        }
    }
    let reports = world.wait_ready(&package, "textures", 0);
    let layers: Vec<&String> = reports
        .iter()
        .filter(|r| r.starts_with("layers ") && !r.ends_with(" missing 0"))
        .collect();
    supervisor.shutdown();
    println!(
        "texture frames: {} of {ROUNDS} rounds of {} views without a frame on screen, {} without it in a layer",
        lost.len(),
        COLUMNS * ROWS,
        layers.len()
    );
    assert!(
        lost.is_empty() && layers.is_empty(),
        "on screen: {lost:#?}, layers: {layers:#?} (pictures in {})",
        world.root.display()
    );
}
