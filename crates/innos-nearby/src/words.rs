use serde::{Deserialize, Serialize};

/// What a phone asks a computer. A phone that isn't paired can only ask to be.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum Ask {
    /// With the secret from the code on the computer's screen. Answered with [`Told::Done`].
    Pair {
        secret: String,
        name: String,
    },
    /// Answered with a [`Told::Computer`] now, whenever it changes and every [`crate::HEARTBEAT`].
    Watch,
    Lock,
    /// Puts text on the computer's clipboard.
    Copy {
        text: String,
    },
    /// Answered with a [`Told::Copied`].
    Copied,
    /// Answered with [`Told::Ready`], then the file's bytes follow, then [`Told::Saved`].
    File {
        name: String,
        size: u64,
    },
    /// Unpairs the phone that asks.
    Forget,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "told", rename_all = "snake_case")]
pub enum Told {
    Done,
    Ready,
    Computer(Computer),
    /// The last text copied on the computer, if that's what was copied last.
    Copied {
        text: Option<String>,
    },
    /// The name the file got in Downloads.
    Saved {
        name: String,
    },
    No {
        why: Refusal,
    },
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Computer {
    pub name: String,
    pub locked: bool,
    #[serde(default)]
    pub battery: Option<Battery>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    NotPaired,
    /// The code was used already, or its page was closed.
    OldCode,
    Locked,
    TooBig,
    Failed,
    /// The computer is asking its owner whether this phone can do that.
    Asking,
    /// The computer's owner doesn't let this phone do that.
    NotAllowed,
    /// The computer couldn't check for too long whether this phone is still on the innaticalID.
    Unchecked,
    /// Something a newer version asked for, or a newer reason.
    #[serde(other)]
    Unknown,
}
