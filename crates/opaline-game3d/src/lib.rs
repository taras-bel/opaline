//! Game3d studio: Pulsar-Native, the Craft tools and Rapier inside opaline.
//!
//! The design contract lives in `docs/GAME-STUDIO.md` — read it before
//! changing this crate. Engines stay external processes controlled over
//! MCP; this crate holds resolution, supervision and the typed clients.

pub mod client;
pub mod craft;
pub mod endpoint;
pub mod execute;
pub mod gpu;
pub mod install;
#[cfg(feature = "rapier")]
pub mod lab;
pub mod object;
pub mod pipeline;
pub mod project;
pub mod resolve;
pub mod scene;
pub mod studio;
pub mod supervise;
pub mod vork;
