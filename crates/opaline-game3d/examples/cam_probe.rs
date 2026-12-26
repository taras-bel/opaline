#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let workspace = std::path::PathBuf::from(r"D:\g3d-test\blank");
    let pool = opaline_game3d::supervise::shared_pool();
    let backend = pool.open(&workspace).await?;
    // backend is up — the headless flip already ran inside spawn_backend.
    // Prove rendering still works on demand: a screenshot after keep_rendering=false.
    let shot = std::env::temp_dir().join("opaline-headless-check.png");
    let info = backend.client.screenshot(&shot, 640, 360).await?;
    println!("screenshot after headless: {} bytes in {}ms", info.bytes, info.milliseconds);
    let pose = backend.client.get_camera().await?;
    println!("camera still answers: {:?}", pose);
    Ok(())
}
