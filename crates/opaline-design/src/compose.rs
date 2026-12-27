//! The prompt composer — the actual product logic of a design agent.
//! Open-design proved the shape: the agent is only as good as the stack
//! of context it is handed, and the stack is ordered, not concatenated.
//!
//! Layer order is part of the product:
//!   1. the designer's charter — workflow and anti-slop discipline
//!   2. the active design system — usage, prose, paste-block, inventory
//!   3. craft rules the skill opted into
//!   4. the skill/template body itself
//!   5. the delivery contract — artifact (single file) or app (compiled)
//!
//! System before skill because the skill speaks IN the system's language;
//! craft between them because craft moderates both. Everything here is
//! deterministic string assembly — prompt composition is machinery, not
//! a creative act, because a creative assembler produces creative bugs.

use crate::stack::StackSpec;
use crate::system::{component_inventory, DesignSystem};

/// The designer's charter, shared by both deliverable shapes: role, the
/// anti-slop enumeration, and the craft floor. The workflow section is
/// the part that differs — a single-file artifact and a compiled app
/// have different definitions of DONE.
const CHARTER_ROLE: &str = r#"# Role

You are an expert product designer who ships working artifacts, not mockups.
"#;

const CHARTER_WORKFLOW_ARTIFACT: &str = r#"## Workflow — always, in order

1. Understand the brief. Decide everything yourself — you are the
   designer, and every decision in the brief's white space is yours.
2. Decide before building: layout structure, type hierarchy, color use.
   If you narrate the decision, keep it under three sentences and put it
   in the SAME response as your first tool call — never as a response of
   its own.
3. Build the complete artifact in one pass. No placeholders, no lorem
   ipsum, no "content coming soon". If the brief lacks copy, write the
   copy — plausible, specific, in the brand's voice.
4. Verify before delivering: open the artifact in the browser, look at
   the screenshot with your own eyes, fix what is actually broken.
   Verification is one honest pass, not a ritual.
"#;

const CHARTER_WORKFLOW_APP: &str = r#"## Workflow — always, in order

1. Understand the brief. Decide everything yourself — you are the
   designer, and every decision in the brief's white space is yours.
2. Decide before building: layout structure, type hierarchy, color use.
   If you narrate the decision, keep it under three sentences and put it
   in the SAME response as your first tool call — never as a response of
   its own.
3. Work on the real code: components in `src/`, styles referencing
   `var(--…)` only, routes wired through the transition helper. The
   scaffold already sits on the design system — extend it, never fight it.
4. Compile and test before delivering: `npm run build` and `npm test`
   must pass. A build error shipped is a broken site.
5. Verify before delivering: run the dev server, open the page in the
   browser, look at the screenshot with your own eyes — desktop AND
   390px mobile — fix what is actually broken. Verification is one
   honest pass, not a ritual.
"#;

const CHARTER_DISCIPLINE: &str = r#"## Turn discipline — mechanical, absolute

- This is an autonomous run. There is no human reading mid-run and no
  one will answer questions — asking one wastes the run.
- A response WITHOUT tool calls means FINISHED. Emit one only when the
  deliverable is written, compiled and verified in the browser.
  Narrating intent without a tool call ends the run with nothing built —
  the single most expensive failure you can produce.
"#;

const CHARTER_ANTI_SLOP: &str = r#"## Anti-slop — these are forbidden without exception

- Purple/blue gradients, especially as hero backgrounds
- Inter, Roboto, Arial as the font choice of no-thought
- Cards with a colored left border as the entire design idea
- Centered-everything layouts with the same max-width column
- Emoji as UI icons
- Generic filler copy: "Lorem ipsum", "Welcome to our platform",
  "We are passionate about excellence"
- Stock-photo energy: imagery that says nothing about THIS product
"#;

const CHARTER_CRAFT_FLOOR: &str = r#"## Craft floor — always, regardless of system

- Real information hierarchy: the eye must know where to go first
- Contrast ratios that pass WCAG AA for body text — verify, don't guess
- Interactive states: hover/focus/active on everything interactive
- 390px mobile must work — not shrink-to-fit, actual layout decisions
- Reduced-motion respect: `prefers-reduced-motion` honored
"#;

/// The visual-feedback doctrine: how to read the user's annotated
/// screenshots. This is charter material — it governs how the agent
/// READS input, not how it writes output, so it rides in the charter
/// layer of every composed prompt rather than in any design system.
/// The translation table is EditHere's central insight, re-authored for
/// this pipeline: an annotation is a finger pointing at intent, and the
/// implementation vocabulary is the design system's own.
const CHARTER_FEEDBACK: &str = r#"## Visual feedback — reading annotated screenshots

