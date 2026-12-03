//! The machine's one network adapter, whichever bus found it.
//!
//! The slot itself is a `static` in [`super::virtio::net`], where the virtio
//! probe and the MMIO transport both publish; this module is the neutral name
//! for it so that a driver which is *not* virtio - [`super::e1000`] - can hand
//! its card over without importing a module named after another transport. The
//! stack above asks this module, and `net::init` is handed whatever the boot
//! found.
pub use super::virtio::net::{device, install};
