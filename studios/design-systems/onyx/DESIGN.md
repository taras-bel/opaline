# Onyx — design prose for agents

## Theme

Onyx is decisive engineering. Near-black planes, bone-white type, one
acid yellow-green accent that marks THE decision on every screen. If a
page needs two accents, the design is wrong — split it into two pages.

## Color

The accent is a scalpel: one element per view gets it — the primary
button, the active row, the current step. Everything else is bone on
obsidian, graded through `--surface`, `--fg-2`, `--muted`. Never tint
surfaces toward the accent; the acid color stays pure or it stops
reading as a signal.

## Typography

Display is heavy and tight — uppercase for section heads, huge steps
between levels (`--text-xl` at 3.5rem exists to be used). Body is quiet
and wide-spaced. Two weights carry the whole system: the heaviest for
display, the regular for everything else. Italic does not exist in Onyx.

## Spacing and geometry

Zero radius — every corner is a corner. The 8px rhythm governs padding
and gaps; large sections breathe at `--space-8`. The container is wide
(1080px) because Onyx pages are stages, not columns.

## Components

- `.btn` — the acid block: `--accent` fill, `--accent-on` text, uppercase,
  no radius. One per view.
- `.btn-ghost` — outlined in `--border`, bone text, for every secondary
  action.
- `.panel` — `--surface` plane, 1px `--border`, used to CHUNK content,
  never to decorate.
- `.tag` — small uppercase label in `--muted` for metadata.
- `.notice-*` — semantic banners; on dark, `--success`/`--danger` text on
  a surface plane, left-aligned, no icons required.

## Motion — hard transitions are the signature

Onyx moves in cuts, not fades. Route changes use the view-transition
API: old page exits instantly, new page enters instantly — the "hard
cut" is the brand. Where a transition element is wanted, a full-screen
`--accent` plane wipes across in 140ms, no easing curve softer than
cubic-bezier(0.8, 0, 0.2, 1). Hover states are instant (0ms) — a hover
that fades is a hover that apologizes. `prefers-reduced-motion` replaces
wipes with straight cuts.

## Voice

Short declaratives. Numbers over adjectives. Uppercase only for display
and tags — body copy never shouts. Product names lowercase.

## Anti-patterns

- Soft shadows, rounded cards, pastel tints — every one is a foreign
  object.
- Gradients anywhere, especially dark-purple ones.
- Two accent-colored elements on one screen.
- Faded or slow (200ms+) transitions — Onyx cuts.
- Emoji in UI.
