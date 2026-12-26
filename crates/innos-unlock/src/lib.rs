pub mod keys;
pub mod paint;
#[cfg(target_os = "linux")]
pub mod pointer;
#[cfg(target_os = "linux")]
pub mod screen;
#[cfg(target_os = "linux")]
pub mod tty;
pub mod view;
mod words;
