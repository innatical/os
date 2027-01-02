use std::{io, net::SocketAddr};

use aws_lc_rs::rand;
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD as BASE64};
use serde::{Deserialize, Serialize};

use crate::PublicKey;

const LINK: &str = "innatical://pair/";

/// What the QR code on a computer's screen says. The key is how the phone knows it reached that computer,
/// and the secret is how the computer knows the phone saw its screen.
#[derive(Clone, PartialEq, Debug)]
pub struct Code {
    pub key: PublicKey,
    pub secret: String,
    pub name: String,
    pub addresses: Vec<SocketAddr>,
}

#[derive(Serialize, Deserialize)]
struct Written {
    k: String,
    s: String,
    n: String,
    a: Vec<SocketAddr>,
}

impl Code {
    pub fn new(key: PublicKey, name: String, addresses: Vec<SocketAddr>) -> io::Result<Self> {
        let mut secret = [0; 16];
        rand::fill(&mut secret).map_err(|_| io::Error::other("couldn't make a secret"))?;
        Ok(Self {
            key,
            secret: BASE64.encode(secret),
            name,
            addresses,
        })
    }

    pub fn link(&self) -> String {
        let written = Written {
            k: self.key.text(),
            s: self.secret.clone(),
            n: self.name.clone(),
            a: self.addresses.clone(),
        };
        format!(
            "{LINK}{}",
            BASE64.encode(serde_json::to_vec(&written).expect("codes serialize"))
        )
    }

    pub fn read(link: &str) -> Option<Self> {
        let written = BASE64.decode(link.trim().strip_prefix(LINK)?).ok()?;
        let Written { k, s, n, a } = serde_json::from_slice(&written).ok()?;
        Some(Self {
            key: PublicKey::from_text(&k)?,
            secret: s,
            name: n,
            addresses: a,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Identity;

    #[test]
    fn a_code_reads_back() {
        let key = Identity::new().unwrap().key();
        let at = vec![
            "192.168.1.20:47100".parse().unwrap(),
            "[fd00::1]:47100".parse().unwrap(),
        ];
        let code = Code::new(key, "Sam’s laptop".into(), at).unwrap();
        assert_eq!(Code::read(&code.link()), Some(code.clone()));
        assert!(code.link().len() < 300, "{}", code.link().len());
        assert_ne!(
            Code::new(key, String::new(), Vec::new()).unwrap().secret,
            code.secret
        );
        for other in [
            "https://innatical.com",
            "innatical://pair/",
            "innatical://pair/e30",
            "",
        ] {
            assert!(Code::read(other).is_none(), "{other}");
        }
    }
}
