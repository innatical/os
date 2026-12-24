//! An app that's opened again while it runs, like by a link, starts in the space it already has. Two
//! copies in spaces of their own would share their files without being able to find each other.

use std::{
    fs::{self, DirBuilder, File},
    io::{self, BufRead, BufReader, Write},
    os::unix::{
        fs::DirBuilderExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

const FOLDER: &str = "/run/innos-confined";
/// How long an app that has just ended gets to finish.
const ENDING: Duration = Duration::from_secs(20);

/// Held for as long as the app runs, so others can hand it what it's opened with.
pub struct Place {
    _lock: File,
    pub listener: UnixListener,
}

/// Nothing if the app was running, and has been given `args`.
pub fn place(uid: u32, id: &str, args: &[String]) -> io::Result<Option<Place>> {
    if let Err(error) = DirBuilder::new().mode(0o700).create(FOLDER)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    place_in(Path::new(FOLDER), &format!("{uid}/{id}"), args)
}

fn place_in(folder: &Path, app: &str, args: &[String]) -> io::Result<Option<Place>> {
    // A socket's path can't be as long as an ID.
    let hash = Sha256::digest(app.as_bytes());
    let name: String = hash[..20].iter().map(|b| format!("{b:02x}")).collect();
    let (lock, socket) = (folder.join(format!("{name}.lock")), folder.join(name));
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock)?;
    let since = Instant::now();
    loop {
        if lock.try_lock().is_ok() {
            if let Err(error) = fs::remove_file(&socket)
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(error);
            }
            let listener = UnixListener::bind(&socket)?;
            return Ok(Some(Place {
                _lock: lock,
                listener,
            }));
        }
        if UnixStream::connect(&socket).is_ok_and(|running| give(running, args).is_ok()) {
            return Ok(None);
        }
        if since.elapsed() > ENDING {
            return Err(io::Error::other("it's still closing. Try again in a moment"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn give(running: UnixStream, args: &[String]) -> io::Result<()> {
    let mut line = serde_json::to_vec(args)?;
    line.push(b'\n');
    (&running).write_all(&line)?;
    match BufReader::new(running).read_line(&mut String::new())? {
        0 => Err(io::ErrorKind::UnexpectedEof.into()),
        _ => Ok(()),
    }
}

/// Passes on what the app was opened with again to whoever looks after its processes.
pub fn pass_on(listener: &UnixListener, mut init: &UnixStream) -> io::Result<()> {
    let (from, _) = listener.accept()?;
    from.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut line = String::new();
    BufReader::new(&from).read_line(&mut line)?;
    if !line.ends_with('\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    init.write_all(line.as_bytes())?;
    (&from).write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_start_gets_a_place() {
        let folder = std::env::temp_dir().join(format!("innos-again-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let first = place_in(&folder, "1000/acme", &[]).unwrap().unwrap();
        assert!(place_in(&folder, "1001/acme", &[]).unwrap().is_some());
        let (ours, theirs) = UnixStream::pair().unwrap();
        let again = std::thread::spawn({
            let folder = folder.clone();
            move || place_in(&folder, "1000/acme", &["acme:hi".to_owned()]).unwrap().is_none()
        });
        pass_on(&first.listener, &ours).unwrap();
        assert!(again.join().unwrap());
        let mut line = String::new();
        BufReader::new(theirs).read_line(&mut line).unwrap();
        assert_eq!(line, "[\"acme:hi\"]\n");
        drop(first);
        assert!(place_in(&folder, "1000/acme", &[]).unwrap().is_some());
        fs::remove_dir_all(folder).unwrap();
    }
}
