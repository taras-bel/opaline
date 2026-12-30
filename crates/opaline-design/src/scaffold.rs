//! The scaffold: a full compiled project (frontend on the user's chosen
//! stack, optional backend) generated into the workspace in one call.
//! The agent then works on REAL code — build, tests and the dev server
//! are npm scripts the run panel drives — while the studio's contract
//! (tokens, transitions, media embeds, the studio hook) is already
//! wired, so verification has teeth from the first frame.
//!
//! Templates are compile-time embedded (include_str!): the exe-relative
//! content walk was a CI bug class, and templates are exactly the kind
//! of content that walks went wrong on.

use crate::stack::{Backend, Frontend, StackSpec, API_PORT};
use crate::system::DesignSystem;
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const PACKAGE_JSON: &str = "package.json";

const GITIGNORE: &str = include_str!("../templates/common/.gitignore");
const STUDIO_TS: &str = include_str!("../templates/common/studio.ts");
const TRANSITIONS_TS: &str = include_str!("../templates/common/transitions.ts");
const TRANSITIONS_CSS: &str = include_str!("../templates/common/transitions.css");

const SOLID_PACKAGE: &str = include_str!("../templates/solid/package.json");
const SOLID_VITE: &str = include_str!("../templates/solid/vite.config.ts");
const SOLID_VITEST: &str = include_str!("../templates/solid/vitest.config.ts");
const SOLID_TSCONFIG: &str = include_str!("../templates/solid/tsconfig.json");
const SOLID_INDEX_HTML: &str = include_str!("../templates/solid/index.html");
const SOLID_INDEX_TSX: &str = include_str!("../templates/solid/src/index.tsx");
const SOLID_APP_CSS: &str = include_str!("../templates/solid/src/app.css");
const SOLID_HOME: &str = include_str!("../templates/solid/src/pages/Home.tsx");
const SOLID_HOME_CONTENT: &str = include_str!("../templates/solid/src/pages/HomeContent.tsx");
const SOLID_ABOUT: &str = include_str!("../templates/solid/src/pages/About.tsx");
const SOLID_MEDIA: &str = include_str!("../templates/solid/src/lib/media.tsx");
const SOLID_TEST: &str = include_str!("../templates/solid/src/App.test.tsx");

const REACT_PACKAGE: &str = include_str!("../templates/react/package.json");
const REACT_VITE: &str = include_str!("../templates/react/vite.config.ts");
const REACT_VITEST: &str = include_str!("../templates/react/vitest.config.ts");
const REACT_TSCONFIG: &str = include_str!("../templates/react/tsconfig.json");
const REACT_INDEX_HTML: &str = include_str!("../templates/react/index.html");
const REACT_MAIN: &str = include_str!("../templates/react/src/main.tsx");
const REACT_APP_CSS: &str = include_str!("../templates/react/src/app.css");
const REACT_HOME: &str = include_str!("../templates/react/src/pages/Home.tsx");
const REACT_HOME_CONTENT: &str = include_str!("../templates/react/src/pages/HomeContent.tsx");
const REACT_ABOUT: &str = include_str!("../templates/react/src/pages/About.tsx");
const REACT_MEDIA: &str = include_str!("../templates/react/src/lib/media.tsx");
const REACT_TEST: &str = include_str!("../templates/react/src/App.test.tsx");

const VUE_PACKAGE: &str = include_str!("../templates/vue/package.json");
const VUE_VITE: &str = include_str!("../templates/vue/vite.config.ts");
const VUE_VITEST: &str = include_str!("../templates/vue/vitest.config.ts");
const VUE_TSCONFIG: &str = include_str!("../templates/vue/tsconfig.json");
const VUE_INDEX_HTML: &str = include_str!("../templates/vue/index.html");
const VUE_MAIN: &str = include_str!("../templates/vue/src/main.ts");
const VUE_APP_CSS: &str = include_str!("../templates/vue/src/app.css");
const VUE_APP_VUE: &str = include_str!("../templates/vue/src/App.vue");
const VUE_HOME: &str = include_str!("../templates/vue/src/pages/Home.vue");
const VUE_ABOUT: &str = include_str!("../templates/vue/src/pages/About.vue");
const VUE_SHOWREEL: &str = include_str!("../templates/vue/src/lib/Showreel.vue");
const VUE_MODEL3D: &str = include_str!("../templates/vue/src/lib/Model3D.vue");
const VUE_TEST: &str = include_str!("../templates/vue/src/App.test.ts");

