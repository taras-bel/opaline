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
    assert_feedback_doctrine(&prompt);
}

/// The visual-feedback doctrine rides in EVERY composed prompt, artifact
/// or app — the translation table is charter material, not system
/// material, because it governs how the agent READS input, not how it
/// writes output.
fn assert_feedback_doctrine(prompt: &str) {
    assert!(prompt.contains("INTENT, never implementation"), "the core doctrine rides: intent over coordinates");
    assert!(prompt.contains("reorder") && prompt.contains("grid-template-areas"), "rearrangement is DOM structure");
    assert!(prompt.contains("ever absolute positioning"), "the absolute-positioning ban rides");
    assert!(prompt.contains("noteless annotation is still a requirement"), "bare geometry is an instruction");
    assert!(prompt.contains("SYSTEM fix"), "the scope doctrine rides: systemic once");
    assert!(prompt.contains("LOCAL fix"), "the scope doctrine rides: one-off locally");
    assert!(prompt.contains("re-verify at the width the annotation was made"), "re-verification at the annotated width closes the loop");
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

// ─── app stacks: scaffold + the app prompt contract ───

use opaline_design::scaffold::{is_scaffolded, scaffold};
use opaline_design::stack::{Backend, Frontend, StackSpec, API_PORT};
use opaline_design::compose::compose_app_prompt;

fn scaffold_into(dir: &std::path::Path, spec: StackSpec) -> opaline_design::scaffold::ScaffoldReport {
    scaffold(dir, spec, None, "Test Site", 4123).unwrap()
}

#[test]
fn solid_scaffold_wires_the_full_contract() {
    let dir = tempfile::tempdir().unwrap();
    let report = scaffold_into(dir.path(), StackSpec { frontend: Frontend::Solid, backend: Backend::None });
    assert!(!report.written.is_empty());
    assert!(is_scaffolded(dir.path()), "package.json marks the project scaffolded");

    let pkg: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("package.json")).unwrap(),
    ).unwrap();
    assert_eq!(pkg["name"], "test-site", "the name is slugged for npm");
    assert!(pkg["scripts"]["test"].is_string(), "tests run as a script");
    assert!(pkg["dependencies"]["solid-js"].is_string(), "the stack rides in dependencies");
    assert!(pkg["dependencies"]["three"].is_string(), "3D embedding ships wired");

    let tokens = std::fs::read_to_string(dir.path().join("src/tokens.css")).unwrap();
    assert!(tokens.contains(":root"), "the token stylesheet exists even systemless");
    let index = std::fs::read_to_string(dir.path().join("src/index.tsx")).unwrap();
    assert!(index.contains("tokens.css"), "tokens load before component styles");
    assert!(index.contains("installStudioHook"), "the studio hook is wired in the entry");
    let home = std::fs::read_to_string(dir.path().join("src/pages/Home.tsx")).unwrap();
    assert!(home.contains("navigateWithTransition"), "transitions are the navigation path");
    let content = std::fs::read_to_string(dir.path().join("src/pages/HomeContent.tsx")).unwrap();
    assert!(content.contains("Model3D"), "media embeds are demonstrated in the content");
    assert!(
        !content.contains("useNavigate") && !content.contains("@solidjs/router"),
        "the content component is router-free — the test renders it without context"
    );

    let opaline: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("opaline.json")).unwrap(),
    ).unwrap();
    let names: Vec<&str> = opaline["scripts"]["run"].as_array().unwrap()
        .iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["dev", "build", "test"], "the run panel drives the whole loop");
}

#[test]
fn every_frontend_scaffold_is_complete_and_distinct() {
    for frontend in StackSpec::FRONTENDS {
        let dir = tempfile::tempdir().unwrap();
        let report = scaffold_into(dir.path(), StackSpec { frontend, backend: Backend::None });
        let pkg = std::fs::read_to_string(dir.path().join("package.json")).unwrap();
        assert!(pkg.contains(&format!("\"name\"")), "{:?}: package.json valid", frontend);
        assert!(is_scaffolded(dir.path()), "{frontend:?}: scaffolded");
        // Each stack demonstrates both media embeds and the studio hook.
        let all: String = report.written.iter()
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .collect();
        assert!(all.contains("__ostudio") || all.contains("installStudioHook"),
            "{frontend:?}: studio hook present");
        assert!(all.to_lowercase().contains("showreel"), "{frontend:?}: video embed present");
        assert!(all.contains("Model3D") || all.to_lowercase().contains("model3d"),
            "{frontend:?}: 3D embed present");
        assert!(all.contains("navigateWithTransition"), "{frontend:?}: transitions wired");
    }
}

