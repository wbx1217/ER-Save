//! GraceVault single-shell app library. Exposes the headless controller
//! (`model`), design tokens (`theme`), icon assets (`assets`), Windows helpers
//! (`platform`, `b5_platform`), and desktop integration (`desktop`) so both the
//! binary and headless controller tests share a single compiled copy.

pub mod assets;
pub mod b5_platform;
pub mod desktop;
pub mod model;
pub mod platform;
pub mod theme;