const VANILLA_PACKAGE: &str = include_str!("../templates/vanilla/package.json");
const VANILLA_VITE: &str = include_str!("../templates/vanilla/vite.config.ts");
const VANILLA_VITEST: &str = include_str!("../templates/vanilla/vitest.config.ts");
const VANILLA_TSCONFIG: &str = include_str!("../templates/vanilla/tsconfig.json");
const VANILLA_INDEX_HTML: &str = include_str!("../templates/vanilla/index.html");
const VANILLA_MAIN: &str = include_str!("../templates/vanilla/src/main.ts");
const VANILLA_APP_CSS: &str = include_str!("../templates/vanilla/src/app.css");
const VANILLA_MEDIA: &str = include_str!("../templates/vanilla/src/lib/media.ts");
const VANILLA_TEST: &str = include_str!("../templates/vanilla/src/main.test.ts");

const NEXT_PACKAGE: &str = include_str!("../templates/next/package.json");
const NEXT_CONFIG: &str = include_str!("../templates/next/next.config.mjs");
const NEXT_TSCONFIG: &str = include_str!("../templates/next/tsconfig.json");
const NEXT_LAYOUT: &str = include_str!("../templates/next/app/layout.tsx");
const NEXT_PAGE: &str = include_str!("../templates/next/app/page.tsx");
const NEXT_HOME_CONTENT: &str = include_str!("../templates/next/app/HomeContent.tsx");
const NEXT_ABOUT: &str = include_str!("../templates/next/app/about/page.tsx");
const NEXT_GLOBALS: &str = include_str!("../templates/next/app/globals.css");
const NEXT_STUDIO_CLIENT: &str = include_str!("../templates/next/app/studio-client.tsx");
const NEXT_MEDIA: &str = include_str!("../templates/next/src/lib/media.tsx");
const NEXT_TEST: &str = include_str!("../templates/next/__tests__/page.test.tsx");
const NEXT_VITEST: &str = include_str!("../templates/next/vitest.config.ts");

const HONO_SERVER: &str = include_str!("../templates/backend/hono/index.ts");
const EXPRESS_SERVER: &str = include_str!("../templates/backend/express/index.ts");

/// The project carries a compiled scaffold when package.json exists.
pub fn is_scaffolded(root: &Path) -> bool {
    root.join(PACKAGE_JSON).is_file()
}

/// What the scaffold produced — the UI reports these, the agent works on
/// them. `skipped` lists files that already existed and were left alone:
/// the scaffold never overwrites the agent's work.
#[derive(Debug, Clone)]
pub struct ScaffoldReport {
    pub written: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
}

/// Substitute the placeholders. Templates carry exactly three, all plain
/// string replaces — no templating engine, nothing to learn.
fn fill(template: &str, name: &str, system_id: &str, api_port: u16) -> String {
    template
        .replace("{{NAME}}", name)
        .replace("{{SYSTEM_ID}}", system_id)
        .replace("{{API_PORT}}", &api_port.to_string())
}

/// One file of the plan: target path (project-relative) and its content.
struct FilePlan {
    rel: &'static str,
    content: String,
}

