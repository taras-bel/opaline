# Alchemy

> Category: Editorial

Alchemy is the design system of ink on paper. It treats the screen as a
printed page that happens to be interactive: generous margins, decisive
typography, one vermilion that means exactly one thing. Products built
in Alchemy are read the way a well-set book is read — the eye is led,
never asked to work.

## 1. Visual theme

Paper, not pixels. The background is warm cream, never white — white is
the absence of a decision. Text is ink-black with the faintest warm
undertone. Nothing floats: no glassmorphism, no frosted panels, no
shadows pretending to be depth. Structure comes from typography and
whitespace, the two honest tools of print.

## 2. Color

The palette is three decisions: paper, ink, vermilion.

- **Paper** (`--bg`) is warm cream. Surfaces (`--surface`) are the same
  cream darkened slightly — a panel is a piece of the same paper, not a
  different material.
- **Ink** (`--fg`) is near-black with warmth. Secondary ink (`--fg-2`)
  and muted ink (`--muted`) are the same ink diluted — never gray,
  because gray is a different ink and the page notices.
- **Vermilion** (`--accent`) is the only hue. It means action and it
  means nothing else: links, primary buttons, the one element per screen
  that the eye must find. Using vermilion for decoration is the one
  unforgivable violation of this system.
- Feedback colors are restrained: success is a deep green ink, danger is
  a deeper red than the accent so the two never confuse.

## 3. Typography

Serif for display, because display type is where authority lives. The
display face is a transitional serif with real contrast — Fraunces or
equivalent — set tight, large, and unafraid. Body text is a humanist
sans at generous size and line-height: the reading comfort of the page
is the product's first feature.

Hierarchy is achieved by size and weight alone, never by color games.
The scale is musical: each step is a deliberate interval, and skipping
steps is fine, inventing intermediate sizes is not.

## 4. Spacing and grid

Whitespace is the system's second voice. Sections breathe widely;
related elements sit close. The rhythm is an 8px base with meaningful
multiples — spacing is never arbitrary, because rhythm the eye can
predict is rhythm the eye trusts. Content lives in a single measure —
a column narrow enough to read without head movement. Wide screens are
a reason for larger margins, not for more columns.

## 5. Layout

Editorial asymmetric layouts are encouraged: a wide measure for the
text with a narrow margin column for notes and metadata is the
signature arrangement. Centered single columns are for poems and error
pages. Never put more than three columns of actual content on a line —
the page is a page, not a dashboard.

## 6. Components

Buttons are rectangles with the faintest radius — print does not round
its corners much. The primary button is solid vermilion with paper text.
Secondary actions are ink underlines, not ghost buttons. Links are
vermilion and underlined, always — a link you cannot identify as a link
is a design failure.

Forms are ruled lines, not boxes: inputs sit on a baseline rule, labels
above in small caps. Cards barely exist in this system — when content
must group, it groups by a hairline rule and whitespace, not by a box.

## 7. Motion

Nearly none. Print does not animate. State changes are instant or a
fast fade (120ms). The one permitted flourish: ink-underline drawing on
link hover. Anything that bounces, slides, or springs is a violation.

## 8. Voice

The copy is literate and precise. Headlines state facts or make
arguments; they never exclaim. Buttons are verbs: "Read the essay", not
"Submit". The system does not use exclamation marks.

## 9. Anti-patterns specific to Alchemy

- Vermilion anywhere except actions
- Boxes inside boxes — the page is already the box
- Sans-serif headlines — the serif IS the system's voice
- Dark mode by inversion — Alchemy dark is a redesign, not a filter
- Anything centered by default
