#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // the supervisor path: backend pool owns the editor lifecycle
    let workspace = std::path::PathBuf::from(r"D:\g3d-test\blank");
    let pool = opaline_game3d::supervise::shared_pool();
    let backend = pool.open(&workspace).await?;
    let client = &backend.client;
    let pose = client.get_camera().await?;
    println!("pose: x={:.2} y={:.2} z={:.2} yaw={:.3} pitch={:.3}", pose.x, pose.y, pose.z, pose.yaw, pose.pitch);
    client.set_camera([pose.x, pose.y, pose.z + 2.0], pose.yaw, pose.pitch).await?;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let pose2 = client.get_camera().await?;
    println!("after +2z: x={:.2} y={:.2} z={:.2}", pose2.x, pose2.y, pose2.z);
    client.set_camera([pose.x, pose.y, pose.z], pose.yaw, pose.pitch).await?;
    println!("restored");
    // play control sanity: pause must error politely or report state
    match client.play_control("pause").await {
        Ok(v) => println!("pause: {v}"),
        Err(e) => println!("pause refused (expected, not in PIE): {e}"),
    }
    Ok(())
}