fn frontend_files(stack: StackSpec, name: &str, system_id: &str, api_port: u16) -> Vec<FilePlan> {
    let mut v = vec![
        FilePlan { rel: ".gitignore", content: GITIGNORE.into() },
        FilePlan { rel: "src/lib/transitions.ts", content: TRANSITIONS_TS.into() },
        FilePlan { rel: "src/lib/transitions.css", content: TRANSITIONS_CSS.into() },
        // The studio hook rides at src/lib for every stack; Next imports
        // it from its client wrapper.
        FilePlan { rel: "src/lib/studio.ts", content: fill(STUDIO_TS, name, system_id, api_port) },
        FilePlan { rel: "public/media/.gitkeep", content: String::new() },
        FilePlan { rel: "public/models/.gitkeep", content: String::new() },
    ];
    match stack.frontend {
        Frontend::Solid => {
            v.push(FilePlan { rel: PACKAGE_JSON, content: fill(SOLID_PACKAGE, name, "", api_port) });
            v.push(FilePlan { rel: "vite.config.ts", content: fill(SOLID_VITE, name, system_id, api_port) });
            v.push(FilePlan { rel: "vitest.config.ts", content: fill(SOLID_VITEST, name, system_id, api_port) });
            v.push(FilePlan { rel: "tsconfig.json", content: SOLID_TSCONFIG.into() });
            v.push(FilePlan { rel: "index.html", content: fill(SOLID_INDEX_HTML, name, system_id, api_port) });
            v.push(FilePlan { rel: "src/index.tsx", content: fill(SOLID_INDEX_TSX, name, system_id, api_port) });
            v.push(FilePlan { rel: "src/app.css", content: SOLID_APP_CSS.into() });
            v.push(FilePlan { rel: "src/pages/Home.tsx", content: SOLID_HOME.into() });
            v.push(FilePlan { rel: "src/pages/HomeContent.tsx", content: SOLID_HOME_CONTENT.into() });
            v.push(FilePlan { rel: "src/pages/About.tsx", content: SOLID_ABOUT.into() });
            v.push(FilePlan { rel: "src/lib/media.tsx", content: SOLID_MEDIA.into() });
            v.push(FilePlan { rel: "src/App.test.tsx", content: SOLID_TEST.into() });
        }
        Frontend::React => {
            v.push(FilePlan { rel: PACKAGE_JSON, content: fill(REACT_PACKAGE, name, "", api_port) });
            v.push(FilePlan { rel: "vite.config.ts", content: fill(REACT_VITE, name, system_id, api_port) });
            v.push(FilePlan { rel: "vitest.config.ts", content: fill(REACT_VITEST, name, system_id, api_port) });
            v.push(FilePlan { rel: "tsconfig.json", content: REACT_TSCONFIG.into() });
            v.push(FilePlan { rel: "index.html", content: fill(REACT_INDEX_HTML, name, system_id, api_port) });
            v.push(FilePlan { rel: "src/main.tsx", content: fill(REACT_MAIN, name, system_id, api_port) });
            v.push(FilePlan { rel: "src/app.css", content: REACT_APP_CSS.into() });
            v.push(FilePlan { rel: "src/pages/Home.tsx", content: REACT_HOME.into() });
            v.push(FilePlan { rel: "src/pages/HomeContent.tsx", content: REACT_HOME_CONTENT.into() });
            v.push(FilePlan { rel: "src/pages/About.tsx", content: REACT_ABOUT.into() });
            v.push(FilePlan { rel: "src/lib/media.tsx", content: REACT_MEDIA.into() });
            v.push(FilePlan { rel: "src/App.test.tsx", content: REACT_TEST.into() });
        }
        Frontend::Vue => {
            v.push(FilePlan { rel: PACKAGE_JSON, content: fill(VUE_PACKAGE, name, "", api_port) });
            v.push(FilePlan { rel: "vite.config.ts", content: fill(VUE_VITE, name, system_id, api_port) });
            v.push(FilePlan { rel: "vitest.config.ts", content: fill(VUE_VITEST, name, system_id, api_port) });
            v.push(FilePlan { rel: "tsconfig.json", content: VUE_TSCONFIG.into() });
            v.push(FilePlan { rel: "index.html", content: fill(VUE_INDEX_HTML, name, system_id, api_port) });
            v.push(FilePlan { rel: "src/main.ts", content: fill(VUE_MAIN, name, system_id, api_port) });
            v.push(FilePlan { rel: "src/app.css", content: VUE_APP_CSS.into() });
            v.push(FilePlan { rel: "src/App.vue", content: VUE_APP_VUE.into() });
            v.push(FilePlan { rel: "src/pages/Home.vue", content: VUE_HOME.into() });
            v.push(FilePlan { rel: "src/pages/About.vue", content: VUE_ABOUT.into() });
            v.push(FilePlan { rel: "src/lib/Showreel.vue", content: VUE_SHOWREEL.into() });
            v.push(FilePlan { rel: "src/lib/Model3D.vue", content: VUE_MODEL3D.into() });
            v.push(FilePlan { rel: "src/App.test.ts", content: VUE_TEST.into() });
        }
        Frontend::Vanilla => {
            v.push(FilePlan { rel: PACKAGE_JSON, content: fill(VANILLA_PACKAGE, name, "", api_port) });
            v.push(FilePlan { rel: "vite.config.ts", content: fill(VANILLA_VITE, name, system_id, api_port) });
            v.push(FilePlan { rel: "vitest.config.ts", content: fill(VANILLA_VITEST, name, system_id, api_port) });
            v.push(FilePlan { rel: "tsconfig.json", content: VANILLA_TSCONFIG.into() });
            v.push(FilePlan { rel: "index.html", content: fill(VANILLA_INDEX_HTML, name, system_id, api_port) });
            v.push(FilePlan { rel: "src/main.ts", content: fill(VANILLA_MAIN, name, system_id, api_port) });
            v.push(FilePlan { rel: "src/app.css", content: VANILLA_APP_CSS.into() });
            v.push(FilePlan { rel: "src/lib/media.ts", content: VANILLA_MEDIA.into() });
            v.push(FilePlan { rel: "src/main.test.ts", content: VANILLA_TEST.into() });
        }
        Frontend::Next => {
            v.push(FilePlan { rel: PACKAGE_JSON, content: fill(NEXT_PACKAGE, name, "", api_port) });
            v.push(FilePlan { rel: "next.config.mjs", content: fill(NEXT_CONFIG, name, system_id, api_port) });
            v.push(FilePlan { rel: "tsconfig.json", content: NEXT_TSCONFIG.into() });
            v.push(FilePlan { rel: "app/layout.tsx", content: fill(NEXT_LAYOUT, name, system_id, api_port) });
            v.push(FilePlan { rel: "app/page.tsx", content: NEXT_PAGE.into() });
            v.push(FilePlan { rel: "app/HomeContent.tsx", content: NEXT_HOME_CONTENT.into() });
            v.push(FilePlan { rel: "app/about/page.tsx", content: NEXT_ABOUT.into() });
            v.push(FilePlan { rel: "app/globals.css", content: NEXT_GLOBALS.into() });
            v.push(FilePlan { rel: "app/studio-client.tsx", content: fill(NEXT_STUDIO_CLIENT, name, system_id, api_port) });
            v.push(FilePlan { rel: "app/view-transitions.css", content: TRANSITIONS_CSS.into() });
            v.push(FilePlan { rel: "src/lib/media.tsx", content: NEXT_MEDIA.into() });
            v.push(FilePlan { rel: "__tests__/page.test.tsx", content: NEXT_TEST.into() });
            v.push(FilePlan { rel: "vitest.config.ts", content: NEXT_VITEST.into() });
        }
    }
    v
}

