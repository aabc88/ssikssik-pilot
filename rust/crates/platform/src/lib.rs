//! The few C calls shared by several processes that std, rustix and nix do not
//! wrap. Callers stay free of unsafe code.
pub mod number;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod scheduler;
