//! opaline-studio — the shared machinery of the studio products
//! (opendesign, opengame): projects on disk, gallery registries, the
//! preview server, and the verification harness. Domain logic lives in
//! opaline-design and opaline-game; this crate is the chassis both ride.

pub mod live;
pub mod preview;
pub mod project;
pub mod registry;
pub mod verify;
