//! Asks for the password or recovery key on the screen, for `innos-diskd unlock`.
//!
//! Prints `password …` or `recovery …` for each try, and reads `wrong …` or `done` back.

#[cfg(target_os = "linux")]
mod ask;

#[cfg(target_os = "linux")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["reset"] => {
            innos_unlock::tty::reset();
            return;
        }
        ["password", layout] => ask::run(true, layout),
        ["recovery", layout] => ask::run(false, layout),
        _ => Err(std::io::Error::other("usage: innos-unlock password|recovery LAYOUT, or innos-unlock reset")),
    };
    if let Err(e) = result {
        innos_unlock::tty::reset();
        eprintln!("innos: the unlock screen stopped: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("innos-unlock only runs on Linux");
    std::process::exit(1);
}
