//! Live probe: dump the whole hidden project tree after importing a
//! multi-fragment GLB — where does the conversion actually land?
use opaline_game3d::resolve::resolve_pulsar;
use opaline_game3d::supervise;
use serde_json::json;

#[tokio::test]
async fn probe_fragment_import_tree() -> anyhow::Result<()> {
    if resolve_pulsar().is_none() {
        eprintln!("pulsar not installed; probe skipped");
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let project = opaline_game3d::project::hidden_project_dir(dir.path());
    std::fs::create_dir_all(project.join("assets"))?;
    let glb = dir.path().join("build/meshes/frag_probe.glb");
    std::fs::create_dir_all(glb.parent().unwrap())?;
    let fragments = opaline_model3d::fracture_box([1.0; 3], 6, 9, opaline_model3d::Preset::Rubble);
    let parts: Vec<opaline_model3d::Part> = fragments
        .into_iter()
        .enumerate()
        .map(|(i, mesh)| opaline_model3d::Part {
            mesh,
            translation: [0.0; 3],
            rotation: [0.0; 3],
            scale: [1.0; 3],
            material_slot: "rubble".into(),
        })
        .collect();
    opaline_model3d::write_glb_parts(&parts, &glb)?;
    let staged = project.join("assets").join("frag_probe.glb");
    std::fs::copy(&glb, &staged)?;

    let backend = supervise::shared_pool().open(dir.path()).await?;
    backend
        .client
        .connection()
        .call_tool_result("asset_import_source", json!({"path": "assets/frag_probe.glb"}))
        .await?;
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    eprintln!("=== project tree ===");
    fn walk(dir: &std::path::Path, depth: usize) -> anyhow::Result<()> {
        for entry in std::fs::read_dir(dir)?.flatten() {
            let path = entry.path();
            eprintln!("{}{}", "  ".repeat(depth), path.display());
            if path.is_dir() && depth < 4 {
                walk(&path, depth + 1)?;
            }
        }
        Ok(())
    }
    walk(&project, 0)?;
    supervise::shared_pool().shutdown_blocking();
    Ok(())
}
