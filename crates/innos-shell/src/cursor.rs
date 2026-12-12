use std::{env, fs};

use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    utils::{Logical, Point, Transform},
};
use xcursor::{CursorTheme, parser::parse_xcursor};

const SIZE: i32 = 24;
const ARROW: [(f64, f64); 7] = [(0.0, 0.0), (0.0, 17.0), (4.5, 13.0), (7.5, 19.5), (10.0, 18.5), (7.0, 12.0), (12.0, 12.0)];

pub struct Cursor {
    pub buffer: MemoryRenderBuffer,
    pub hotspot: Point<i32, Logical>,
}

pub fn load(scale: i32) -> Cursor {
    themed(scale).unwrap_or_else(|| arrow(scale))
}

fn themed(scale: i32) -> Option<Cursor> {
    let theme = CursorTheme::load(&env::var("XCURSOR_THEME").unwrap_or_else(|_| "Adwaita".into()));
    let size = env::var("XCURSOR_SIZE").ok().and_then(|s| s.parse().ok()).unwrap_or(SIZE) * scale;
    let path = theme.load_icon("default").or_else(|| theme.load_icon("left_ptr"))?;
    let images = parse_xcursor(&fs::read(path).ok()?)?;
    let image = images.iter().min_by_key(|i| (i.size as i32 - size).abs())?;
    let buffer = MemoryRenderBuffer::from_slice(
        &image.pixels_rgba,
        Fourcc::Abgr8888,
        (image.width as i32, image.height as i32),
        scale,
        Transform::Normal,
        None,
    );
    Some(Cursor { buffer, hotspot: (image.xhot as i32 / scale, image.yhot as i32 / scale).into() })
}

fn inside(x: f64, y: f64) -> bool {
    let mut odd = false;
    for i in 0..ARROW.len() {
        let (ax, ay) = ARROW[i];
        let (bx, by) = ARROW[(i + 1) % ARROW.len()];
        if (ay > y) != (by > y) && x < ax + (y - ay) / (by - ay) * (bx - ax) {
            odd = !odd;
        }
    }
    odd
}

fn arrow(scale: i32) -> Cursor {
    let side = 22 * scale;
    let mut pixels = vec![0u8; (side * side * 4) as usize];
    let unit = 1.0 / scale as f64;
    for y in 0..side {
        for x in 0..side {
            let (px, py) = ((x as f64 + 0.5) * unit - 1.0, (y as f64 + 0.5) * unit - 1.0);
            let fill = inside(px, py);
            let edge = !fill && [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)].iter().any(|(dx, dy)| inside(px + dx, py + dy));
            let color = if fill { [0, 0, 0, 255] } else if edge { [255, 255, 255, 255] } else { continue };
            let at = ((y * side + x) * 4) as usize;
            pixels[at..at + 4].copy_from_slice(&color);
        }
    }
    let buffer = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Abgr8888, (side, side), scale, Transform::Normal, None);
    Cursor { buffer, hotspot: (1, 1).into() }
}
