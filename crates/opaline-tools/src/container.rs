//! Container operations for agents: build images, run containers, exec,
//! inspect, clean up — the container half of real development work.
//!
//! Engine-agnostic by construction: the `docker` CLI is the universal
//! interface — Docker Desktop, Kiri, OrbStack, podman-docker and every
//! Rust-native engine all speak it, so the engine underneath is the user's
//! choice, not ours. Resolution order: OPALINE_CONTAINER_CLI env, then
//! `docker` on PATH.
//!
//! The schema is STRUCTURED, not a shell passthrough: mounts, ports and
//! env are data, so validation happens before anything reaches the
//! engine. The guard rails this buys:
//!
//! - Mounting the docker socket is refused outright, always — a container
//!   with `/var/run/docker.sock` is root on the host, which defeats every
//!   other control we have.
//! - Sensitive host paths (~/.ssh, ~/.aws, ~/.opaline with its API keys,
//!   system roots) are refused outright, always.
//! - Workspace mounts are free — mounting the project into the container
//!   is the canonical dev workflow. Other host paths classify Destructive
//!   and the permission engine decides.
//!
//! Compose and swarm are deliberately out of scope for v1; the shell tool
//! remains the escape hatch, classified by the command classifier.

use crate::framework::{cap_output, error_output, RiskClass, Tool, ToolContext, ToolOutput, SEARCH_CAP};
use opaline_providers::ToolSpec;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Binary resolution: explicit env, then PATH. No managed install — a
/// container engine is a system component the user chooses, not a tool
/// we bundle.
fn resolve_engine() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("OPALINE_CONTAINER_CLI") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
    }
    for candidate in ["docker"] {
        if which_engine(candidate) {
            return Some(PathBuf::from(candidate));
        }
    }
    None
}

fn which_engine(name: &str) -> bool {
    std::process::Command::new(name)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

const MISSING_ENGINE_MSG: &str = "no container engine found — install Docker Desktop or any \
     docker-CLI-compatible engine (Kiri, OrbStack, podman). The `container` tool drives \
     whichever engine is on PATH; set OPALINE_CONTAINER_CLI to override.";

/// Paths that must never enter a container, in either direction. The
/// docker socket first: mounting it is a full host-root escape, the
/// classic container-breakout. The rest are credential stores — opaline's
/// own config holds provider API keys, the others are the standard
/// cloud/ssh/agent keychains.
fn sensitive_host_path(path: &str) -> Option<&'static str> {
    let norm = path.replace('\\', "/").to_lowercase();
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default()
        .replace('\\', "/")
        .to_lowercase();
    if norm.contains("docker.sock") || norm.contains("docker_engine") {
        return Some("the docker socket inside a container is root on the host");
    }
    let sensitive_suffixes = [
        "/.ssh", "/.gnupg", "/.aws", "/.azure", "/.kube", "/.docker/config.json", "/.opaline",
    ];
    for suffix in sensitive_suffixes {
        if norm.ends_with(suffix) || norm.contains(&format!("{suffix}/")) {
            return Some("credential/store paths never enter containers");
        }
    }
    if !home.is_empty() && norm == home {
        return Some("mounting the entire home directory exposes every credential in it");
    }
    if norm == "c:/users" || norm == "/etc" || norm == "c:/windows" || norm == "/" || norm == "c:"
        || norm == "c:/"
    {
        return Some("system roots never enter containers");
    }
    None
}

pub struct Container;

