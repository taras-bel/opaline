# Using Terra in a real app

For agents building a compiled application (SolidJS, React, Vue,
vanilla, Next.js) against the Terra system.

## Wiring the tokens

- Copy `tokens.css` into the app (scaffolds do this automatically as
  `src/tokens.css`) and import it ONCE, before any component styles.
- Components reference `var(--…)` only. Tints toward moss/rust use
  `color-mix(in srgb, var(--success) 12%, var(--surface))` — derived
  from tokens, never new hex.

## Component mapping

| Fixture class   | In code                                                        |
|-----------------|-----------------------------------------------------------------|
| `.btn`          | primary action — clay fill, rounded, hover deepens              |
| `.btn-soft`     | secondary — paper fill, loam edge                               |
| `.card`         | content card — `--surface`, hairline, rounded                   |
| `.input`        | fields; focus warms the border to clay                          |
| `.notice-*`     | moss/rust banners at 12% tint over `--surface`                  |
| `.kicker`       | small caps in clay above display heads                          |
| `.caption`      | muted annotations                                               |

## Motion contract

Route transitions are a soft fade-plus-rise through the view-transition
API: old view fades and drops 8px, new view fades and rises 8px, 200ms
ease-out. Hovers ease 120ms. `prefers-reduced-motion` → straight cuts.

## Voice in copy

"We" is allowed. Gentle verbs. Garden and workshop metaphors when they
are true, never as filler.
