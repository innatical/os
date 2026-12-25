//! Icons for the home screen that open nothing: Notes, and apps innaticalOS doesn't have yet.

use serde_json::{Value, json};

const NAMES: [&str; 7] = ["Notes", "Calendar", "Clock", "Calculator", "Weather", "Photos", "Mail"];

pub fn all() -> Value {
    NAMES.iter().map(|name| json!({ "id": name.to_lowercase(), "name": name, "version": "1.0", "builtin": true })).collect()
}
