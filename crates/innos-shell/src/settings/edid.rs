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
}

pub fn parse(edid: &[u8]) -> Names {
    if edid.len() < 128 || edid[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
        return Names { make: None, model: None };
    }
    let id = u16::from_be_bytes([edid[8], edid[9]]);
    let code: String = [10, 5, 0].iter().map(|shift| (b'A' - 1 + ((id >> shift) & 0x1f) as u8) as char).collect();
    let make = code
        .chars()
        .all(|c| c.is_ascii_uppercase())
        .then(|| VENDORS.iter().find(|(c, _)| *c == code).map_or(code.clone(), |(_, name)| name.to_string()));
    let model = edid[54..126].chunks(18).find(|d| d[..3] == [0, 0, 0] && d[3] == 0xfc).and_then(|d| {
        let text: String = d[5..].iter().take_while(|&&b| b != b'\n').map(|&b| b as char).collect();
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    });
    Names { make, model }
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
        assert!(parse(&[0; 16]).make.is_none());
    }
}
