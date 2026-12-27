//! Small shared pieces of the visual language: the mark, status dots,
//! section labels, icon buttons, chips. Everything reads the tokens, so a
//! view composed of these works in both appearances without branching.

use crate::theme::tokens;
use cpui::{Bitmap, Color, ColorStop, GradientShape, IconName, Rect, Ui};
use std::cell::RefCell;
use std::collections::HashMap;

/// The opal mark: a rounded gem with the three-stop gradient and a soft
/// highlight. Drawn, not shipped as an image — it scales and follows the
/// appearance like the rest of the interface.
pub fn logo(ui: &mut Ui<'_>, size: f32) {
    let tk = tokens(ui);
    ui.canvas(size, size).paint(move |p| {
        let r = Rect::new(0.0, 0.0, size, size);
        let stops = [
            ColorStop::new(tk.opal[0], 0.0),
            ColorStop::new(tk.opal[1], 0.55),
            ColorStop::new(tk.opal[2], 1.0),
        ];
        p.fill_gradient(r, size * 0.3, GradientShape::Linear(135.0), &stops);
        let shine = [
            ColorStop::new(Color::hex(0xffffff).alpha(0.38), 0.0),
            ColorStop::new(Color::hex(0xffffff).alpha(0.0), 1.0),
        ];
        let inner = Rect::new(size * 0.18, size * 0.14, size * 0.64, size * 0.42);
        p.fill_gradient(inner, size * 0.2, GradientShape::Linear(180.0), &shine);
    });
}

/// What a status dot shows. Running is a ring (work in motion), the rest
/// are filled dots; Idle is a hollow faint ring so rows keep alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dot {
    Idle,
    Running,
    NeedsInput,
    Unread,
    Error,
    Done,
}

impl Dot {
    fn color(self, ui: &Ui<'_>) -> Color {
        let tk = tokens(ui);
        match self {
            Dot::Idle => tk.faint,
            Dot::Running => tk.accent,
            Dot::NeedsInput => tk.warning,
            Dot::Unread => tk.info,
            Dot::Error => tk.danger,
            Dot::Done => tk.success,
        }
    }
}

thread_local! {
    static DOTS: RefCell<HashMap<(Dot, u32), Bitmap>> = RefCell::new(HashMap::new());
}

/// A status dot as an icon bitmap — the form `sidebar_item` and buttons
/// accept as their icon, so status rides inside the native, accessible,
/// keyboard-navigable row instead of beside it. Cached per (kind, color):
/// building a bitmap per frame would be the allocation cpui's idle budget
/// exists to avoid.
pub fn dot_bitmap(ui: &Ui<'_>, dot: Dot) -> Bitmap {
    let color = dot.color(ui);
    let key = (dot, color_key(color));
    DOTS.with(|cache| {
        cache
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| render_dot(dot, color))
            .clone()
    })
}

fn rgba8(c: Color) -> [u8; 4] {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [q(c.r), q(c.g), q(c.b), q(c.a)]
}

fn color_key(c: Color) -> u32 {
    u32::from_be_bytes(rgba8(c))
}

fn render_dot(dot: Dot, color: Color) -> Bitmap {
    // 48px source for a 16px slot: sharp at 3x scale factors.
    const N: usize = 48;
    let [r, g, b, a] = rgba8(color);
    let c = N as f32 / 2.0;
    let (outer, inner) = match dot {
        Dot::Running => (9.5, 5.5),
        Dot::Idle => (7.0, 4.6),
        _ => (7.5, 0.0),
    };
    let mut px = vec![0u8; N * N * 4];
    for y in 0..N {
        for x in 0..N {
            let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
            // Analytic coverage: 1px feather on both edges.
            let cov_out = (outer + 0.5 - d).clamp(0.0, 1.0);
            let cov_in = if inner > 0.0 { (d - inner + 0.5).clamp(0.0, 1.0) } else { 1.0 };
            let cov = cov_out * cov_in;
            if cov > 0.0 {
                let i = (y * N + x) * 4;
                px[i] = r;
                px[i + 1] = g;
                px[i + 2] = b;
                px[i + 3] = (a as f32 * cov) as u8;
            }
        }
    }
    Bitmap::from_rgba(N as u32, N as u32, px).expect("dot bitmap dimensions are valid")
}

