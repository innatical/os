use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    digest, hkdf, hmac,
    rand::{SecureRandom, SystemRandom},
};

const VERSION: u8 = 1;
const PREFIX: &str = "innos-backup-";
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Clone)]
pub struct Key {
    seal: std::sync::Arc<LessSafeKey>,
    names: hmac::Key,
}

struct Len(usize);

impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

fn derive(master: &[u8; 32], info: &[u8]) -> [u8; 32] {
    let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, b"innos backups");
    let mut out = [0; 32];
    salt.extract(master)
        .expand(&[info], Len(32))
        .and_then(|okm| okm.fill(&mut out))
        .expect("32 bytes is a valid HKDF length");
    out
}

pub fn random_master() -> [u8; 32] {
    let mut master = [0; 32];
    SystemRandom::new()
        .fill(&mut master)
        .expect("the system has randomness");
    master
}

impl Key {
    pub fn new(master: &[u8; 32]) -> Self {
        let seal = UnboundKey::new(&AES_256_GCM, &derive(master, b"seal"))
            .expect("AES-256 takes 32 bytes");
        Self {
            seal: LessSafeKey::new(seal).into(),
            names: hmac::Key::new(hmac::HMAC_SHA256, &derive(master, b"names")),
        }
    }

    pub fn name(&self, kind: &str, plain: &str) -> String {
        hmac::sign(&self.names, format!("{kind}\n{plain}").as_bytes())
            .as_ref()
            .iter()
            .take(20)
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub fn seal(&self, aad: &str, data: &[u8]) -> Vec<u8> {
        let mut nonce = [0; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .expect("the system has randomness");
        let mut body = data.to_vec();
        self.seal
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad.as_bytes()),
                &mut body,
            )
            .expect("sealing can't fail for in-memory data");
        let mut out = Vec::with_capacity(1 + NONCE_LEN + body.len());
        out.push(VERSION);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&body);
        out
    }

    pub fn open(&self, aad: &str, sealed: &[u8]) -> Result<Vec<u8>, String> {
        if sealed.len() < 1 + NONCE_LEN || sealed[0] != VERSION {
            return Err("a backup file isn't in a format this server knows".into());
        }
        let nonce = Nonce::try_assume_unique_for_key(&sealed[1..1 + NONCE_LEN])
            .map_err(|_| "a backup file is damaged")?;
        let mut body = sealed[1 + NONCE_LEN..].to_vec();
        let plain = self
            .seal
            .open_in_place(nonce, Aad::from(aad.as_bytes()), &mut body)
            .map_err(|_| "a backup file is damaged or was made with a different key")?;
        Ok(plain.to_vec())
    }
}

fn checksum(master: &[u8; 32]) -> [u8; 3] {
    let sum = digest::digest(&digest::SHA256, master);
    [sum.as_ref()[0], sum.as_ref()[1], sum.as_ref()[2]]
}

pub fn recovery_text(master: &[u8; 32]) -> String {
    let mut bytes = master.to_vec();
    bytes.extend_from_slice(&checksum(master));
    let mut bits: u64 = 0;
    let mut held = 0;
    let mut letters = String::new();
    for byte in bytes {
        bits = bits << 8 | u64::from(byte);
        held += 8;
        while held >= 5 {
            held -= 5;
            letters.push(ALPHABET[(bits >> held & 31) as usize] as char);
        }
    }
    if held > 0 {
        letters.push(ALPHABET[(bits << (5 - held) & 31) as usize] as char);
    }
    let groups: Vec<String> = letters
        .as_bytes()
        .chunks(5)
        .map(|g| String::from_utf8_lossy(g).into_owned())
        .collect();
    format!("{PREFIX}{}", groups.join("-"))
}

fn parse_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut master = [0; 32];
    for (i, byte) in master.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(master)
}

pub fn parse_recovery(text: &str) -> Result<[u8; 32], String> {
    let bad = || "That isn't a backup recovery key.".to_owned();
    let text = text.trim();
    if let Some(master) = parse_hex(text) {
        return Ok(master);
    }
    let body = text
        .strip_prefix(PREFIX)
        .or_else(|| text.strip_prefix(&PREFIX.to_ascii_uppercase()))
        .unwrap_or(text);
    let mut bits: u64 = 0;
    let mut held = 0;
    let mut bytes = Vec::new();
    for c in body.chars().filter(|c| !matches!(c, '-' | ' ')) {
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        let value = ALPHABET
            .iter()
            .position(|&a| a as char == c)
            .ok_or_else(bad)?;
        bits = bits << 5 | value as u64;
        held += 5;
        if held >= 8 {
            held -= 8;
            bytes.push((bits >> held & 0xff) as u8);
        }
    }
    if bytes.len() != 35 {
        return Err(bad());
    }
    let master: [u8; 32] = bytes[..32].try_into().map_err(|_| bad())?;
    if bytes[32..] != checksum(&master) {
        return Err("That recovery key has a typo in it.".into());
    }
    Ok(master)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_opens_only_under_the_same_name_and_key() {
        let key = Key::new(&[7; 32]);
        let sealed = key.seal("chunks/ab", b"hello");
        assert_eq!(key.open("chunks/ab", &sealed).unwrap(), b"hello");
        assert!(key.open("chunks/cd", &sealed).is_err());
        assert!(Key::new(&[8; 32]).open("chunks/ab", &sealed).is_err());
        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(key.open("chunks/ab", &tampered).is_err());
        assert_ne!(key.seal("x", b"same"), key.seal("x", b"same"));
    }

    #[test]
    fn hex_keys_are_recovery_keys_too() {
        let hex = "0a".repeat(32);
        assert_eq!(parse_recovery(&hex).unwrap(), [10; 32]);
        assert_eq!(parse_recovery(&hex.to_uppercase()).unwrap(), [10; 32]);
        assert_eq!(
            parse_recovery(&recovery_text(&[10; 32])).unwrap(),
            parse_recovery(&hex).unwrap()
        );
        assert!(parse_recovery(&hex[..62]).is_err());
        assert!(parse_recovery(&"0g".repeat(32)).is_err());
    }

    #[test]
    fn names_hide_what_they_name() {
        let key = Key::new(&[7; 32]);
        assert_eq!(key.name("app", "billing"), key.name("app", "billing"));
        assert_ne!(key.name("app", "billing"), key.name("chunk", "billing"));
        assert_ne!(
            key.name("app", "billing"),
            Key::new(&[8; 32]).name("app", "billing")
        );
        assert_eq!(key.name("app", "billing").len(), 40);
    }

    #[test]
    fn recovery_keys_round_trip_and_catch_typos() {
        let master = random_master();
        let text = recovery_text(&master);
        assert!(text.starts_with("innos-backup-"));
        assert_eq!(parse_recovery(&text).unwrap(), master);
        assert_eq!(parse_recovery(&text.to_lowercase()).unwrap(), master);
        assert_eq!(
            parse_recovery(&text.replace('-', " ").replace("innos backup ", "")).unwrap(),
            master
        );
        let mut typo: Vec<char> = text.chars().collect();
        let last = typo.len() - 1;
        typo[last] = if typo[last] == 'A' { 'B' } else { 'A' };
        assert!(parse_recovery(&typo.into_iter().collect::<String>()).is_err());
        assert!(parse_recovery("hello").is_err());
    }
}