impl Container {
    /// Build the argv for a run action from structured arguments. Every
    /// value is passed as its own argv entry — no shell anywhere in the
    /// chain, so quoting and injection simply do not exist here.
    fn run_argv(args: &Value, ctx: &ToolContext) -> Result<Vec<String>, String> {
        let image = args
            .get("image")
            .and_then(Value::as_str)
            .ok_or("run needs \"image\"")?;
        let mut argv = vec!["run".to_string()];
        if let Some(name) = args.get("name").and_then(Value::as_str) {
            argv.push("--name".into());
            argv.push(name.into());
        }
        let detach = args.get("detach").and_then(Value::as_bool).unwrap_or(false);
        if detach {
            argv.push("-d".into());
        } else {
            argv.push("--rm".into());
        }
        if let Some(mounts) = args.get("mounts").and_then(Value::as_array) {
            for m in mounts {
                let host = m.get("host").and_then(Value::as_str).ok_or("mount needs \"host\"")?;
                let container =
                    m.get("container").and_then(Value::as_str).ok_or("mount needs \"container\"")?;
                if let Some(reason) = sensitive_host_path(host) {
                    return Err(format!("refused: mount of {host} — {reason}"));
                }
                let resolved = ctx.resolve(host);
                // docker does not understand \\?\ verbatim paths, and
                // opaline canonicalizes workspace roots into exactly that
                // shape — strip the prefix or the mount spec is garbage
                // with a colon in it. Same incident class as the kern
                // sandbox path conversion.
                let host_clean = crate::framework::strip_verbatim(&resolved);
                let mut spec = format!("{}:{}", host_clean.display(), container);
                if m.get("readonly").and_then(Value::as_bool).unwrap_or(false) {
                    spec.push_str(":ro");
                }
                argv.push("-v".into());
                argv.push(spec);
            }
        }
        if let Some(ports) = args.get("ports").and_then(Value::as_array) {
            for p in ports {
                let host = p.get("host").and_then(Value::as_u64).ok_or("port needs \"host\"")?;
                let container =
                    p.get("container").and_then(Value::as_u64).ok_or("port needs \"container\"")?;
                // Publish on loopback only: container services are for the
                // agent and the user on this machine, not the LAN.
                argv.push("-p".into());
                argv.push(format!("127.0.0.1:{host}:{container}"));
            }
        }
        if let Some(env) = args.get("env").and_then(Value::as_object) {
            for (k, v) in env {
                if let Some(val) = v.as_str() {
                    argv.push("-e".into());
                    argv.push(format!("{k}={val}"));
                }
            }
        }
        argv.push(image.into());
        if let Some(command) = args.get("command").and_then(Value::as_str) {
            for word in command.split_whitespace() {
                argv.push(word.into());
            }
        }
        Ok(argv)
    }
}