/// A small uppercase group label — the quiet structure of lists.
pub fn section_label(ui: &mut Ui<'_>, text: &str) {
    let tk = tokens(ui);
    ui.row().w_fill().px(10).pt(14).pb(4).items_center().children(|ui| {
        ui.text(text.to_uppercase())
            .text_size(11)
            .font_semibold()
            .letter_spacing(0.6)
            .text_color(tk.faint);
    });
}

/// A ghost icon button with a tooltip; `label` is also its accessible name.
pub fn icon_button(ui: &mut Ui<'_>, icon: IconName, label: &str) -> bool {
    ui.button(label).icon(icon).icon_only().ghost().small().tooltip(label).clicked()
}

/// A rounded tag: muted fill, optional colored text.
pub fn chip(ui: &mut Ui<'_>, text: &str, color: Option<Color>) {
    let t = ui.theme();
    let tk = tokens(ui);
    let fg = color.unwrap_or(t.muted_foreground);
    let bg = color.map(|c| c.alpha(0.13)).unwrap_or(tk.hover);
    ui.row().px(8).py(2).rounded(999).bg(bg).items_center().children(|ui| {
        ui.text(text).text_size(12).font_medium().text_color(fg);
    });
}

/// A chip with an icon in front — branch names, counts with meaning.
pub fn icon_chip(ui: &mut Ui<'_>, icon: IconName, text: &str, color: Option<Color>) {
    let t = ui.theme();
    let tk = tokens(ui);
    let fg = color.unwrap_or(t.muted_foreground);
    let bg = color.map(|c| c.alpha(0.13)).unwrap_or(tk.hover);
    ui.row().px(8).py(2).gap(5).rounded(999).bg(bg).items_center().children(|ui| {
        ui.icon(icon).size(13).text_color(fg);
        ui.text(text).text_size(12).font_medium().text_color(fg);
    });
}

