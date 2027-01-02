use std::net::IpAddr;

/// Whether an address can only belong to the local network, so nothing from the internet gets in or is reached.
pub fn is_local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_loopback(),
    }
}

/// Takes out what could make a name look like another one: line breaks, and characters that hide or turn text around.
pub fn tidy(name: &str) -> String {
    let hides = |c: char| {
        c.is_control()
            || matches!(
                c,
                '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{feff}'
            )
            || ('\u{2028}'..='\u{202e}').contains(&c)
            || ('\u{2060}'..='\u{2069}').contains(&c)
    };
    let name: String = name.chars().filter(|c| !hides(*c)).collect();
    name.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_local_network_is_local() {
        for (ip, local) in [
            ("192.168.1.20", true),
            ("10.0.0.2", true),
            ("172.20.1.1", true),
            ("169.254.3.4", true),
            ("127.0.0.1", true),
            ("::ffff:192.168.1.20", true),
            ("fd00::1", true),
            ("fe80::1", true),
            ("8.8.8.8", false),
            ("172.32.0.1", false),
            ("100.75.1.2", false),
            ("::ffff:8.8.8.8", false),
            ("2001:db8::1", false),
            ("0.0.0.0", false),
        ] {
            assert_eq!(is_local(ip.parse().unwrap()), local, "{ip}");
        }
    }

    #[test]
    fn names_cant_pretend() {
        assert_eq!(tidy(" photo\u{202e}gpj.exe\n"), "photogpj.exe");
        assert_eq!(tidy("Sam’s\u{200b} iPhone"), "Sam’s iPhone");
        assert_eq!(tidy("👩‍💻 الهاتف"), "👩‍💻 الهاتف");
    }
}
