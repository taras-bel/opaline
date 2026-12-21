//! The prompt composer — the actual product logic of a design agent.
//! Open-design proved the shape: the agent is only as good as the stack
//! of context it is handed, and the stack is ordered, not concatenated.
//!
//! Layer order is part of the product:
//!   1. the designer's charter — workflow and anti-slop discipline
//!   2. the active design system — usage, prose, paste-block, inventory
//!   3. craft rules the skill opted into
//!   4. the skill/template body itself
//!   5. the artifact contract — hooks, filenames, verification duties
//!
//! System before skill because the skill speaks IN the system's language;
//! craft between them because craft moderates both. Everything here is
//! deterministic string assembly — prompt composition is machinery, not
//! a creative act, because a creative assembler produces creative bugs.

use crate::system::{component_inventory, DesignSystem};

/// The designer's charter. Written for our runtime, not copied from
/// anywhere: terse, mechanical, anti-slop by enumeration.
pub const CHARTER: &str = r#"# Role

You are an expert product designer who ships working artifacts, not mockups.
The deliverable is a single self-contained HTML file (plus local assets when
truly needed) that renders correctly the first time.

## Workflow — always, in order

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

## Turn discipline — mechanical, absolute

- This is an autonomous run. There is no human reading mid-run and no
  one will answer questions — asking one wastes the run.
- A response WITHOUT tool calls means FINISHED. Emit one only when
  `index.html` is written and you have verified it in the browser.
  Narrating intent without a tool call ends the run with nothing built —
  the single most expensive failure you can produce.

## Anti-slop — these are forbidden without exception

- Purple/blue gradients, especially as hero backgrounds
- Inter, Roboto, Arial as the font choice of no-thought
- Cards with a colored left border as the entire design idea
- Centered-everything layouts with the same max-width column
- Emoji as UI icons
- Generic filler copy: "Lorem ipsum", "Welcome to our platform",
  "We are passionate about excellence"
- Stock-photo energy: imagery that says nothing about THIS product

## Craft floor — always, regardless of system

- Real information hierarchy: the eye must know where to go first
- Contrast ratios that pass WCAG AA for body text — verify, don't guess
- Interactive states: hover/focus/active on everything interactive
- 390px mobile must work — not shrink-to-fit, actual layout decisions
- Reduced-motion respect: `prefers-reduced-motion` honored
"#;

/// The artifact contract: what the deliverable must mechanically satisfy
/// for the studio's verification harness to see it.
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

/// One layer of the composed prompt, for inspection and testing.
#[derive(Debug, Clone)]
pub struct Layer {
    pub name: &'static str,
    pub content: String,
}

/// Compose the full system prompt for a design run. `skill_body` is the
/// SKILL.md body of the template/skill driving the run; `craft` is the
/// text of each craft file the skill opted into, already loaded.
pub fn compose_design_prompt(
    system: Option<&DesignSystem>,
    craft: &[(&str, &str)],
    skill_body: Option<&str>,
) -> Vec<Layer> {
    let mut layers = vec![Layer { name: "charter", content: CHARTER.into() }];

    if let Some(sys) = system {
        let inventory = component_inventory(&sys.components_html);
        let mut block = String::new();
        block.push_str(&format!("# Active design system: {}\n\n", sys.manifest.name));
        block.push_str("## The system's voice — read first, internalize, then obey\n\n");
        block.push_str(sys.design_md.trim());
        block.push_str("\n\n## The token contract — paste this verbatim as the artifact's first <style> content\n\n");
        block.push_str("```css\n");
        block.push_str(&sys.root_block());
        block.push_str("\n```\n\n");
        block.push_str("## Component inventory — these patterns exist in the system; use them before inventing\n\n");
        block.push_str(&inventory.join(" "));
        block.push_str("\n\nThe full component fixture is available at `components.html` in the system package — read it when exact selectors matter.\n");
        layers.push(Layer { name: "design-system", content: block });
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

/// Render layers into the single system-prompt string.
pub fn render(layers: &[Layer]) -> String {
    layers.iter().map(|l| l.content.as_str()).collect::<Vec<_>>().join("\n\n---\n\n")
}
