use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const DEVICE: &str = "/dev/fb0";
const LINK: &str = "/sys/class/graphics/fb0";
const ROTATE: &str = "/sys/class/graphics/fbcon/rotate";

const GET_VARIABLE: u32 = 0x4600;
const PUT_VARIABLE: u32 = 0x4601;
const GET_FIXED: u32 = 0x4602;
const ACTIVATE_FORCE: u32 = 128;

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
struct Bits {
    offset: u32,
    length: u32,
    right: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Variable {
    width: u32,
    height: u32,
    virtual_width: u32,
    virtual_height: u32,
    x: u32,
    y: u32,
    depth: u32,
    grayscale: u32,
    red: Bits,
    green: Bits,
    blue: Bits,
    alpha: Bits,
    nonstandard: u32,
    activate: u32,
    rest: [u32; 18],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Fixed {
    id: [u8; 16],
    memory: libc::c_ulong,
    memory_length: u32,
    kind: u32,
    kind_aux: u32,
    visual: u32,
    steps: [u16; 3],
    stride: u32,
    registers: libc::c_ulong,
    registers_length: u32,
    accelerator: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

const _: () = assert!(size_of::<Variable>() == 160 && size_of::<Fixed>() == 80);

#[derive(Clone, Copy, PartialEq)]
struct Format {
    bytes: usize,
    red: Bits,
    green: Bits,
    blue: Bits,
    alpha: Bits,
}

impl Format {
    fn pack(&self, rgb: [u8; 3]) -> u32 {
        let part = |value: u8, bits: Bits| {
            let most = (1u32 << bits.length.min(16)) - 1;
            ((u32::from(value) * most + 127) / 255) << bits.offset
        };
        let alpha = ((1u64 << self.alpha.length.min(16)) - 1) as u32;
        part(rgb[0], self.red) | part(rgb[1], self.green) | part(rgb[2], self.blue) | alpha << (self.alpha.offset & 31)
    }
}

pub struct Screen {
    file: File,
    source: PathBuf,
    device: (u32, u32),
    origin: u64,
    stride: usize,
    format: Format,
    turn: u8,
    shown: Vec<u8>,
    next: Vec<u8>,
}

fn ioctl<T>(file: &File, request: u32, data: &mut T) -> io::Result<()> {
    // SAFETY: every caller passes the struct its request reads or fills, whose size is checked above.
    if unsafe { libc::ioctl(file.as_raw_fd(), request as _, data as *mut T) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn turn() -> u8 {
    fs::read_to_string(ROTATE).ok().and_then(|text| text.trim().parse().ok()).filter(|turn| *turn < 4).unwrap_or(0)
}

impl Screen {
    pub fn wait(limit: Duration) -> io::Result<Self> {
        let deadline = Instant::now() + limit;
        while !Path::new(DEVICE).exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        Self::open()
    }

    fn open() -> io::Result<Self> {
        let source = fs::read_link(LINK).unwrap_or_default();
        let file = OpenOptions::new().read(true).write(true).custom_flags(libc::O_CLOEXEC).open(DEVICE)?;
        let mut variable = Variable::default();
        ioctl(&file, GET_VARIABLE, &mut variable)?;
        // Nothing lights up some displays until the first mode set, which a quiet start hasn't done yet.
        let mut wanted = Variable { activate: ACTIVATE_FORCE, ..variable };
        let _ = ioctl(&file, PUT_VARIABLE, &mut wanted);
        ioctl(&file, GET_VARIABLE, &mut variable)?;
        let mut fixed = Fixed::default();
        ioctl(&file, GET_FIXED, &mut fixed)?;
        let bytes = variable.depth.div_ceil(8) as usize;
        let color = [variable.red, variable.green, variable.blue];
        if !(2..=4).contains(&bytes)
            || color.iter().any(|b| b.length == 0 || b.offset + b.length > variable.depth)
            || variable.width < 320
            || variable.height < 240
            || (fixed.stride as usize) < variable.width as usize * bytes
        {
            return Err(io::Error::other("the display has a pixel format this can't draw"));
        }
        Ok(Self {
            file,
            source,
            device: (variable.width, variable.height),
            origin: u64::from(variable.y) * u64::from(fixed.stride) + u64::from(variable.x) * bytes as u64,
            stride: fixed.stride as usize,
            format: Format { bytes, red: variable.red, green: variable.green, blue: variable.blue, alpha: variable.alpha },
            turn: turn(),
            shown: Vec::new(),
            next: vec![0; variable.width as usize * variable.height as usize * bytes],
        })
    }

    /// Follows a graphics driver that took over the display, or a display that changed size.
    pub fn refresh(&mut self) -> io::Result<bool> {
        let mut variable = Variable::default();
        let same = fs::read_link(LINK).is_ok_and(|source| source == self.source)
            && ioctl(&self.file, GET_VARIABLE, &mut variable).is_ok()
            && (variable.width, variable.height) == self.device
            && variable.depth.div_ceil(8) as usize == self.format.bytes
            && turn() == self.turn;
        if !same {
            *self = Self::open()?;
        }
        Ok(!same)
    }

    pub fn size(&self) -> (u32, u32) {
        let (width, height) = self.device;
        if self.turn.is_multiple_of(2) { (width, height) } else { (height, width) }
    }

    pub fn scale(&self) -> f32 {
        let (width, height) = self.size();
        let steps = (height as f32 / 1000.0).min(width as f32 / 800.0) * 2.0;
        (steps.round() / 2.0).max(1.0)
    }

    /// Where a spot on the panel is in the picture, both from 0 to 1.
    pub fn upright(&self, x: f32, y: f32) -> (f32, f32) {
        match self.turn {
            1 => (y, 1.0 - x),
            2 => (1.0 - x, 1.0 - y),
            3 => (1.0 - y, x),
            _ => (x, y),
        }
    }

    pub fn show(&mut self, rgba: &[u8]) -> io::Result<()> {
        let (width, height) = (self.device.0 as usize, self.device.1 as usize);
        let across = self.size().0 as usize;
        let format = self.format;
        let bytes = format.bytes;
        let row = width * bytes;
        let mut last = ([0; 3], format.pack([0; 3]));
        for y in 0..height {
            let line = &mut self.next[y * row..(y + 1) * row];
            for (x, pixel) in line.chunks_exact_mut(bytes).enumerate() {
                let at = source(self.turn, width, height, across, x, y) * 4;
                let rgb = [rgba[at], rgba[at + 1], rgba[at + 2]];
                if rgb != last.0 {
                    last = (rgb, format.pack(rgb));
                }
                pixel.copy_from_slice(&last.1.to_le_bytes()[..bytes]);
            }
        }
        let fresh = self.shown.len() != self.next.len();
        for y in 0..height {
            let new = &self.next[y * row..(y + 1) * row];
            let (mut start, mut end) = (0, row);
            if !fresh {
                let old = &self.shown[y * row..(y + 1) * row];
                if old == new {
                    continue;
                }
                start = old.iter().zip(new).position(|(a, b)| a != b).unwrap_or(0) / bytes * bytes;
                end = row - old.iter().zip(new).rev().position(|(a, b)| a != b).unwrap_or(0) / bytes * bytes;
            }
            self.file.write_all_at(&new[start..end], self.origin + (y * self.stride + start) as u64)?;
        }
        if fresh {
            self.shown = self.next.clone();
        } else {
            self.shown.copy_from_slice(&self.next);
        }
        Ok(())
    }
}

/// The picture's pixel that belongs at `x`, `y` on a panel mounted sideways or upside down.
fn source(turn: u8, width: usize, height: usize, across: usize, x: usize, y: usize) -> usize {
    match turn {
        1 => (width - 1 - x) * across + y,
        2 => (height - 1 - y) * across + width - 1 - x,
        3 => x * across + height - 1 - y,
        _ => y * across + x,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn bits(offset: u32, length: u32) -> Bits {
        Bits { offset, length, right: 0 }
    }

    #[test]
    fn packs_every_common_format() {
        let plain = Format { bytes: 4, red: bits(16, 8), green: bits(8, 8), blue: bits(0, 8), alpha: bits(0, 0) };
        assert_eq!(plain.pack([0x1e, 0x6f, 0xeb]), 0x1e6feb);
        let deep = Format { bytes: 4, red: bits(20, 10), green: bits(10, 10), blue: bits(0, 10), alpha: bits(30, 2) };
        assert_eq!(deep.pack([255, 0, 255]), 0xfff0_03ff);
        let small = Format { bytes: 2, red: bits(11, 5), green: bits(5, 6), blue: bits(0, 5), alpha: bits(0, 0) };
        assert_eq!(small.pack([255, 255, 255]), 0xffff);
    }

    #[test]
    fn turns_the_picture() {
        let spots = |turn, across| (0..6).map(|i| source(turn, 2, 3, across, i % 2, i / 2)).collect::<Vec<_>>();
        assert_eq!(spots(0, 2), [0, 1, 2, 3, 4, 5]);
        assert_eq!(spots(1, 3), [3, 0, 4, 1, 5, 2]);
        assert_eq!(spots(2, 2), [5, 4, 3, 2, 1, 0]);
        assert_eq!(spots(3, 3), [2, 5, 1, 4, 0, 3]);
    }
}
