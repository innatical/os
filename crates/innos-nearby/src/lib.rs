//! How a computer and the phones paired with it talk on the local network: TLS 1.3 where each side is known
//! by its key alone, and the few things a phone can ask for. The iPhone app uses it too.

mod code;
mod keys;
mod limits;
mod link;
mod words;

pub use code::Code;
pub use keys::{Identity, PublicKey};
pub use limits::{is_local, tidy};
pub use link::{Door, Link, PATIENCE, connect};
pub use words::{Ask, Battery, Computer, Refusal, Told};

/// What computers announce themselves as on the local network, each named by its key's [`PublicKey::id`].
pub const SERVICE: &str = "_innos._tcp";

/// The longest text that can be copied from one to the other.
pub const MOST_TEXT: usize = 256 << 10;

/// How often a computer says it's still there.
pub const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(20);
