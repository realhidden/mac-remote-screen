//! Library surface for `mrs-client`.
//!
//! The binary is the product, but the decoder and its timing counters are
//! worth reaching from outside it: `e264check` and `decbench` are how the
//! backend was debugged, and being unable to run a decoder against a captured
//! stream on a workstation - rather than on the appliance, over a link that
//! loses three packets in four - is what made the edge264 integration take so
//! long to get right.
//!
//! `source` and `display` are deliberately not re-exported: they pull in the
//! whole async runtime and the wsdisplay bindings, and nothing here needs
//! them.

pub mod atomic64;
pub mod decoder;
pub mod timing;
