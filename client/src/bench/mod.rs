//! `mrsbench` - one speed benchmark for the whole client pipeline.
//!
//! The pieces, and why each exists:
//!
//! | module | what it is for |
//! |---|---|
//! | [`stats`] | percentiles, spread, and the verdict on whether a run is quotable |
//! | [`machine`] | what machine the numbers came from, and how busy it was |
//! | [`input`] | captures, the three wire formats, and keeping them apart |
//! | [`decode`] | openh264 split into stages, edge264 split into stages, and the check that the split is real |
//! | [`present`] | the blit, and an honest label for what it measured on this machine |
//! | [`pipeline`] | the client's read/scan/dispatch/depth-1/present structure over a socket |
//! | [`sustained`] | long runs, per-second windows, and drift |
//! | [`sweep`] | one thing at a time, with repeats, and the spread between them |
//! | [`report`] | the table and the JSON |
//! | [`gen`] | deriving a capture at another resolution, reproducibly |
//! | [`json`] | a small writer, so no dependency is added for braces |
//!
//! The rule the whole thing is built around: **never report a number you did
//! not measure, and never report one without saying what would make it
//! untrustworthy.** That project has already had to retract a loss theory, a
//! swap-cost comment, a frame-rate claim and a decoder swap, and every one of
//! them failed the same way - a confident number from a run that could not
//! support it.

pub mod decode;
pub mod gen;
pub mod input;
pub mod json;
pub mod machine;
pub mod pipeline;
pub mod present;
pub mod report;
pub mod stats;
pub mod stages;
pub mod sustained;
pub mod sweep;