#[async_trait::async_trait]
impl Tool for Container {
    fn name(&self) -> &'static str {
        "container"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description:
            "Build, run and manage containers through the machine's container engine (docker-CLI \
             compatible: Docker Desktop, Kiri, podman). Actions: build (docker build from a context \
             dir), run (structured: mounts/ports/env as data — workspace mounts are free, outside \
             mounts need approval), exec in a running container, logs, ps, images, stop, rm. \
             Services: run detached, then logs/exec. Tests: run non-detached for the exit code. \
             Published ports bind loopback only.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["build", "run", "exec", "logs", "ps", "images", "stop", "rm"],
                        "description": "the container operation"
                    },
                    "tag": {"type": "string", "description": "build: image tag, e.g. myapp:test"},
                    "path": {"type": "string", "description": "build: context dir relative to workspace (default .)"},
                    "dockerfile": {"type": "string", "description": "build: dockerfile path relative to context"},
                    "image": {"type": "string", "description": "run: image to run"},
                    "name": {"type": "string", "description": "run: container name; exec/logs/stop/rm: target container"},
                    "command": {"type": "string", "description": "run/exec: command and args, space-separated"},
                    "detach": {"type": "boolean", "description": "run: background service (default false = blocking, --rm)"},
                    "mounts": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "host": {"type": "string", "description": "host path, relative to workspace or absolute"},
                                "container": {"type": "string"},
                                "readonly": {"type": "boolean"}
                            },
                            "required": ["host", "container"]
                        }
                    },
                    "ports": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "host": {"type": "integer"},
                                "container": {"type": "integer"}
                            },
                            "required": ["host", "container"]
                        }
                    },
                    "env": {"type": "object", "additionalProperties": {"type": "string"}},
                    "tail": {"type": "integer", "description": "logs: last N lines (default 200)"},
                    "all": {"type": "boolean", "description": "ps: include stopped containers"},
                    "force": {"type": "boolean", "description": "rm: force-remove a running container"}
                },
                "required": ["action"]
            }),
        }
    }

    fn risk(&self, args: &Value) -> RiskClass {
        match args.get("action").and_then(Value::as_str) {
            Some("ps" | "images" | "logs") | None => RiskClass::Read,
            Some("rm") => RiskClass::Destructive,
            Some("run") => {
                // Mounts outside the workspace reach host state the edit
                // journal cannot roll back — the permission engine decides.
                let outside = args
                    .get("mounts")
                    .and_then(Value::as_array)
                    .map(|ms| {
                        ms.iter().any(|m| {
                            m.get("host")
                                .and_then(Value::as_str)
                                .map(|h| {
                                    // Windows Path::is_absolute does not
                                    // count /foo — but in the container
                                    // world /foo IS absolute, so judge it
                                    // ourselves rather than by platform.
                                    // Both directions: C:\x is "relative" on
                                    // linux, yet never legitimate workspace
                                    // content there — drive-letter paths are
                                    // absolute in every dialect that matters.
                                    Path::new(h).is_absolute()
                                        || h.starts_with('/')
                                        || h.contains("..")
                                        || (h.len() >= 2 && h.as_bytes()[0].is_ascii_alphabetic() && h.as_bytes()[1] == b':')
                                        || h.starts_with("\\\\")
                                })
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false);
                if outside {
                    RiskClass::Destructive
                } else {
                    RiskClass::Write
                }
            }
            Some(_) => RiskClass::Write,
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(engine) = resolve_engine() else {
            return Ok(error_output(MISSING_ENGINE_MSG));
        };
        let action = match args.get("action").and_then(Value::as_str) {
            Some(a) => a.to_string(),
            None => return Ok(error_output("container needs an \"action\"")),
        };

        let argv: Result<Vec<String>, String> = match action.as_str() {
            "build" => {
                let mut v = vec!["build".to_string()];
                if let Some(tag) = args.get("tag").and_then(Value::as_str) {
                    v.push("-t".into());
                    v.push(tag.into());
                }
                if let Some(df) = args.get("dockerfile").and_then(Value::as_str) {
                    v.push("-f".into());
                    v.push(df.into());
                }
                let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
                v.push(ctx.resolve(path).display().to_string());
                Ok(v)
            }
            "run" => Self::run_argv(&args, ctx),
            "exec" => {
                let Some(name) = args.get("name").and_then(Value::as_str) else {
                    return Ok(error_output("exec needs \"name\""));
                };
                let Some(command) = args.get("command").and_then(Value::as_str) else {
                    return Ok(error_output("exec needs \"command\""));
                };
                let mut v = vec!["exec".to_string(), name.into()];
                for word in command.split_whitespace() {
                    v.push(word.into());
                }
                Ok(v)
            }
            "logs" => {
                let Some(name) = args.get("name").and_then(Value::as_str) else {
                    return Ok(error_output("logs needs \"name\""));
                };
                let tail = args.get("tail").and_then(Value::as_u64).unwrap_or(200);
                Ok(vec!["logs".into(), "--tail".into(), tail.to_string(), name.into()])
            }
            "ps" => {
                let mut v = vec!["ps".to_string(), "--format".into(),
                    "{{.Names}}\t{{.Image}}\t{{.Status}}\t{{.Ports}}".into()];
                if args.get("all").and_then(Value::as_bool).unwrap_or(false) {
                    v.push("-a".into());
                }
                Ok(v)
            }
            "images" => Ok(vec!["images".into(), "--format".into(),
                "{{.Repository}}:{{.Tag}}\t{{.Size}}\t{{.CreatedSince}}".into()]),
            "stop" => {
                let Some(name) = args.get("name").and_then(Value::as_str) else {
                    return Ok(error_output("stop needs \"name\""));
                };
                Ok(vec!["stop".into(), name.into()])
            }
            "rm" => {
                let Some(name) = args.get("name").and_then(Value::as_str) else {
                    return Ok(error_output("rm needs \"name\""));
                };
                let mut v = vec!["rm".to_string()];
                if args.get("force").and_then(Value::as_bool).unwrap_or(false) {
                    v.push("-f".into());
                }
                v.push(name.into());
                Ok(v)
            }
            other => return Ok(error_output(format!(
                "unknown action {other:?} — build/run/exec/logs/ps/images/stop/rm"
            ))),
        };

        let argv = match argv {
            Ok(v) => v,
            Err(e) => return Ok(error_output(e)),
        };

        // Builds of real images are minute-scale; everything else is
        // seconds. One generous uniform deadline, same discipline as cqs.
        // tokio::process drains the pipes asynchronously — a synchronous
        // wait with piped output deadlocks the child on a full pipe
        // buffer, which is exactly what a chatty build produces.
        let cwd = ctx.cwd.clone();
        let running = tokio::process::Command::new(&engine)
            .args(&argv)
            .current_dir(&cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output();
        let out = match tokio::time::timeout(Duration::from_secs(600), running).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => return Ok(error_output(format!("failed to launch {}: {e}", engine.display()))),
            Err(_) => {
                return Ok(error_output(format!(
                    "container {action} timed out after 600s — the process may still be running; \
                     check with action ps"
                )))
            }
        };

        let mut text = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            // docker writes payload errors to stderr; daemon-unreachable is
            // the most common honest failure and deserves the direct hint.
            let hint = if stderr.contains("docker daemon") || stderr.contains("pipe/")
                || stderr.contains("Is the docker daemon running")
            {
                " — the engine daemon is unreachable; is Docker Desktop running?"
            } else {
                ""
            };
            let tail: String = stderr.chars().take(600).collect();
            return Ok(error_output(format!("container {action} failed{hint}: {tail}")));
        }
        // docker build writes progress to stderr even on success; surface a
        // compact tail of it when stdout is empty so the model sees proof.
        if text.trim().is_empty() && !stderr.trim().is_empty() {
            text = stderr.chars().skip(stderr.len().saturating_sub(2000)).collect();
        }
        Ok(cap_output(text, SEARCH_CAP, "container", ctx, false))
    }
}