#[test]
fn backend_additions_land_in_package_and_server() {
    let dir = tempfile::tempdir().unwrap();
    scaffold_into(dir.path(), StackSpec { frontend: Frontend::Solid, backend: Backend::Hono });
    let pkg: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("package.json")).unwrap(),
    ).unwrap();
    assert_eq!(pkg["dependencies"]["hono"], "^4.6.0", "the backend rides in dependencies");
    assert_eq!(pkg["scripts"]["dev:api"], "tsx watch server/index.ts", "the api runs as a script");
    let server = std::fs::read_to_string(dir.path().join("server/index.ts")).unwrap();
    assert!(server.contains("/api/health"), "the health route exists");
    // O8-29: the listener port is the fleet-computed dev_port+1, never the
    // bare constant — scaffold_into uses dev_port 4123, so 4124 it is.
    assert!(server.contains("4124"), "the api port is the fleet-computed dev_port+1");
    assert!(!server.contains(&API_PORT.to_string()) || API_PORT == 4124, "the bare constant must not leak into fleet scaffolds");
    let opaline = std::fs::read_to_string(dir.path().join("opaline.json")).unwrap();
    assert!(opaline.contains("dev:api"), "the run panel offers the api server");
}

/// O8-29 regression lock: on fleet ports the frontend proxy target and
/// the backend listener must be the SAME computed port. The constant-era
/// code pointed the proxy at dev_port+1 and the listener at 8787 — every
/// /api call hit a void.
#[test]
fn fleet_scaffold_proxy_and_listener_share_the_computed_port() {
    let dir = tempfile::tempdir().unwrap();
    // dev_port 4100 — the fleet range where the bug was deterministic.
    scaffold(dir.path(), StackSpec { frontend: Frontend::Solid, backend: Backend::Hono }, None, "Fleet App", 4100).unwrap();
    let server = std::fs::read_to_string(dir.path().join("server/index.ts")).unwrap();
    let vite = std::fs::read_to_string(dir.path().join("vite.config.ts")).unwrap();
    assert!(server.contains("4101"), "listener on dev_port+1: {server}");
    assert!(vite.contains("http://127.0.0.1:4101"), "proxy targets the same port: {vite}");
    assert!(!vite.contains("8787"), "the constant never leaks into the proxy");
    assert!(!server.contains("8787"), "the constant never leaks into the listener");
}

#[test]
fn rescaffold_never_overwrites_agent_work() {
    let dir = tempfile::tempdir().unwrap();
    scaffold_into(dir.path(), StackSpec { frontend: Frontend::Solid, backend: Backend::None });
    std::fs::write(dir.path().join("src/pages/Home.tsx"), "// the agent's work").unwrap();
    let report = scaffold_into(dir.path(), StackSpec { frontend: Frontend::Solid, backend: Backend::None });
    assert!(report.written.iter().all(|p| p.file_name().unwrap() != "Home.tsx"),
        "the agent's file is never overwritten");
    assert_eq!(std::fs::read_to_string(dir.path().join("src/pages/Home.tsx")).unwrap(), "// the agent's work");
    assert!(!report.skipped.is_empty(), "existing files are reported as skipped");
}

#[test]
fn system_tokens_flow_into_the_scaffold() {
    let dir = tempfile::tempdir().unwrap();
    let sys_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studios/design-systems/onyx");
    let system = DesignSystem::load(&sys_dir).expect("onyx loads");
    scaffold(dir.path(), StackSpec { frontend: Frontend::Solid, backend: Backend::None }, Some(&system), "Onyx Site", 4123).unwrap();
    let tokens = std::fs::read_to_string(dir.path().join("src/tokens.css")).unwrap();
    assert!(tokens.contains("--accent: #d8ff3a"), "the system's paste-block IS the scaffold's tokens");
}

#[test]
fn app_prompt_carries_the_build_contract() {
    let dir = tempfile::tempdir().unwrap();
    let sys_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studios/design-systems/terra");
    let system = DesignSystem::load(&sys_dir).expect("terra loads");
    let layers = compose_app_prompt(Some(&system), StackSpec::recommended(), &[], None);
    let names: Vec<&str> = layers.iter().map(|l| l.name).collect();
    assert_eq!(names, vec!["charter", "design-system", "app-contract"], "the app stack is ordered");
    let prompt = opaline_design::compose::render(&layers);
    assert!(prompt.contains("npm run build"), "the build is contractual");
    assert!(prompt.contains("npm test"), "tests are contractual");
    assert!(prompt.contains("prefers-reduced-motion"), "motion respect survives");
    assert!(prompt.contains("public/models"), "3D embedding is contractual");
    assert!(prompt.contains("SolidJS"), "the stack is named in the charter");
    assert!(prompt.contains("How to apply the system in code"), "USAGE.md rides into app prompts");
    assert_feedback_doctrine(&prompt);
}

#[test]
fn bundled_systems_pass_the_v1_contract() {
    for id in ["alchemy", "onyx", "terra"] {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studios/design-systems").join(id);
        let system = DesignSystem::load(&dir)
            .unwrap_or_else(|e| panic!("bundled system {id} must pass its own contract: {e}"));
        assert_eq!(system.manifest.id, id);
        assert!(system.manifest.format == opaline_design::system::FORMAT, "{id}: manifest is v1");
        assert!(system.manifest.source.is_some(), "{id}: provenance declared");
        assert!(system.usage_md.is_some(), "{id}: USAGE.md ships");
    }
}
