# Using Onyx in a real app

For agents building a compiled application (SolidJS, React, Vue,
vanilla, Next.js) against the Onyx system.

## Wiring the tokens

- Copy `tokens.css` into the app (scaffolds do this automatically as
  `src/tokens.css`) and import it ONCE, before any component styles.
- Components reference `var(--…)` only. No raw hex outside the token
  file — ever.

## Component mapping

| Fixture class   | In code                                                       |
|-----------------|----------------------------------------------------------------|
| `.btn`          | THE primary action — one per view, acid fill, uppercase        |
| `.btn-ghost`    | secondary actions — outline, bone text                        |
| `.panel`        | content chunk on `--surface` with a 1px `--border`            |
| `.tag`          | uppercase metadata labels in `--muted`                        |
| `.input`        | fields; focus ring is a 1px acid outline                      |
| `.notice-*`     | success/danger banners — surface planes, colored text         |
| `.caption`      | small muted annotations                                       |

## Motion contract

Route changes use the view-transition API. The default is a HARD CUT:
old view gone the same frame the new one paints. For the signature
wipe, put a fixed `--accent` plane under `::view-transition-new(root)`
and animate it 140ms with `cubic-bezier(0.8, 0, 0.2, 1)`. Hovers are
instant. `prefers-reduced-motion: reduce` → straight cuts only.

## Voice in copy

Short declaratives. "Deploy" not "Start deployment". Numbers as digits
always. Product names lowercase; display heads uppercase.