/// Relative time for list rows: "сейчас", "5 мин", "3 ч", "2 дн", then a date.
pub fn relative_time(epoch_ms: i64, now_ms: i64) -> String {
    if epoch_ms <= 0 {
        return String::new();
    }
    let secs = (now_ms - epoch_ms).max(0) / 1000;
    match secs {
        0..=59 => "сейчас".into(),
        60..=3599 => format!("{} мин", secs / 60),
        3600..=86_399 => format!("{} ч", secs / 3600),
        86_400..=604_799 => format!("{} дн", secs / 86_400),
        _ => format!("{} нед", secs / 604_800),
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_time_buckets() {
        let now = 10_000_000_000;
        assert_eq!(relative_time(now - 5_000, now), "сейчас");
        assert_eq!(relative_time(now - 5 * 60_000, now), "5 мин");
        assert_eq!(relative_time(now - 3 * 3_600_000, now), "3 ч");
        assert_eq!(relative_time(now - 2 * 86_400_000, now), "2 дн");
        assert_eq!(relative_time(0, now), "", "unknown time renders nothing, not 'epoch'");
    }
}

/// One provider's models pre-grouped for the cascade: data preparation
/// happens once outside the frame loop, the picker itself only declares.
pub struct CascadeProvider {
    pub id: String,
    pub free: Vec<String>,
    pub paid: Vec<String>,
}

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

/// The cascading provider→model picker: trigger shows the current
/// selection, the popover opens with a filter input on top. Empty query
/// browses the cascade — provider rows, each opening its models in a
/// submenu beside, free block first then paid, the user's exact visual.
/// A typed query flattens the world: matching models of every provider
/// as direct rows — at 300+ catalogs typing two letters is the only
/// navigation that scales, the cascade is for browsing.
///
/// cpui's machinery does the heavy lifting and the docs promise it: a
/// popover keeps the input's focus while typing, submenus belong in
/// popovers, a menu_item click closes the chain. The query lives in
/// ui-local state keyed by the aria label — distinct per picker, so
/// several pickers (the orchestration modes need two) coexist.
///
/// Returns the picked (provider, model) pair on a click inside.
pub fn cascade_model_picker(
    ui: &mut Ui<'_>,
    groups: &[CascadeProvider],
    trigger_label: &str,
    width: impl Into<cpui::Sizing> + Copy,
    aria_label: &str,
) -> Option<(String, String)> {
    let mut picked: Option<(String, String)> = None;
    // cpui buttons paint their text at natural width — nothing clips it —
    // so a long model id would bleed over the neighbouring controls (the
    // width_720 snapshot caught exactly this). The trigger therefore
    // truncates to a budget derived from its own fixed width: icon plus
    // padding cost ~40px, small-font latin/cyrillic averages ~7px a char.
    // Crude typography, honest pixels — the full id is one popover away.
    let px = match width.into() {
        cpui::Sizing::Fixed(px) => px,
        _ => 200.0,
    };
    let budget = ((px - 40.0) / 7.0).max(8.0) as usize;
    let trigger_label = crate::transcript::truncate(trigger_label, budget);
    let trigger = ui
        .button(trigger_label)
        .icon(IconName::ChevronDown)
        .small()
        .outline()
        .w(width)
        .aria_label(aria_label)
        .response();
    let state_key = ("cascade-filter", aria_label);
    ui.popover(&trigger).children(|ui| {
        // The filter input, focused when the popover opens — the user
        // types the moment the panel appears, no click first. The state
        // dance: clone the query out of ui-local, edit the copy through
        // the input's binding, write it back — local_mut's closure sees
        // the value only, not the ui.
        let mut query: String = ui.local(state_key, String::new);
        let submitted = ui
            .text_input(&mut query)
            .placeholder("Фильтр…")
            .small()
            .w_fill()
            .autofocus()
            .submitted();
        ui.local_mut(state_key, String::new, |slot| *slot = query.clone());
        let needle = query.trim().to_lowercase();
        ui.separator();

        if needle.is_empty() {
            // Browse mode: the cascade. Providers as rows, models in the
            // submenu — free block first, then paid, labels only when
            // both groups exist.
            for group in groups {
                if group.free.is_empty() && group.paid.is_empty() {
                    continue;
                }
                ui.submenu(&group.id).children(|ui| {
                    let both = !group.free.is_empty() && !group.paid.is_empty();
                    if both {
                        ui.menu_label("Бесплатные");
                    }
                    for m in &group.free {
                        if ui.menu_item(m).clicked() {
                            picked = Some((group.id.clone(), m.clone()));
                        }
                    }
                    if both {
                        ui.menu_separator();
                        ui.menu_label("Платные");
                    }
                    for m in &group.paid {
                        if ui.menu_item(m).clicked() {
                            picked = Some((group.id.clone(), m.clone()));
                        }
                    }
                });
            }
        } else {
            // Filter mode: flat rows across all providers, labeled
            // provider/model — the provider prefix is the grouping.
            let mut matches: Vec<(&str, &str)> = Vec::new();
            for group in groups {
                for m in group.free.iter().chain(group.paid.iter()) {
                    if m.to_lowercase().contains(&needle) || group.id.to_lowercase().contains(&needle) {
                        matches.push((group.id.as_str(), m.as_str()));
                    }
                }
            }
            matches.sort();
            if matches.is_empty() {
                ui.menu_label("Ничего не найдено");
            }
            // Type-then-Enter is the interaction the filter exists for:
            // submission picks the first row exactly as a click would.
            if submitted && picked.is_none() {
                if let Some(&(provider, model)) = matches.first() {
                    picked = Some((provider.to_string(), model.to_string()));
                    ui.close_popover();
                }
            }
            for (provider, model) in matches {
                let label = format!("{provider}/{model}");
                if ui.menu_item(&label).clicked() {
                    picked = Some((provider.to_string(), model.to_string()));
                }
            }
        }
    });
    picked
}
