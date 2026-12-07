use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
};

use serde_json::Value;

const SOCKET: &str = "/run/innos/installer.sock";

pub fn ask(request: &Value) -> Result<Value, String> {
    let stream = UnixStream::connect(SOCKET).map_err(|e| format!("installer: {e}"))?;
    writeln!(&stream, "{request}").map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).map_err(|e| e.to_string())?;
    let mut reply: Value = serde_json::from_str(&line).map_err(|e| format!("installer: {e}"))?;
    match reply["error"].as_str() {
        Some(error) => Err(error.to_owned()),
        None => Ok(reply["ok"].take()),
    }
}
