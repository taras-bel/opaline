//! `opaline providers add` against a temp config — the preset-to-config
//! path end to end. The fake key makes the live model fetch fail against
//! the real z.ai, which is exactly the honest-degradation path the
//! command is designed around: entry written, models empty, error printed.

use std::path::Path;
use std::process::Command;

fn opaline(config_dir: &Path, args: &[&str]) -> std::process::Output {
    opaline_env(config_dir, args, &[])
}

fn opaline_env(config_dir: &Path, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_opaline"));
    cmd.args(args).env("OPALINE_CONFIG_DIR", config_dir);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().expect("opaline binary runs")
}

fn config_json(config_dir: &Path) -> serde_json::Value {
    let text = std::fs::read_to_string(config_dir.join("config.json")).expect("config.json written");
    serde_json::from_str(&text).expect("config is valid json")
}

#[test]
fn add_zai_writes_entry_and_degrades_honestly_on_bad_key() {
    let tmp = tempfile::tempdir().unwrap();
    let config_dir = tmp.path();

    let out = opaline(config_dir, &["providers", "add", "zai", "--api-key", "fake"]);
    assert!(out.status.success(), "add must succeed even when the fetch fails: {}", String::from_utf8_lossy(&out.stderr));

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("zai"), "confirmation names the provider: {stdout}");

    // The config carries the full preset mapping.
    let config = config_json(config_dir);
    let entry = &config["providers"][0];
    assert_eq!(entry["id"], "zai");
    assert_eq!(entry["kind"], "anthropic");
    // The /v1 suffix is deliberate: z.ai documents the bare path in the
    // anthropic-SDK convention; opaline's client appends /messages itself.
    assert_eq!(entry["base_url"], "https://api.z.ai/api/anthropic/v1");
    assert_eq!(entry["api_key"], "fake");
    assert_eq!(entry["enabled"], true);
    assert_eq!(entry["models"], serde_json::json!([]), "fake key — no models fetched");

    // The failure is reported honestly, not hidden.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("model fetch failed"), "honest degradation on stderr: {stderr}");
}

#[test]
fn duplicate_refuses_overwrite_unless_forced() {
    let tmp = tempfile::tempdir().unwrap();
    let config_dir = tmp.path();

    let out = opaline(config_dir, &["providers", "add", "zai", "--api-key", "first-key"]);
    assert!(out.status.success(), "first add: {}", String::from_utf8_lossy(&out.stderr));

    // Second add without --force fails before any network — honest refusal.
    let out = opaline(config_dir, &["providers", "add", "zai", "--api-key", "second-key"]);
    assert!(!out.status.success(), "duplicate without --force must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--force"), "refusal points at the escape hatch: {stderr}");
    // The original key survives the refusal.
    let config = config_json(config_dir);
    assert_eq!(config["providers"][0]["api_key"], "first-key");
    assert_eq!(config["providers"].as_array().unwrap().len(), 1);

    // With --force the entry is replaced.
    let out = opaline(config_dir, &["providers", "add", "zai", "--api-key", "second-key", "--force"]);
    assert!(out.status.success(), "forced add: {}", String::from_utf8_lossy(&out.stderr));
    let config = config_json(config_dir);
    assert_eq!(config["providers"][0]["api_key"], "second-key");
    assert_eq!(config["providers"].as_array().unwrap().len(), 1, "force replaces, never duplicates");
}

#[test]
fn unknown_preset_is_an_honest_error_listing_valid_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let out = opaline(tmp.path(), &["providers", "add", "bogus", "--api-key", "fake"]);
    assert!(!out.status.success(), "unknown preset must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("zai-openai"), "error lists valid presets: {stderr}");
    assert!(!tmp.path().join("config.json").exists(), "no config written on failure");
}

#[test]
fn api_key_falls_back_to_vendor_env_var() {
    let tmp = tempfile::tempdir().unwrap();
    // zai-openai is a wire variant of the same vendor — ZAI_API_KEY, the
    // vendor's one key, must reach it without a flag or a prompt.
    let out = opaline_env(tmp.path(), &["providers", "add", "zai-openai"], &[("ZAI_API_KEY", "env-key")]);
    assert!(out.status.success(), "env-keyed add: {}", String::from_utf8_lossy(&out.stderr));
    let config = config_json(tmp.path());
    let entry = &config["providers"][0];
    assert_eq!(entry["id"], "zai-openai");
    // "open-ai-compatible" is not a typo: serde kebab-case splits OpenAiCompatible
    // at every capital. The wire spelling "openai-compatible" is the registry's
    // domain; this is the config file's, and roundtrips through serde alone.
    assert_eq!(entry["kind"], "open-ai-compatible");
    assert_eq!(entry["base_url"], "https://api.z.ai/api/coding/paas/v4");
    assert_eq!(entry["api_key"], "env-key");
}
