//! Explicit document actions. They never become automatic rename or watched folder routes.
pub mod actions;
#[cfg(all(windows, target_arch = "x86_64"))]
pub mod reader;
#[cfg(all(windows, target_arch = "x86_64"))]
mod tools;