/// The token stylesheet: the system's paste-block, or a minimal honest
/// fallback when the project rides no system (unbranded apps exist).
fn tokens_css(system: Option<&DesignSystem>) -> String {
    match system {
        Some(sys) => format!(
            "/* {} — the :root contract, generated from the design system.\n   Every component references var(--…); a raw hex here is a\n   contract violation the inspector flags. */\n{}\n",
            sys.manifest.name,
            sys.root_block()
        ),
        None => "/* Unbranded project — no design system selected.\n   Pick one in the design view to give this app a token contract. */\n:root {\n  --bg: #ffffff;\n  --fg: #111111;\n}\n".into(),
    }
}

/// Backend additions: the server file plus the dependency/script
/// injections into package.json.
fn backend_files(stack: StackSpec, api_port: u16) -> Vec<(String, serde_json::Value)> {
    let mut inject = Vec::new();
    match stack.backend {
        Backend::None => {}
        Backend::Hono => {
            inject.push((
                "server/index.ts".into(),
                serde_json::Value::String(fill(HONO_SERVER, "", "", api_port)),
            ));
            inject.push((
                "deps".into(),
                serde_json::json!({
                    "add": { "hono": "^4.6.0", "@hono/node-server": "^1.13.0" },
                    "dev": { "tsx": "^4.19.0" }
                }),
            ));
        }
        Backend::Express => {
            inject.push((
                "server/index.ts".into(),
                serde_json::Value::String(fill(EXPRESS_SERVER, "", "", api_port)),
            ));
            inject.push((
                "deps".into(),
                serde_json::json!({
                    "add": { "express": "^4.21.0" },
                    "dev": { "@types/express": "^4.17.0", "tsx": "^4.19.0" }
                }),
            ));
        }
    }
    inject
}

