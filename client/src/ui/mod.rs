//! The standby screen: what the appliance shows when it is not showing a Mac.
//!
//! Black background at the panel's native size, the machine's name in large
//! type, an info box, WiFi controls, a very light burn-in guard, and a
//! five-minute blanking timer that turns the panel off.

pub mod boot;
pub mod canvas;
pub mod demo;
pub mod install;
pub mod sprite;
pub mod keycap;
pub mod keymap;
pub mod names;
pub mod standby;
pub mod sysinfo;
pub mod tailscale;
pub mod update;
pub mod roam;
pub mod wifi;
