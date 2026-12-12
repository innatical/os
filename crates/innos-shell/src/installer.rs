use std::{
    io::{BufRead, BufReader, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::{Mutex, OnceLock},
};

use serde_json::Value;

static PASSED: OnceLock<Mutex<BufReader<UnixStream>>> = OnceLock::new();

pub fn use_passed(fd: Option<OwnedFd>) {
    if let Some(fd) = fd {
        let _ = PASSED.set(Mutex::new(BufReader::new(UnixStream::from(fd))));
    }
}

pub fn ask(request: &Value) -> Result<Value, String> {
    let passed = PASSED.get().ok_or("the installer isn't available in this session")?;
    let mut stream = passed.lock().unwrap_or_else(|e| e.into_inner());
    writeln!(stream.get_ref(), "{request}").map_err(|e| format!("installer: {e}"))?;
    let mut line = String::new();
    match stream.read_line(&mut line) {
        Ok(0) => return Err("the installer closed its connection".into()),
        Ok(_) => {}
        Err(e) => return Err(format!("installer: {e}")),
    }
    let mut reply: Value = serde_json::from_str(&line).map_err(|e| format!("installer: {e}"))?;
    match reply["error"].as_str() {
        Some(error) => Err(error.to_owned()),
        None => Ok(reply["ok"].take()),
    }
}