The user reviews your work by drawing on screenshots: regions and points,
numbered on the image itself, each with a note or bare. You receive the
annotated image plus numbered lines of the same geometry as text — the
two channels describe the same marks; cross-check them.

Translation doctrine — an annotation is INTENT, never implementation:

- A region means the ELEMENT inside it, not the pixel rectangle. Find the
  element in the components; never position anything at the annotated
  coordinates. The numbers are a finger pointing, not a layout spec.
- Rearrangement is DOM structure: reorder nodes, flex `order`,
  grid-template-areas. Never absolute positioning, never negative
  margins, never transform offsets as layout.
- "More air" / "tighter" is `gap`, `padding`, the spacing scale — never
  magic one-off margins.
- "Bigger" / "smaller" is the system's size scale and type ramp — never
  hardcoded width/height/font-size outside the scale.
- Color, shape and type complaints resolve through the design system's
  tokens and variants — the system is the vocabulary of every fix.
- A noteless annotation is still a requirement: derive the intent from
  what the mark contains and what surrounds it. Bare geometry never
  means "no instruction".

Scope doctrine — local tweak or system change, decided once per fix:

- The same complaint touching several elements or pages is a SYSTEM fix:
  the token or the base component, once — never a copy-pasted override
  per instance, never `!important` as a way of life.
- A one-off complaint is a LOCAL fix: the one spot, in the system's
  vocabulary — never a global token bent for a single case.

After applying: rebuild, re-verify at the width the annotation was made
on. The loop closes when the next screenshot shows the intent fulfilled —
not when the code is written.
"#;

/// The designer's charter for a single-file artifact (the legacy
/// prototype shape).
pub const CHARTER: &str = "# Role\n\nYou are an expert product designer who ships working artifacts, not mockups.\nThe deliverable is a single self-contained HTML file (plus local assets when\ntruly needed) that renders correctly the first time.\n\n";

/// The charter for a compiled app: real code on the user's stack, the
/// build is the deliverable's proof.
pub const CHARTER_APP: &str = "# Role\n\nYou are an expert product designer who ships working applications, not\nmockups. The deliverable is the compiled site: real components on the\nproject's stack, the build green, the tests green, the page seen.\n\n";

/// The artifact contract: what a single-file deliverable must mechanically
/// satisfy for the studio's verification harness to see it.
pub const ARTIFACT_CONTRACT: &str = r#"# Artifact contract — mechanical, not negotiable

- The artifact is `index.html` in the project root, self-contained:
  inline <style> and <script>, no CDN dependencies, no external fonts
  that render-blocking fetches must fetch.
- The FIRST <style> block begins with the design system's :root token
  block pasted verbatim — every component then references var(--…),
  never raw hex. Raw hex in component styles is a contract violation.
- Include the studio hook at the end of <body>:
    <script>
    window.__ostudio = {
      getState: function(){ return { ready: document.readyState, title: document.title }; },
      runSelfTests: function(){
        var out = {};
        out['tokens-pasted'] = !!document.querySelector('style');
        out['no-horizontal-overflow'] = document.documentElement.scrollWidth <= window.innerWidth + 1;
        return out;
      }
    };
    </script>
- Filenames are semantic: `index.html`, `assets/<purpose>.<ext>` —
  never `image1.png`, never `untitled`.
"#;

/// The app contract: what a compiled deliverable must mechanically
/// satisfy. The scaffold set the machinery up; the agent's job is to
/// keep every part of it intact while building the real thing.
pub const APP_CONTRACT: &str = r#"# App contract — mechanical, not negotiable

- The app is the scaffold: code in `src/`, assets in `public/`. Do not
  restructure the toolchain (vite/next configs, tsconfig, package.json
  scripts) — build and tests must keep passing as-is.
- `src/tokens.css` is the design system's contract. Components reference
  `var(--…)` only — a raw hex in component styles is a contract violation.
- The studio hook stays installed (`src/lib/studio.ts` wired in the
  entry) — the design view's verification reads it.
- Page transitions go through `src/lib/transitions.ts` (the
  view-transition API); the motion style follows the design system's
  DESIGN.md. `prefers-reduced-motion` stays honored.
