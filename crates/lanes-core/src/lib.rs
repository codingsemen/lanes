//! Platform-independent basics of Lanes: brand, settings, persistence, logging, display geometry.

pub mod brand;
pub mod geometry;
pub mod logging;
pub mod settings;
pub mod store;

#[cfg(test)]
pub(crate) mod testutil;
