use std::io::{Read, Seek, SeekFrom};

use anyhow::{bail, Context, Result};

pub const NAME: &str = "innaticalOS setup";
pub const LOADER_PC: &str = r"\EFI\boot\bootx64.efi";
pub const LOADER_ARM: &str = r"\EFI\boot\bootaa64.efi";

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Slot {
    pub number: u32,
    pub first: u64,
    pub last: u64,
    pub guid: [u8; 16],
}

/// A GUID in the byte order partition tables and firmware use.
pub fn guid(text: &str) -> Result<[u8; 16]> {
    let hex: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 32 {
        bail!("{text} isn't a partition ID");
    }
    let mut out = [0; 16];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)?;
    }
    out[..4].reverse();
    out[4..6].reverse();
    out[6..8].reverse();
    Ok(out)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn find(disk: &mut (impl Read + Seek), sector: u64, guid: [u8; 16]) -> Result<Slot> {
    let mut header = vec![0; sector as usize];
    disk.seek(SeekFrom::Start(sector))?;
    disk.read_exact(&mut header)?;
    if &header[..8] != b"EFI PART" {
        bail!("The disk's partition table isn't readable.");
    }
    let long = |at: usize, from: &[u8]| {
        u64::from_le_bytes(from[at..at + 8].try_into().expect("eight bytes"))
    };
    let word =
        |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().expect("four bytes")) as usize;
    let (count, size) = (word(80), word(84));
    if !(128..=4096).contains(&size) || count > 4096 {
        bail!("The disk's partition table isn't readable.");
    }
    let mut table = vec![0; (count * size).next_multiple_of(sector as usize)];
    disk.seek(SeekFrom::Start(long(72, &header) * sector))?;
    disk.read_exact(&mut table)?;
    table
        .chunks_exact(size)
        .take(count)
        .position(|e| e[16..32] == guid)
        .map(|i| {
            let entry = &table[i * size..];
            Slot {
                number: i as u32 + 1,
                first: long(32, entry),
                last: long(40, entry),
                guid,
            }
        })
        .context("The new partition isn't in the disk's table.")
}

pub fn entry(slot: &Slot, loader: &str) -> Vec<u8> {
    let wide = |text: &str| {
        text.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<u8>>()
    };
    let mut path = vec![4, 1, 42, 0];
    path.extend(slot.number.to_le_bytes());
    path.extend(slot.first.to_le_bytes());
    path.extend((slot.last - slot.first + 1).to_le_bytes());
    path.extend(slot.guid);
    path.extend([2, 2]);
    let file = wide(loader);
    path.extend([4, 4]);
    path.extend((file.len() as u16 + 4).to_le_bytes());
    path.extend(file);
    path.extend([0x7f, 0xff, 4, 0]);
    let mut out = 1u32.to_le_bytes().to_vec();
    out.extend((path.len() as u16).to_le_bytes());
    out.extend(wide(NAME));
    out.extend(path);
    out
}

pub fn is_ours(entry: &[u8]) -> bool {
    let name: Vec<u8> = NAME
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    entry.get(6..).is_some_and(|rest| rest.starts_with(&name))
}

/// Writing an empty value deletes the variable.
pub trait Firmware {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>>;
    fn write(&self, name: &str, value: &[u8]) -> Result<()>;
}

fn variable(number: u16) -> String {
    format!("Boot{number:04X}")
}

pub fn add(firmware: &impl Firmware, slot: &Slot, loader: &str) -> Result<u16> {
    forget(firmware, None)?;
    let mut number = 0;
    while firmware.read(&variable(number))?.is_some() {
        number = number
            .checked_add(1)
            .filter(|n| *n < 0x1000)
            .context("This computer has no room for another boot entry.")?;
    }
    firmware.write(&variable(number), &entry(slot, loader))?;
    let mut order = order(&firmware.read("BootOrder")?.unwrap_or_default());
    order.push(number);
    firmware.write("BootOrder", &order_bytes(&order))?;
    Ok(number)
}

pub fn forget(firmware: &impl Firmware, number: Option<u16>) -> Result<()> {
    let order = order(&firmware.read("BootOrder")?.unwrap_or_default());
    let mut gone = Vec::new();
    for number in order.iter().copied().chain(number) {
        if !gone.contains(&number)
            && firmware
                .read(&variable(number))?
                .is_some_and(|e| is_ours(&e))
        {
            gone.push(number);
        }
    }
    if gone.is_empty() {
        return Ok(());
    }
    let left: Vec<u16> = order.into_iter().filter(|n| !gone.contains(n)).collect();
    firmware.write("BootOrder", &order_bytes(&left))?;
    if firmware
        .read("BootNext")?
        .is_some_and(|next| self::order(&next).first().is_some_and(|n| gone.contains(n)))
    {
        firmware.write("BootNext", &[])?;
    }
    gone.into_iter()
        .try_for_each(|number| firmware.write(&variable(number), &[]))
}

