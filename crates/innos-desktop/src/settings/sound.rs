use std::{
    io::ErrorKind,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

use innos_desktop_protocol::{Sound, SoundDevice, SoundLevel};

const SINK: &str = "@DEFAULT_AUDIO_SINK@";
const SOURCE: &str = "@DEFAULT_AUDIO_SOURCE@";
const LOUDEST: f32 = 1.5;
const TIMEOUT: Duration = Duration::from_secs(3);

enum Failure {
    Unavailable,
    Error(String),
}

impl From<Failure> for String {
    fn from(failure: Failure) -> String {
        match failure {
            Failure::Unavailable => "sound isn't available".into(),
            Failure::Error(error) => error,
        }
    }
}

fn wpctl(args: &[&str]) -> Result<String, Failure> {
    let child = Command::new("wpctl").args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let child = match child {
        Ok(child) => child,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(Failure::Unavailable),
        Err(e) => return Err(Failure::Error(format!("couldn't run wpctl: {e}"))),
    };
    let pid = child.id() as libc::pid_t;
    let (done, finished) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if finished.recv_timeout(TIMEOUT) == Err(mpsc::RecvTimeoutError::Timeout) {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    });
    let output = child.wait_with_output();
    let _ = done.send(());
    let output = output.map_err(|e| Failure::Error(format!("wpctl: {e}")))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        tracing::debug!(?args, %error, "wpctl failed");
        if error.contains("connect") || output.stdout.is_empty() && error.is_empty() {
            return Err(Failure::Unavailable);
        }
        return Err(Failure::Error(if error.is_empty() { "wpctl failed".into() } else { error }));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn get() -> Sound {
    let status = match wpctl(&["status"]) {
        Ok(status) => status,
        Err(Failure::Unavailable) => return Sound::default(),
        Err(Failure::Error(error)) => {
            tracing::warn!(%error, "couldn't read the sound status");
            return Sound::default();
        }
    };
    let (outputs, inputs) = parse_status(&status);
    let level = |node| wpctl(&["get-volume", node]).ok().and_then(|text| parse_volume(&text));
    let output = level(SINK);
    Sound {
        available: true,
        volume: output.map_or(0.0, |l| l.volume),
        muted: output.is_some_and(|l| l.muted),
        outputs,
        input: if inputs.is_empty() { None } else { level(SOURCE) },
        inputs,
    }
}

pub struct Change {
    pub volume: Option<f32>,
    pub muted: Option<bool>,
    pub output: Option<u32>,
    pub input_volume: Option<f32>,
    pub input_muted: Option<bool>,
    pub input: Option<u32>,
}

pub fn set(change: Change) -> Result<(), String> {
    let run = |args: &[&str]| wpctl(args).map(drop).map_err(String::from);
    for id in [change.output, change.input].into_iter().flatten() {
        run(&["set-default", &id.to_string()])?;
    }
    for (node, volume, muted) in [(SINK, change.volume, change.muted), (SOURCE, change.input_volume, change.input_muted)] {
        if let Some(volume) = volume {
            if !volume.is_finite() {
                return Err("that isn't a volume".into());
            }
            run(&["set-volume", node, &format!("{:.3}", volume.clamp(0.0, LOUDEST))])?;
        }
        if let Some(muted) = muted {
            run(&["set-mute", node, if muted { "1" } else { "0" }])?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum List {
    Sinks,
    Sources,
}

pub fn parse_status(text: &str) -> (Vec<SoundDevice>, Vec<SoundDevice>) {
    let (mut sinks, mut sources) = (Vec::new(), Vec::new());
    let mut audio = false;
    let mut list = None;
    for line in text.lines() {
        if line.starts_with(|c: char| !c.is_whitespace() && !"│├└".contains(c)) {
            audio = line.trim() == "Audio";
            list = None;
            continue;
        }
        let body = line.trim_start_matches(|c: char| c.is_whitespace() || c == '│');
        if let Some(head) = body.strip_prefix("├─").or_else(|| body.strip_prefix("└─")) {
            list = match head.trim() {
                "Sinks:" => Some(List::Sinks),
                "Sources:" => Some(List::Sources),
                _ => None,
            };
            continue;
        }
        let Some(list) = list.filter(|_| audio) else { continue };
        let (default, rest) = match body.strip_prefix('*') {
            Some(rest) => (true, rest.trim_start()),
            None => (false, body),
        };
        let Some((id, rest)) = rest.split_once(". ") else { continue };
        let Ok(id) = id.trim().parse() else { continue };
        let name = rest.rfind("[vol:").map_or(rest, |end| &rest[..end]).trim();
        if name.is_empty() {
            continue;
        }
        let device = SoundDevice { id, name: name.to_owned(), default };
        match list {
            List::Sinks => sinks.push(device),
            List::Sources => sources.push(device),
        }
    }
    (sinks, sources)
}

pub fn parse_volume(text: &str) -> Option<SoundLevel> {
    let rest = text.trim().strip_prefix("Volume:")?.trim();
    let volume = rest.split_whitespace().next()?.parse().ok()?;
    Some(SoundLevel { volume, muted: rest.contains("[MUTED]") })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = "PipeWire 'pipewire-0' [1.2.7, demo@innatical, cookie:3288371851]
 └─ Clients:
        33. WirePlumber                         [1.2.7, demo@innatical, pid:1021]
        47. wpctl                               [1.2.7, demo@innatical, pid:1460]

Audio
 ├─ Devices:
 │      42. Built-in Audio                      [alsa]
 │      43. HDA NVidia                          [alsa]
 │
 ├─ Sinks:
 │      50. HDA NVidia Digital Stereo (HDMI)    [vol: 1.00 MUTED]
 │  *   51. Built-in Audio Analog Stereo        [vol: 0.40]
 │
 ├─ Sources:
 │  *   52. Built-in Audio Analog Stereo [Mic]  [vol: 0.85]
 │
 ├─ Filters:
 │
 └─ Streams:
        60. Firefox
             61. output_FL       > Built-in Audio Analog Stereo:playback_FL\t[active]
             62. output_FR       > Built-in Audio Analog Stereo:playback_FR\t[active]

Video
 ├─ Devices:
 │      44. Integrated Camera                   [v4l2]
 │
 ├─ Sinks:
 │
 ├─ Sources:
 │  *   53. Integrated Camera (V4L2)
 │
 └─ Streams:

Settings
 └─ Default Configured Devices:
         0. Audio/Sink    alsa_output.pci-0000_00_1f.3.analog-stereo
";

    #[test]
    fn reads_audio_sinks_and_sources() {
        let (sinks, sources) = parse_status(STATUS);
        assert_eq!(
            sinks,
            [
                SoundDevice { id: 50, name: "HDA NVidia Digital Stereo (HDMI)".into(), default: false },
                SoundDevice { id: 51, name: "Built-in Audio Analog Stereo".into(), default: true },
            ]
        );
        assert_eq!(sources, [SoundDevice { id: 52, name: "Built-in Audio Analog Stereo [Mic]".into(), default: true }]);
    }

    #[test]
    fn reads_volumes() {
        assert_eq!(parse_volume("Volume: 0.40\n"), Some(SoundLevel { volume: 0.4, muted: false }));
        assert_eq!(parse_volume("Volume: 1.25 [MUTED]\n"), Some(SoundLevel { volume: 1.25, muted: true }));
        assert_eq!(parse_volume("Could not connect"), None);
    }
}
