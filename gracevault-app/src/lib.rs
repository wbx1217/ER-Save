//! GraceVault Batch 2 single-shell app. The library exposes the headless
//! controller (`model`), design tokens (`theme`) and Windows helpers (`platform`)
//! so controller tests can run without launching a GPUI window.

pub mod model;
pub mod platform;
pub mod theme;
pub mod desktop;
pub mod b5_platform;
