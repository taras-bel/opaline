# Terra — design prose for agents

## Theme

Terra is handmade warmth: sun-baked paper, loam-dark ink, terracotta
decisions, moss for the good news. The product should feel like a well-
kept workshop notebook — organized by a person, for people.

## Color

Terracotta is the working accent: links, primary actions, the one
highlight per section. Moss green appears ONLY where something is good
news; rust red only where something broke. The paper plane `--surface`
warms cards without boxes-within-boxes — prefer one surface layer.

## Typography

Display is a caslon serif with real presence; body is a humanist sans.
Sentence case everywhere — Terra never shouts. Hierarchy comes from
size steps and the clay accent, not from weight stacking.

## Spacing and geometry

Curves are generous (`--radius-md: 10px`) but never pill-shaped. The
8px rhythm holds; sections breathe at `--space-8`. The measure is a
reading column (720px) — wide stage layouts are off-brand.

## Components

- `.btn` — clay fill, paper text, rounded; hover deepens the clay.
- `.btn-soft` — paper fill with a loam edge, for secondary actions.
- `.card` — `--surface`, `--border` hairline, rounded, modest padding.
- `.input` — paper field with a loam edge; focus warms the border.
- `.notice-*` — gentle banners tinted toward moss/rust at low alpha.
- `.kicker` — small caps kicker in clay above display heads.

## Motion

Terra eases. Route transitions are soft: 200ms fade-plus-rise through
the view-transition API — old page fades down 8px, new page rises up
8px. Hover states ease 120ms. Nothing bounces, nothing spins.
`prefers-reduced-motion` collapses all of it to straight cuts.

## Voice

First person plural is welcome ("we grew this"). Concrete nouns, garden
and workshop metaphors allowed but never forced. Buttons are gentle
verbs ("Take a look").

## Anti-patterns

- Cold blues, slate grays, neon anything.
- Sharp zero-radius geometry — that is another system's signature.
- Dense dashboard grids; Terra is a reading surface first.
- Emoji as decoration in headings.
