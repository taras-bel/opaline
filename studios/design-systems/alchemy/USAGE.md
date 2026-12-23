# Using Alchemy in a real app

This file is for agents building a compiled application (SolidJS, React,
Vue, vanilla, Next.js) against the Alchemy system — the components fixture
(`components.html`) shows the patterns; this file says how to carry them
into code.

## Wiring the tokens

- Copy `tokens.css` into the app (scaffolds do this automatically as
  `src/tokens.css`) and import it ONCE, before any component styles.
- Every component references `var(--…)` — never a raw hex. The 22
  contract tokens are the palette; nothing outside them exists.

## Component mapping

| Fixture class     | In code                                                        |
|-------------------|----------------------------------------------------------------|
| `.btn`            | primary action — vermilion fill, `--accent-on` text            |
| `.btn-secondary`  | quiet action — `--surface` fill, `--border` edge               |
| `.panel`          | content card — `--surface`, thin `--border`, `--radius-md`     |
| `.input`, `.field`| form field; `.valid` state uses `--success`                    |
| `.notice-*`       | success/danger banners — restraint, never decoration           |
| `.caption`, `.margin-note` | small type in `--muted`, sentence case                |
| `.rule-group`     | typographic rules — horizontal hairlines, not boxes            |

## Voice in copy

Sentence case everywhere. Specific nouns beat adjectives. Buttons are
verbs ("Read the report"), never labels ("Submit"). Numbers spelled out
below ten, figures above.

## Motion

Alchemy is calm. Transitions are 120–180ms ease-out; the one flourish
allowed is a page-level view transition (hard cut with a short fade)
between routes. Nothing bounces, nothing slides for decoration.
