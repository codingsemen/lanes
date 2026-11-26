//! Inviting another PC: a download page every running Lanes serves on the local network.
//!
//! Open `http://<this PC>:47800` on the new PC (or run the PowerShell one-liner the page shows)
//! and it gets this exact build, stamped with where it came from. On first start the new copy
//! asks that PC directly, so the two find each other even where broadcasts don't get through.

pub mod overlay;
pub mod page;
pub mod server;

pub use overlay::Origin;
pub use server::PageInfo;

/// Where this copy of Lanes was downloaded from, if it was handed out by another PC.
pub fn own_origin() -> Option<Origin> {
    let exe = std::env::current_exe().ok()?;
    overlay::read_file(&exe)
}
