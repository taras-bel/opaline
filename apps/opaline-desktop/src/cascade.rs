//! Cascade data preparation — split from widgets.rs because the installer
//! #[path]-includes widgets and must NOT drag opaline-core/opaline-providers
//! into a crate whose whole design is embedding their binaries. The picker
//! machinery itself is dependency-free and stays in widgets.

use crate::widgets::CascadeProvider;

/// Group one provider entry's models by cost class, alphabetical inside
/// each group so families cluster. Empty providers yield both vecs empty
/// and the picker skips them.
pub fn cascade_group(p: &opaline_core::config::ProviderEntry) -> CascadeProvider {
    let mut free: Vec<String> = Vec::new();
    let mut paid: Vec<String> = Vec::new();
    for m in &p.models {
        if p.cost_class_of(m) == opaline_providers::pricing::CostClass::Free {
            free.push(m.clone());
        } else {
            paid.push(m.clone());
        }
    }
    free.sort();
    paid.sort();
    CascadeProvider { id: p.id.clone(), free, paid }
}
