//! Lets paired phones lock this computer, share its clipboard and send it files, over the local network.

pub mod desktop;
mod files;
mod hub;
mod machine;

pub use hub::run;
pub use machine::downloads;
