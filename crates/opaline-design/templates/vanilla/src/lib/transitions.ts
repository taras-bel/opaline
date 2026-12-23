// Hard page transitions — the studio's motion contract, one implementation
// every stack shares. The design system's DESIGN.md decides the style
// (Onyx cuts, Terra rises); this module only guarantees the mechanical
// parts: one API, reduced-motion honored everywhere.
export type TransitionMode = "cut" | "wipe" | "rise";

export function navigateWithTransition(update: () => void, mode: TransitionMode = "cut"): void {
  const doc = document as Document & {
    startViewTransition?: (cb: () => void) => unknown;
  };
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (reduced || typeof doc.startViewTransition !== "function") {
    update();
    return;
  }
  if (mode !== "cut") {
    document.documentElement.dataset.transition = mode;
  }
  doc.startViewTransition(update);
}