pub fn once(firmware: &impl Firmware, number: u16) -> Result<()> {
    if !firmware
        .read(&variable(number))?
        .is_some_and(|e| is_ours(&e))
    {
        bail!("This computer forgot the setup's boot entry. Undo this and start again.");
    }
    firmware.write("BootNext", &number.to_le_bytes())
}

pub fn order(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b))
        .collect()
}

pub fn order_bytes(order: &[u16]) -> Vec<u8> {
    order.iter().flat_map(|n| n.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    const ID: &str = "{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}";

    #[test]
    fn guids_are_mixed_endian() {
        assert_eq!(
            guid(ID).unwrap(),
            [
                0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0, 0xa0, 0xc9, 0x3e,
                0xc9, 0x3b
            ]
        );
        assert!(guid("nope").is_err());
    }

    #[test]
    fn finds_a_partition_on_either_sector_size() {
        for sector in [512u64, 4096] {
            let mut disk = vec![0; sector as usize * 2 + 128 * 128];
            let at = sector as usize;
            disk[at..at + 8].copy_from_slice(b"EFI PART");
            disk[at + 72..at + 80].copy_from_slice(&2u64.to_le_bytes());
            disk[at + 80..at + 84].copy_from_slice(&128u32.to_le_bytes());
            disk[at + 84..at + 88].copy_from_slice(&128u32.to_le_bytes());
            let third = at * 2 + 2 * 128;
            disk[third + 16..third + 32].copy_from_slice(&guid(ID).unwrap());
            disk[third + 32..third + 40].copy_from_slice(&2048u64.to_le_bytes());
            disk[third + 40..third + 48].copy_from_slice(&4095u64.to_le_bytes());
            let slot = find(&mut Cursor::new(&disk), sector, guid(ID).unwrap()).unwrap();
            assert_eq!((slot.number, slot.first, slot.last), (3, 2048, 4095));
            assert!(find(&mut Cursor::new(&disk), sector, [9; 16]).is_err());
        }
    }

    #[derive(Default)]
    struct Fake(std::cell::RefCell<std::collections::BTreeMap<String, Vec<u8>>>);

    impl Firmware for Fake {
        fn read(&self, name: &str) -> Result<Option<Vec<u8>>> {
            Ok(self.0.borrow().get(name).cloned())
        }

        fn write(&self, name: &str, value: &[u8]) -> Result<()> {
            let mut vars = self.0.borrow_mut();
            if value.is_empty() {
                vars.remove(name);
            } else {
                vars.insert(name.to_owned(), value.to_vec());
            }
            Ok(())
        }
    }

    #[test]
    fn adds_starts_once_and_forgets_its_entry() {
        let firmware = Fake::default();
        firmware.write("Boot0000", b"\x01\0\0\0\0\0W\0").unwrap();
        firmware.write("BootOrder", &order_bytes(&[0])).unwrap();
        let slot = Slot {
            number: 5,
            first: 2048,
            last: 4095,
            guid: guid(ID).unwrap(),
        };
        let number = add(&firmware, &slot, LOADER_PC).unwrap();
        assert_eq!(number, 1);
        assert_eq!(add(&firmware, &slot, LOADER_PC).unwrap(), 1);
        assert_eq!(order(&firmware.read("BootOrder").unwrap().unwrap()), [0, 1]);
        once(&firmware, number).unwrap();
        assert_eq!(firmware.read("BootNext").unwrap(), Some(vec![1, 0]));
        forget(&firmware, Some(number)).unwrap();
        assert_eq!(order(&firmware.read("BootOrder").unwrap().unwrap()), [0]);
        assert_eq!(firmware.read("BootNext").unwrap(), None);
        assert_eq!(firmware.read("Boot0001").unwrap(), None);
        assert!(once(&firmware, number).is_err());
    }

    #[test]
    fn entries_follow_the_uefi_layout() {
        let bytes = entry(
            &Slot {
                number: 5,
                first: 2048,
                last: 4095,
                guid: guid(ID).unwrap(),
            },
            LOADER_PC,
        );
        assert_eq!(bytes[..4], [1, 0, 0, 0]);
        let path = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
        let start = 6 + (NAME.len() + 1) * 2;
        assert_eq!(bytes.len(), start + path);
        assert_eq!(bytes[start..start + 8], [4, 1, 42, 0, 5, 0, 0, 0]);
        assert_eq!(bytes[start + 16..start + 24], 2048u64.to_le_bytes());
        assert_eq!(
            bytes[start + 40..start + 46],
            [2, 2, 4, 4, (LOADER_PC.len() as u8 + 1) * 2 + 4, 0]
        );
        assert!(bytes.ends_with(&[0x7f, 0xff, 4, 0]));
        assert!(is_ours(&bytes) && !is_ours(b"\x01\0\0\0\0\0W\0i\0n\0"));
        assert_eq!(order(&order_bytes(&[0, 3, 0x1a])), [0, 3, 0x1a]);
    }
}
