//! The download page every Lanes on Windows serves on the local network.
//!
//! Open `http://<this PC>:47800` on another PC or a Mac. It offers this exact build, plus the Mac
//! app when `Lanes-macOS.zip` sits next to the program, each with a one-line installer
//! (PowerShell / Terminal). Fetched that way the download carries no "from the internet" flag, so
//! SmartScreen and Gatekeeper don't block the unsigned app; the page explains the manual route too.

pub mod page;
pub mod server;

pub use server::PageInfo;
