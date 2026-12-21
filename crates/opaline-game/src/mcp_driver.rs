//! The production BrowserDriver: playtest probes ride the real obscura
//! MCP surface. One connection per playtest run — the session is the
//! game's lifetime, exactly what the stateful browser is for.

use crate::playtest::BrowserDriver;
use opaline_tools::mcp_client::{McpConnection, McpServerSpec};
use serde_json::json;

pub struct McpBrowserDriver {
    conn: std::sync::Arc<McpConnection>,
}

impl McpBrowserDriver {
    /// Spawn obscura's MCP surface. Resolution discipline mirrors the
    /// browser tools: OPALINE_BROWSER env, then the managed bin dir.
    pub async fn spawn() -> anyhow::Result<Self> {
        let command = if let Ok(p) = std::env::var("OPALINE_BROWSER") {
            p
        } else {
            let appdata = std::env::var("APPDATA").unwrap_or_default();
            let candidate = std::path::PathBuf::from(appdata).join("opaline").join("bin").join("obscura.exe");
            if candidate.exists() {
                candidate.display().to_string()
            } else {
                "obscura".into()
            }
        };
        let spec = McpServerSpec {
            command,
            args: vec!["mcp".into(), "--allow-private-network".into()],
            env: Default::default(),
        };
        let conn = McpConnection::spawn("obscura", &spec).await?;
        Ok(Self { conn })
    }

    async fn call(&self, tool: &str, args: serde_json::Value) -> anyhow::Result<(String, bool, Vec<(String, String)>)> {
        self.conn.call_tool(tool, args).await
    }
}

#[async_trait::async_trait]
impl BrowserDriver for McpBrowserDriver {
    async fn navigate(&self, url: &str) -> anyhow::Result<()> {
        let (text, is_error, _) = self.call("browser_navigate", json!({"url": url, "waitUntil": "load"})).await?;
        if is_error {
            anyhow::bail!("navigate failed: {}", text.chars().take(300).collect::<String>());
        }
        Ok(())
    }

    async fn eval(&self, script: &str) -> anyhow::Result<String> {
        let (text, is_error, _) = self
            .call("browser_evaluate", json!({"expression": script, "timeoutMs": 5000}))
            .await?;
        if is_error {
            anyhow::bail!("eval failed: {}", text.chars().take(300).collect::<String>());
        }
        Ok(text)
    }

    async fn screenshot(&self) -> anyhow::Result<Vec<u8>> {
        let (_, is_error, images) = self.call("browser_screenshot", json!({})).await?;
        if is_error {
            anyhow::bail!("screenshot failed");
        }
        let Some((_, data)) = images.first() else {
            anyhow::bail!("screenshot returned no image part — the vision channel is the whole point");
        };
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|e| anyhow::anyhow!("screenshot base64 undecodable: {e}"))
    }

    async fn key(&self, key: &str) -> anyhow::Result<()> {
        let (text, is_error, _) = self.call("browser_press_key", json!({"key": key})).await?;
        if is_error {
            anyhow::bail!("key failed: {}", text.chars().take(200).collect::<String>());
        }
        Ok(())
    }

    async fn click(&self, x: f64, y: f64) -> anyhow::Result<()> {
        // obscura's click is selector/ref-addressed; canvas games need
        // COORDINATE truth. Dispatch the honest event sequence at the
        // point — pointerdown/up/click — because a canvas only ever sees
        // coordinates, and simulating them faithfully IS the real input.
        let script = format!(
            "(function(){{ var el = document.elementFromPoint({x},{y}) || document.body; \
             for (const type of ['pointerdown','mousedown','pointerup','mouseup','click']) {{ \
               el.dispatchEvent(new MouseEvent(type, {{ clientX: {x}, clientY: {y}, bubbles: true }})); \
             }} return 'ok'; }})()"
        );
        self.eval(&script).await?;
        Ok(())
    }

    async fn console_errors(&self) -> anyhow::Result<Vec<String>> {
        let (text, _, _) = self.call("browser_console_messages", json!({})).await?;
        // The surface is text, not JSON — parse leniently: any line that
        // carries an error marker. False positives cost a failed probe,
        // false negatives cost a broken game shipping — asymmetric, and
        // the bias is deliberate.
        let errors = text
            .lines()
            .filter(|l| {
                let low = l.to_lowercase();
                low.contains("error") && !low.contains("0 errors")
            })
            .map(|l| l.to_string())
            .collect();
        Ok(errors)
    }
}
