const VENDORS: [(&str, &str); 24] = [
    ("ACR", "Acer"),
    ("AOC", "AOC"),
    ("APP", "Apple"),
    ("AUO", "AU Optronics"),
    ("AUS", "ASUS"),
    ("BNQ", "BenQ"),
    ("BOE", "BOE"),
    ("CMN", "Innolux"),
    ("DEL", "Dell"),
    ("GBT", "Gigabyte"),
    ("GSM", "LG"),
    ("HWP", "HP"),
    ("IVM", "iiyama"),
    ("LEN", "Lenovo"),
    ("LGD", "LG Display"),
    ("MSI", "MSI"),
    ("NEC", "NEC"),
    ("PHL", "Philips"),
    ("SAM", "Samsung"),
    ("SDC", "Samsung Display"),
    ("SHP", "Sharp"),
    ("SNY", "Sony"),
    ("VSC", "ViewSonic"),
    ("RHT", "Red Hat"),
];

pub struct Names {
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
}

pub fn parse(edid: &[u8]) -> Names {
    if edid.len() < 128 || edid[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
        return Names { make: None, model: None, serial: None };
    }
    let id = u16::from_be_bytes([edid[8], edid[9]]);
    let code: String = [10, 5, 0].iter().map(|shift| (b'A' - 1 + ((id >> shift) & 0x1f) as u8) as char).collect();
    let make = code
        .chars()
        .all(|c| c.is_ascii_uppercase())
        .then(|| VENDORS.iter().find(|(c, _)| *c == code).map_or(code.clone(), |(_, name)| name.to_string()));
    let text = |tag: u8| {
        edid[54..126].chunks(18).find(|d| d[..3] == [0, 0, 0] && d[3] == tag).and_then(|d| {
            let text: String = d[5..].iter().take_while(|&&b| b != b'\n').map(|&b| b as char).collect();
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        })
    };
    let number = u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]]);
    let serial = text(0xff).or_else(|| (number != 0).then(|| number.to_string()));
    Names { make, model: text(0xfc), serial }
}

/// What an HDR screen says it can show, in nits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hdr {
    pub max: f32,
    pub max_fall: f32,
    pub min: f32,
    pub bt2020: bool,
}

/// Reads the HDR static metadata and colorimetry blocks from a screen's CTA-861 extensions.
pub fn hdr(edid: &[u8]) -> Option<Hdr> {
    let (mut pq, mut levels, mut bt2020) = (false, None, false);
    for block in edid.chunks_exact(128).skip(1).filter(|b| b[0] == 0x02) {
        let end = (block[2] as usize).clamp(4, 127);
        let mut at = 4;
        while at < end {
            let len = (block[at] & 0x1f) as usize;
            let data = &block[at + 1..(at + 1 + len).min(end)];
            if block[at] >> 5 == 7 && data.len() >= 2 {
                match data[0] {
                    5 => bt2020 |= data[1] & 0x80 != 0,
                    6 => {
                        pq |= data[1] & 0x04 != 0;
                        levels = Some((data.get(3).copied(), data.get(4).copied(), data.get(5).copied()));
                    }
                    _ => {}
                }
            }
            at += 1 + len;
        }
    }
    if !pq {
        return None;
    }
    let (max, fall, min) = levels.unwrap_or_default();
    let luminance = |cv: u8| 50.0 * 2f32.powf(cv as f32 / 32.0);
    let max = max.filter(|cv| *cv > 0).map_or(400.0, luminance);
    let max_fall = fall.filter(|cv| *cv > 0).map_or(max, luminance).min(max);
    let min = min.map_or(0.05, |cv| max * (cv as f32 / 255.0).powi(2) / 100.0);
    Some(Hdr { max, max_fall, min, bt2020 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_maker_and_the_screens_name() {
        let mut edid = vec![0u8; 128];
        edid[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        edid[8..10].copy_from_slice(&[0x10, 0xac]);
        edid[72..77].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
        edid[77..90].copy_from_slice(b"DELL U2720Q\n ");
        let names = parse(&edid);
        assert_eq!(names.make.as_deref(), Some("Dell"));
        assert_eq!(names.model.as_deref(), Some("DELL U2720Q"));
        assert!(names.serial.is_none());
        edid[12..16].copy_from_slice(&1234u32.to_le_bytes());
        assert_eq!(parse(&edid).serial.as_deref(), Some("1234"));
        edid[90..95].copy_from_slice(&[0, 0, 0, 0xff, 0]);
        edid[95..108].copy_from_slice(b"F8KXV13\n     ");
        assert_eq!(parse(&edid).serial.as_deref(), Some("F8KXV13"));
        assert!(parse(&[0; 16]).make.is_none());
    }

    #[test]
    fn reads_what_an_hdr_screen_can_show() {
        let mut edid = vec![0u8; 256];
        let cta = &mut edid[128..];
        cta[..4].copy_from_slice(&[0x02, 0x03, 13, 0]);
        cta[4..7].copy_from_slice(&[0xe2, 0x05, 0xc0]);
        cta[7..13].copy_from_slice(&[0xe5, 0x06, 0x05, 0x01, 0x80, 0x60]);
        let hdr = hdr(&edid).unwrap();
        assert!(hdr.bt2020);
        assert!((hdr.max - 800.0).abs() < 0.5);
        assert!((hdr.max_fall - 400.0).abs() < 0.5);
        assert!(super::hdr(&edid[..128]).is_none());
        edid[128 + 9] = 0x01;
        assert!(super::hdr(&edid).is_none());
    }
}
