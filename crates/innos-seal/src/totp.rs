use hmac::{Hmac, KeyInit, Mac};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    Sha1,
    Sha256,
    Sha512,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Totp {
    pub secret: Vec<u8>,
    pub algorithm: Algorithm,
    pub digits: u32,
    pub period: u64,
}

impl Totp {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let Some(rest) = text.strip_prefix("otpauth://totp/") else {
            return Some(Self {
                secret: base32(text)?,
                algorithm: Algorithm::Sha1,
                digits: 6,
                period: 30,
            });
        };
        let query = rest.split_once('?')?.1;
        let mut totp = Self {
            secret: Vec::new(),
            algorithm: Algorithm::Sha1,
            digits: 6,
            period: 30,
        };
        for pair in query.split('&') {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            match name.to_ascii_lowercase().as_str() {
                "secret" => totp.secret = base32(value)?,
                "algorithm" => {
                    totp.algorithm = match value.to_ascii_uppercase().as_str() {
                        "SHA1" => Algorithm::Sha1,
                        "SHA256" => Algorithm::Sha256,
                        "SHA512" => Algorithm::Sha512,
                        _ => return None,
                    }
                }
                "digits" => totp.digits = value.parse().ok().filter(|d| (6..=8).contains(d))?,
                "period" => totp.period = value.parse().ok().filter(|p| *p > 0)?,
                _ => {}
            }
        }
        (!totp.secret.is_empty()).then_some(totp)
    }

    pub fn code(&self, unix: u64) -> String {
        let counter = (unix / self.period).to_be_bytes();
        let hash = match self.algorithm {
            Algorithm::Sha1 => mac::<Hmac<sha1::Sha1>>(&self.secret, &counter),
            Algorithm::Sha256 => mac::<Hmac<sha2::Sha256>>(&self.secret, &counter),
            Algorithm::Sha512 => mac::<Hmac<sha2::Sha512>>(&self.secret, &counter),
        };
        let offset = (hash[hash.len() - 1] & 0xf) as usize;
        let value = u32::from_be_bytes(hash[offset..offset + 4].try_into().unwrap()) & 0x7fff_ffff;
        format!(
            "{:0width$}",
            value % 10u32.pow(self.digits),
            width = self.digits as usize
        )
    }

    pub fn remaining(&self, unix: u64) -> u64 {
        self.period - unix % self.period
    }
}

fn mac<M: Mac + KeyInit>(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <M as KeyInit>::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn base32(text: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32;
    let mut count = 0;
    let mut out = Vec::new();
    for c in text.chars().filter(|c| !matches!(c, ' ' | '-' | '=')) {
        let value = match c.to_ascii_uppercase() {
            c @ 'A'..='Z' => c as u32 - 'A' as u32,
            c @ '2'..='7' => c as u32 - '2' as u32 + 26,
            _ => return None,
        };
        bits = (bits << 5) | value;
        count += 5;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_rfc_6238() {
        let totp = Totp {
            secret: b"12345678901234567890".to_vec(),
            algorithm: Algorithm::Sha1,
            digits: 8,
            period: 30,
        };
        assert_eq!(totp.code(59), "94287082");
        assert_eq!(totp.code(1111111109), "07081804");
        let sha256 = Totp {
            secret: b"12345678901234567890123456789012".to_vec(),
            algorithm: Algorithm::Sha256,
            ..totp.clone()
        };
        assert_eq!(sha256.code(59), "46119246");
    }

    #[test]
    fn reads_setup_links_and_bare_secrets() {
        let link = Totp::parse("otpauth://totp/Acme:ada?secret=GEZDGNBVGY3TQOJQ&issuer=Acme&digits=8").unwrap();
        assert_eq!(link.secret, b"1234567890");
        assert_eq!(link.digits, 8);
        assert_eq!(Totp::parse("gezd gnbv gy3t qojq").unwrap().secret, b"1234567890");
        assert!(Totp::parse("not base32!").is_none());
        assert_eq!(link.remaining(31), 29);
    }
}