/// Generate the project into `root`. Never overwrites an existing file —
/// re-scaffolding after the agent has worked is safe by construction.
/// `dev_port` is the fleet workspace's own port: it is baked into the dev
/// scripts so the design view KNOWS the URL without parsing vite output
/// (strictPort makes a busy port an honest failure, not silent drift).
pub fn scaffold(
    root: &Path,
    stack: StackSpec,
    system: Option<&DesignSystem>,
    name: &str,
    dev_port: u16,
) -> Result<ScaffoldReport> {
    let api_port = dev_port.saturating_add(1);
    let system_id = system.map(|s| s.manifest.id.as_str()).unwrap_or("none");
    let slug = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>();
    let slug = slug.trim_matches('-').to_string();
    let name_for_template = if slug.is_empty() { "design-app".to_string() } else { slug };

    // Sorted by target for deterministic reports and tests.
    let mut plans: BTreeMap<String, String> = BTreeMap::new();
    for f in frontend_files(stack, &name_for_template, system_id, api_port) {
        plans.insert(f.rel.to_string(), f.content);
    }
    plans.insert("src/tokens.css".into(), tokens_css(system));
    plans.insert("README.md".into(), readme(stack, system, name));

    // Backend: server file + package.json injection.
    let mut package: serde_json::Value = serde_json::from_str(&plans[PACKAGE_JSON].clone())?;
    // The scripts are the studio's contract with the run panel: the dev
    // server on the workspace port, build and test one-shots. Composed
    // here rather than in the templates because the port is per-project.
    {
        use serde_json::json;
        let mut scripts = serde_json::Map::new();
        match stack.frontend {
            Frontend::Next => {
                scripts.insert("dev".into(), json!(format!("next dev -p {dev_port}")));
                scripts.insert("start".into(), json!(format!("next start -p {dev_port}")));
            }
            _ => {
                scripts.insert("dev".into(), json!(format!("vite --port {dev_port} --strictPort")));
                scripts.insert("preview".into(), json!(format!("vite preview --port {dev_port}")));
            }
        }
        let build = if stack.frontend == Frontend::Next { "next build" } else { "vite build" };
        scripts.insert("build".into(), json!(build));
        scripts.insert("test".into(), json!("vitest run"));
        if stack.backend != Backend::None {
            scripts.insert("dev:api".into(), json!("tsx watch server/index.ts"));
        }
        package["scripts"] = serde_json::Value::Object(scripts);
    }
    let mut server_file: Option<String> = None;
    // The fleet port math, not the constant: the frontend proxy template was
// filled with api_port (dev_port+1) above — baking API_PORT here instead
// pointed the hono listener at 8787 while the proxy aimed at dev_port+1,
// and on fleet ports those never coincide. The proxy hit a void.
for (kind, value) in backend_files(stack, api_port) {
        match kind.as_str() {
            "deps" => {
                if let Some(add) = value.get("add").and_then(|v| v.as_object()) {
                    for (k, v) in add {
                        package["dependencies"][k] = v.clone();
                    }
                }
                if let Some(dev) = value.get("dev").and_then(|v| v.as_object()) {
                    for (k, v) in dev {
                        package["devDependencies"][k] = v.clone();
                    }
                }
                let script = serde_json::json!("tsx watch server/index.ts");
                package["scripts"]["dev:api"] = script;
            }
            _ => server_file = value.as_str().map(str::to_string),
        }
    }
    plans.insert(PACKAGE_JSON.into(), serde_json::to_string_pretty(&package)?);
    if let Some(server) = server_file {
        plans.insert("server/index.ts".into(), server);
    }

    // opaline.json: the run panel's actions — dev server first, build and
    // test one-shots. The agent (and the user) run everything from here.
    let mut run = vec![
        serde_json::json!({ "name": "dev", "command": "npm run dev", "mode": "non-concurrent" }),
        serde_json::json!({ "name": "build", "command": "npm run build" }),
        serde_json::json!({ "name": "test", "command": "npm test" }),
    ];
    if stack.backend != Backend::None {
        run.insert(1, serde_json::json!({ "name": "dev:api", "command": "npm run dev:api", "mode": "non-concurrent" }));
    }
    plans.insert("opaline.json".into(), serde_json::json!({ "scripts": { "run": run } }).to_string());

    // Write, never overwriting.
    let mut report = ScaffoldReport { written: Vec::new(), skipped: Vec::new() };
    for (rel, content) in &plans {
        let target = root.join(rel);
        if target.exists() {
            report.skipped.push(target);
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, content)?;
        report.written.push(target);
    }
    Ok(report)
}

fn readme(stack: StackSpec, system: Option<&DesignSystem>, name: &str) -> String {
    let system_line = system
        .map(|s| format!("**Design system:** {} ({})\n", s.manifest.name, s.manifest.id))
        .unwrap_or_else(|| "**Design system:** none selected yet\n".into());
    format!(
        "# {name}\n\n{} · {}\n{system_line}\n## Commands\n\n- `npm install` — once, after scaffolding\n- `npm run dev` — the dev server\n{}- `npm run build` — production build\n- `npm test` — the test suite\n\n## Studio contract\n\n- `src/tokens.css` is the design system's token contract — components reference `var(--…)` only.\n- `src/lib/transitions.ts` is the hard-transition API; its CSS carries the motion signature.\n- `src/lib/studio.ts` installs the studio hook the design view verifies.\n- Media rides in `public/media/` (video) and `public/models/` (3D).\n",
        stack.frontend.label(),
        stack.backend.label(),
        if stack.backend != Backend::None { "- `npm run dev:api` — the API server (vite proxies /api to it)\n" } else { "" },
    )
}
