//! Live probe: dump the measured input schemas of the Sound/Effect tools —
//! the wire shapes the executors in `execute.rs` must encode exactly.
//! Skips per tool when not installed. Run:
//! `cargo test -p opaline-game3d --test craft_schema_probe -- --nocapture`

use opaline_game3d::craft::{resolve_craft, CraftClient, CraftTool};

#[tokio::test]
async fn probe_sound_and_effect_schemas() -> anyhow::Result<()> {
    let ws = tempfile::tempdir()?.into_path();
    let wanted: [(CraftTool, Vec<&str>); 2] = [
        (
            CraftTool::Sound,
            vec!["bounce_mix", "session_new", "session_open", "bounce_export", "render"],
        ),
        (
            CraftTool::Effect,
            vec!["renderQueue.render", "render_preview", "project_new", "project_open", "render", "queue"],
        ),
    ];
    for (tool, wanted_names) in wanted {
        let Some(_) = resolve_craft(tool) else {
            eprintln!("{} not installed; schema probe skipped", tool.id());
            continue;
        };
        let client = CraftClient::spawn(tool, ws.as_path()).await?;
        for t in &client.connection().tools {
            let matches = match tool {
                CraftTool::Sound => ["new_session", "open_session", "save_session", "import_audio"].iter().any(|n| t.name.contains(n)),
                CraftTool::Effect => ["open_project", "save_project", "get_project"].iter().any(|n| t.name.contains(n)),
                _ => false,
            };
            if matches {
                println!("=== {} :: {} ===", tool.id(), t.name);
                println!("{}", serde_json::to_string_pretty(&t.input_schema)?);
            }
        }
    }
    Ok(())
}
