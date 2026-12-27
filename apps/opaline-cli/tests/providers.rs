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


/// O3-10 key hygiene assertion: after a write, the key is either migrated
/// into the OS keychain — the file carries only the sentinel and plaintext
/// appears nowhere in the raw text — or honestly degraded to plaintext
/// because the machine has no keychain service (headless linux CI). The
/// one impossible state is a silent drop. Tests namespace the keychain
/// service per-run so a test key can never clobber a developer's real
/// provider credential under the same provider id.
fn assert_key_hygiene(config_dir: &Path, provider_id: &str, plaintext: &str, service: &str) {
    let raw = std::fs::read_to_string(config_dir.join("config.json")).expect("config readable");
    let config: serde_json::Value = serde_json::from_str(&raw).expect("valid json");
    let entry = config["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == provider_id)
        .expect("provider present")
        .clone();
    let in_file = entry["api_key"].as_str().unwrap_or("");
    if in_file == "keychain" {
        assert!(!raw.contains(plaintext), "migrated yet plaintext still in the file");
        let stored = keyring::Entry::new(service, provider_id)
            .ok()
            .and_then(|e| e.get_password().ok());
        assert_eq!(stored.as_deref(), Some(plaintext), "the keychain carries the migrated key");
    } else {
        assert_eq!(in_file, plaintext, "either the sentinel or honest plaintext fallback, never a silent drop");
        assert!(
            cfg!(target_os = "linux"),
            "windows/macos always ship a keychain — plaintext here means migration silently broke"
        );
    }
}

fn test_service(name: &str) -> String {
    format!("opaline-test-{name}-{}", std::process::id())
}

fn cleanup_keychain(service: &str, ids: &[&str]) {
    for id in ids {
        if let Ok(entry) = keyring::Entry::new(service, id) {
            let _ = entry.delete_credential();
        }
    }
}

#[test]
fn add_zai_writes_entry_and_degrades_honestly_on_bad_key() {
    let tmp = tempfile::tempdir().unwrap();
    let config_dir = tmp.path();

    let service = test_service("add-zai");
    let out = opaline_env(config_dir, &["providers", "add", "zai", "--api-key", "fake"], &[("OPALINE_KEYCHAIN_SERVICE", &service)]);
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
    assert_eq!(entry["enabled"], true);
    assert_eq!(entry["models"], serde_json::json!([]), "fake key — no models fetched");
    assert_key_hygiene(config_dir, "zai", "fake", &service);

    // The failure is reported honestly, not hidden.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("model fetch failed"), "honest degradation on stderr: {stderr}");
    cleanup_keychain(&service, &["zai"]);
}

#[test]
fn duplicate_refuses_overwrite_unless_forced() {
    let tmp = tempfile::tempdir().unwrap();
    let config_dir = tmp.path();

    let service = test_service("duplicate");
    let env = [("OPALINE_KEYCHAIN_SERVICE", service.as_str())];
    let out = opaline_env(config_dir, &["providers", "add", "zai", "--api-key", "first-key"], &env);
    assert!(out.status.success(), "first add: {}", String::from_utf8_lossy(&out.stderr));

    // Second add without --force fails before any network — honest refusal.
    let out = opaline_env(config_dir, &["providers", "add", "zai", "--api-key", "second-key"], &env);
    assert!(!out.status.success(), "duplicate without --force must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--force"), "refusal points at the escape hatch: {stderr}");
    // The original key survives the refusal.
    assert_key_hygiene(config_dir, "zai", "first-key", &service);
    let config = config_json(config_dir);
    assert_eq!(config["providers"].as_array().unwrap().len(), 1);

    // With --force the entry is replaced.
    let out = opaline_env(config_dir, &["providers", "add", "zai", "--api-key", "second-key", "--force"], &env);
    assert!(out.status.success(), "forced add: {}", String::from_utf8_lossy(&out.stderr));
    assert_key_hygiene(config_dir, "zai", "second-key", &service);
    let config = config_json(config_dir);
    assert_eq!(config["providers"].as_array().unwrap().len(), 1, "force replaces, never duplicates");
    cleanup_keychain(&service, &["zai"]);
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
    let service = test_service("env-key");
    let out = opaline_env(
        tmp.path(),
        &["providers", "add", "zai-openai"],
        &[("ZAI_API_KEY", "env-key"), ("OPALINE_KEYCHAIN_SERVICE", &service)],
    );
    assert!(out.status.success(), "env-keyed add: {}", String::from_utf8_lossy(&out.stderr));
    let config = config_json(tmp.path());
    let entry = &config["providers"][0];
    assert_eq!(entry["id"], "zai-openai");
    // "open-ai-compatible" is not a typo: serde kebab-case splits OpenAiCompatible
    // at every capital. The wire spelling "openai-compatible" is the registry's
    // domain; this is the config file's, and roundtrips through serde alone.
    assert_eq!(entry["kind"], "open-ai-compatible");
    assert_eq!(entry["base_url"], "https://api.z.ai/api/coding/paas/v4");
    assert_key_hygiene(tmp.path(), "zai-openai", "env-key", &service);
    cleanup_keychain(&service, &["zai-openai"]);
}
