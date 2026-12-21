//! Design domain core tests — the token contract, system loading, and
//! the composer. These are deterministic-code tests because the schema
//! IS deterministic: the whole point is that machines check bytes.

use opaline_design::compose::{compose_design_prompt, render};
use opaline_design::system::DesignSystem;
use opaline_design::tokens::{parse_root_tokens, validate_component_references, validate_tokens, SCHEMA};

const VALID_TOKENS: &str = r#"
:root {
  --bg: #0b1020;
  --fg: #f8fafc;
  --accent: #60a5fa;
  --accent-on: #06111f;
  --font-display: "Fraunces", serif;
  --font-body: "Public Sans", sans-serif;
  --text-sm: 0.85rem;
  --text-base: 1rem;
  --text-lg: 1.35rem;
  --text-xl: 2rem;
  --space-1: 4px;
  --space-2: 8px;
  --space-4: 16px;
  --space-8: 32px;
  --radius-md: 8px;
  --container-max: 1120px;
  --surface: #131b2f;
  --fg-2: var(--fg);
  --muted: #8ea0b8;
  --border: #293653;
  --success: #34d399;
  --danger: #f87171;
}
"#;

#[test]
fn valid_tokens_pass_with_zero_violations() {
    let violations = validate_tokens(VALID_TOKENS);
    assert!(violations.is_empty(), "a complete system must pass: {violations:?}");
}

#[test]
fn every_schema_token_is_actually_required() {
    // Remove one token at a time — each removal must produce exactly the
    // violation naming that token. This is the schema's regression lock:
    // a token that can be absent without complaint is not required and
    // should be removed from the schema.
    for entry in SCHEMA {
        let broken = VALID_TOKENS.replace(&format!("{}:", entry.name), &format!("--removed-x:",));
        let violations = validate_tokens(&broken);
        assert!(
            violations.iter().any(|v| v.to_string().contains(entry.name)),
            "removing {} must produce a violation",
            entry.name
        );
    }
}

#[test]
fn alias_values_are_legal() {
    // --fg-2: var(--fg) is in VALID_TOKENS and passes — aliasing is the
    // slot layer's entire point.
    assert!(validate_tokens(VALID_TOKENS).is_empty());
}

#[test]
fn parser_survives_comments_and_formatting() {
    let css = "/* brand */\n:root {\n  --bg: #000; /* dark */\n  --fg:#fff;\n}\n";
    let tokens = parse_root_tokens(css);
    assert_eq!(tokens.len(), 2);
    assert_eq!(tokens[0], ("--bg".to_string(), "#000".to_string()));
}

#[test]
fn component_reference_check_catches_undeclared_vars() {
    let html = r#"<div style="color: var(--fg); border-color: var(--nonexistent);">x</div>"#;
    let undeclared = validate_component_references(html, VALID_TOKENS, "testbrand");
    assert_eq!(undeclared, vec!["--nonexistent".to_string()]);
}

#[test]
fn brand_prefixed_extensions_are_legal() {
    let html = r#"<div style="color: var(--testbrand-special);">x</div>"#;
    let undeclared = validate_component_references(html, VALID_TOKENS, "testbrand");
    assert!(undeclared.is_empty(), "brand extensions belong to the brand");
}

fn write_system(dir: &std::path::Path, tokens: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        r#"{"id": "testsys", "name": "Test System", "category": "test"}"#,
    )
    .unwrap();
    std::fs::write(dir.join("DESIGN.md"), "# Test System\n\nDark, technical, precise.\n").unwrap();
    std::fs::write(dir.join("tokens.css"), tokens).unwrap();
    std::fs::write(
        dir.join("components.html"),
        r#"<!doctype html><html><style>
        .btn { background: var(--accent); color: var(--accent-on); border-radius: var(--radius-md); }
        .card { background: var(--surface); border: 1px solid var(--border); }
        </style><body><button class="btn">go</button><div class="card">c</div></body></html>"#,
    )
    .unwrap();
}

#[test]
fn system_load_validates_and_extracts_root_block() {
    let dir = tempfile::tempdir().unwrap();
    let sys_dir = dir.path().join("testsys");
    write_system(&sys_dir, VALID_TOKENS);
    let system = DesignSystem::load(&sys_dir).unwrap();
    assert_eq!(system.manifest.id, "testsys");
    let root = system.root_block();
    assert!(root.starts_with(":root {"));
    assert!(root.contains("--accent: #60a5fa"), "the paste block carries the tokens verbatim");
    assert!(!root.contains("/* brand */"), "authoring noise stays out of the paste block");
}

#[test]
fn broken_system_refuses_to_load_with_full_report() {
    let dir = tempfile::tempdir().unwrap();
    let sys_dir = dir.path().join("testsys");
    write_system(&sys_dir, ":root { --bg: #000; }\n");
    let err = DesignSystem::load(&sys_dir).unwrap_err().to_string();
    assert!(err.contains("--fg"), "the report names missing tokens");
    assert!(err.contains("--accent"), "ALL violations are listed, not just the first");
}

#[test]
fn composer_layers_in_canonical_order() {
    let dir = tempfile::tempdir().unwrap();
    let sys_dir = dir.path().join("testsys");
    write_system(&sys_dir, VALID_TOKENS);
    let system = DesignSystem::load(&sys_dir).unwrap();

    let layers = compose_design_prompt(
        Some(&system),
        &[("accessibility", "Contrast is not optional.")],
        Some("Build the landing page."),
    );
    let names: Vec<&str> = layers.iter().map(|l| l.name).collect();
    assert_eq!(names, vec!["charter", "design-system", "craft", "skill", "artifact-contract"]);

    let prompt = render(&layers);
    let sys_pos = prompt.find("Active design system").unwrap();
    let skill_pos = prompt.find("Active skill").unwrap();
    let craft_pos = prompt.find("Craft rule").unwrap();
    assert!(sys_pos < craft_pos, "system before craft");
    assert!(craft_pos < skill_pos, "craft between system and skill");
    assert!(prompt.contains("--accent: #60a5fa"), "the tokens ride inside the prompt");
    assert!(prompt.contains("anti-slop") || prompt.contains("Anti-slop"), "the charter leads");
    assert!(prompt.contains("__ostudio"), "the artifact contract closes the stack");
}

#[test]
fn composer_without_system_still_delivers_contract() {
    let layers = compose_design_prompt(None, &[], None);
    let names: Vec<&str> = layers.iter().map(|l| l.name).collect();
    assert_eq!(names, vec!["charter", "artifact-contract"], "systemless composition is legal — unbranded artifacts exist");
}

#[test]
fn alchemy_bundled_system_passes_the_contract() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studios/design-systems/alchemy");
    let system = DesignSystem::load(&dir).expect("the bundled alchemy system must pass its own contract");
    assert_eq!(system.manifest.id, "alchemy");
}