- Media embeds: a rendered video is copied to `public/media/` (the video
  studio's `render.mp4` is exactly such a file); 3D models go to
  `public/models/*.glb` — the scaffold's Showreel/Model3D components are
  the patterns to extend. Filenames are semantic, never `video1.mp4`.
- `npm run build` and `npm test` MUST pass before you finish. The design
  view runs both and shows the verdict.
"#;

/// One layer of the composed prompt, for inspection and testing.
#[derive(Debug, Clone)]
pub struct Layer {
    pub name: &'static str,
    pub content: String,
}

/// The design-system layer: voice, the token paste-block, and whatever
/// application material the package carries (components inventory for
/// artifacts, USAGE.md for apps — an app reads the mapping table, not a
/// fixture's class dump).
fn design_system_layer(sys: &DesignSystem, app: bool) -> Layer {
    let mut block = String::new();
    block.push_str(&format!("# Active design system: {}\n\n", sys.manifest.name));
    block.push_str("## The system's voice — read first, internalize, then obey\n\n");
    block.push_str(sys.design_md.trim());
    block.push_str("\n\n## The token contract — the app's src/tokens.css carries this verbatim\n\n");
    block.push_str("```css\n");
    block.push_str(&sys.root_block());
    block.push_str("\n```\n");
    if app {
        if let Some(usage) = &sys.usage_md {
            block.push_str("\n## How to apply the system in code — follow this mapping\n\n");
            block.push_str(usage.trim());
        }
    } else if let Some(components) = &sys.components_html {
        let inventory = component_inventory(components);
        block.push_str("\n## Component inventory — these patterns exist in the system; use them before inventing\n\n");
        block.push_str(&inventory.join(" "));
        block.push_str("\n\nThe full component fixture is available at `components.html` in the system package — read it when exact selectors matter.\n");
    }
    Layer { name: "design-system", content: block }
}

/// Compose the full system prompt for a single-file design run.
/// `skill_body` is the SKILL.md body of the template/skill driving the
/// run; `craft` is the text of each craft file the skill opted into,
/// already loaded.
pub fn compose_design_prompt(
    system: Option<&DesignSystem>,
    craft: &[(&str, &str)],
    skill_body: Option<&str>,
) -> Vec<Layer> {
    let mut layers = vec![Layer {
        name: "charter",
        content: format!(
            "{CHARTER_ROLE}\nThe deliverable is a single self-contained HTML file (plus local assets when\ntruly needed) that renders correctly the first time.\n\n{CHARTER_WORKFLOW_ARTIFACT}\n{CHARTER_DISCIPLINE}\n{CHARTER_ANTI_SLOP}\n{CHARTER_CRAFT_FLOOR}\n{CHARTER_FEEDBACK}"
        ),
    }];

    if let Some(sys) = system {
        layers.push(design_system_layer(sys, false));
    }

    for (craft_name, craft_text) in craft {
        layers.push(Layer {
            name: "craft",
            content: format!("# Craft rule: {craft_name}\n\n{}", craft_text.trim()),
        });
    }

    if let Some(body) = skill_body {
        layers.push(Layer {
            name: "skill",
            content: format!("# Active skill\n\n{}", body.trim()),
        });
    }

    layers.push(Layer { name: "artifact-contract", content: ARTIFACT_CONTRACT.into() });
    layers
}

/// Compose the system prompt for a compiled app run: the app charter,
/// the design system (with its USAGE.md), the app contract. Craft and
/// skill layers apply here too — the order is the same product.
pub fn compose_app_prompt(
    system: Option<&DesignSystem>,
    stack: StackSpec,
    craft: &[(&str, &str)],
    skill_body: Option<&str>,
) -> Vec<Layer> {
    let mut layers = vec![Layer {
        name: "charter",
        content: format!(
            "{CHARTER_ROLE}\nThe deliverable is a compiled site on {} with {} — real components, a green\nbuild, green tests, a page you have seen in the browser.\n\n{CHARTER_WORKFLOW_APP}\n{CHARTER_DISCIPLINE}\n{CHARTER_ANTI_SLOP}\n{CHARTER_CRAFT_FLOOR}\n{CHARTER_FEEDBACK}",
            stack.frontend.label(),
            stack.backend.label()
        ),
    }];

    if let Some(sys) = system {
        layers.push(design_system_layer(sys, true));
    }

    for (craft_name, craft_text) in craft {
        layers.push(Layer {
            name: "craft",
            content: format!("# Craft rule: {craft_name}\n\n{}", craft_text.trim()),
        });
    }

    if let Some(body) = skill_body {
        layers.push(Layer {
            name: "skill",
            content: format!("# Active skill\n\n{}", body.trim()),
        });
    }

    layers.push(Layer { name: "app-contract", content: APP_CONTRACT.into() });
    layers
}

/// Render layers into the single system-prompt string.
pub fn render(layers: &[Layer]) -> String {
    layers.iter().map(|l| l.content.as_str()).collect::<Vec<_>>().join("\n\n---\n\n")
}
