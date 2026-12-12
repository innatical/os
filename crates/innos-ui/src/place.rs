use std::sync::atomic::{AtomicBool, Ordering};

static DESKTOP: AtomicBool = AtomicBool::new(false);

pub fn remember(status: &api::Status) {
    DESKTOP.store(!status.server, Ordering::Relaxed);
}

pub fn desktop() -> bool {
    DESKTOP.load(Ordering::Relaxed)
}

pub fn pick(server: &'static str, desktop: &'static str) -> &'static str {
    if self::desktop() { desktop } else { server }
}
