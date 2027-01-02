//! opaline-model3d: model recipes and GLB generation — the game studio's
//! geometry source (GAME-STUDIO.md §6). A model is stored as a recipe
//! (`opaline-model/v1`): primitives with transforms, arrays and `{param}`
//! variations — never vertices. The generated GLB carries one node per
//! part with named material slots, which is the stable surface the
//! GameObject's materials map and Pulsar's import bindings key on.

pub mod fracture;
pub mod mesh;
pub mod recipe;

pub use fracture::{fracture_box, is_watertight, mesh_volume, Preset};
pub use mesh::{box_mesh, cylinder_mesh, sphere_mesh, world_extent, write_glb, write_glb_parts, Mesh, Part};
pub use recipe::{ModelRecipe, MODEL_FORMAT};
