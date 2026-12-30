//! Cognition/Windsurf cloud provider — SWE models (swe-2-1 family and
//! whatever else the account's catalog entitles) driven over Connect-RPC
//! with hand-rolled protobuf.
//!
//! Protocol provenance: reverse-engineered public knowledge, documented by
//! the opencode-windsurf-auth project against mitm captures of the official
//! language server, spike-verified end-to-end against the live cloud on
//! 2026-12-24 (jwt mint, catalog, streaming completion, reasoning/text
//! channel split). Gray-zone honesty: this wire is undocumented and can
//! break with any Cognition deploy — the provider must degrade loudly,
//! never pretend.
//!
//! Auth: the user-facing key is a Devin Personal Access Token (`cog_...`)
//! riding as the metadata api_key (verified accepted). Every chat call
//! also needs a fresh user_jwt minted by AuthService/GetUserJwt — cached
//! in-memory and re-minted at half-life.
//!
//! What the wire cannot do, honestly: source=3 SYSTEM messages are rejected
//! by the cloud ("third-party model provider is experiencing issues") — the
//! IDE inlines system context into the first user turn inside <system> tags
//! and so do we. Effort hints don't exist as a knob: reasoning depth is
//! encoded in the model uid itself (swe-2-1-low … swe-2-1-max).

use crate::types::{CompletionRequest, Message, Part, ProviderEvent, Role, Usage};
use crate::wire::{
    encode_double_field, encode_message, encode_string, encode_varint_field, frame_connect,
    iter_fields, ConnectFrameParser,
};
use async_stream::stream;
use futures::{Stream, StreamExt};
use reqwest::Client;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const DEFAULT_HOST: &str = "https://server.codeium.com";
/// Pinned known-good version string: the cloud silently rejects versions it
/// doesn't recognize with a misleading internal error — the ONE cosmetic
/// field that is load-bearing.
const WINDSURF_VERSION: &str = "2.0.0";
/// Measured on a live mint 2026-12-25: the server signs user JWTs with a
/// **15-minute** lifetime (`exp - now` at mint time). Caching longer than
/// that is a death sentence for any session crossing minute 15 — both duo
/// chairs used to die simultaneously with upfront rejections and never
/// recover inside the cache window. Re-mint at two-thirds of lifetime, the
/// standard margin, never at the wall.
const JWT_REFRESH_AGE: Duration = Duration::from_secs(10 * 60);

pub struct Windsurf {
    client: Client,
    host: String,
    api_key: String,
    jwt_cache: Arc<Mutex<Option<(String, Instant)>>>,
    /// Copy of JWT_REFRESH_AGE as a field so tests can compress time;
    /// production never overrides.
    jwt_refresh_age: Duration,
    /// Per-instance cascade/session continuity: the cloud uses these for
    /// server-side prompt caching — fresh ids per call would zero the hit
    /// ratio, which is both slower and costlier for the user.
    session_id: String,
    cascade_id: String,
}

fn uuid() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        t.as_secs() as u32,
        (t.subsec_nanos() & 0xffff) as u16,
        0x4000u16,
        0x8000u16,
        (t.as_nanos() & 0xffffffffffff) as u64
    )
}

fn timestamp_now() -> Vec<u8> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    encode_varint_field(1, secs)
}

/// `exa.codeium_common_pb.Metadata` — field numbers from the documented
/// mitm capture. Every RPC carries it; the chat methods additionally carry
/// the user_jwt at field 21.
fn build_metadata(api_key: &str, user_jwt: Option<&str>, session_id: &str, request_id: u64, trigger_id: &str) -> Vec<u8> {
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let mut parts = vec![
        encode_string(1, "windsurf"),
        encode_string(2, WINDSURF_VERSION),
        encode_string(3, api_key),
        encode_string(4, "en"),
        encode_string(5, os),
        encode_string(7, WINDSURF_VERSION),
        encode_varint_field(9, request_id),
        encode_string(10, session_id),
        encode_string(12, "windsurf"),
        encode_message(16, &timestamp_now()),
        encode_string(25, trigger_id),
        encode_string(26, "Unset"),
        encode_string(28, "windsurf"),
    ];
    if let Some(jwt) = user_jwt {
        parts.push(encode_string(21, jwt));
    }
    parts.concat()
}

/// The unary mint, cacheless — the cache decision belongs to the caller:
/// the method caches on a timer, the mid-stream rescue forces a fresh one.
async fn mint_jwt(client: &Client, host: &str, api_key: &str, session_id: &str) -> anyhow::Result<String> {
    let meta = build_metadata(api_key, None, session_id, 1, &uuid());
    let resp = client
        .post(format!("{host}/exa.auth_pb.AuthService/GetUserJwt"))
        .header("content-type", "application/proto")
        .header("connect-protocol-version", "1")
        .body(encode_message(1, &meta))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("windsurf GetUserJwt failed: {e}"))?;
    let status = resp.status();
    let bytes = resp.bytes().await?;
    if !status.is_success() {
        let text = String::from_utf8_lossy(&bytes);
        let hint = if status.as_u16() == 401 || status.as_u16() == 403 {
            " — the cog_ token is rejected; check it in Devin Settings → API"
        } else {
            ""
        };
        anyhow::bail!("windsurf GetUserJwt {status}{hint}: {}", crate::truncate_on_boundary(&text, 300));
    }
    for f in iter_fields(&bytes) {
        if f.num == 1 && f.wire == 2 {
            if let Some(s) = f.value.as_string() {
                if s.starts_with("eyJ") {
                    return Ok(s);
                }
            }
        }
    }
    anyhow::bail!("windsurf GetUserJwt: no jwt field in the response — the account may lack chat entitlement")
}

async fn response_text_limited(resp: reqwest::Response) -> String {
    let text = resp.text().await.unwrap_or_default();
    text.chars().take(400).collect()
}

/// Everything a mid-stream auth rescue needs, cloned into the 'static
/// stream — it cannot borrow the provider. The request is rebuilt from
/// scratch with a freshly minted JWT, so every ingredient rides along.
struct Rescue {
    client: Client,
    host: String,
    api_key: String,
    session_id: String,
    cascade_id: String,
    jwt_cache: Arc<Mutex<Option<(String, Instant)>>>,
    req: CompletionRequest,
}

/// The request encoder as a free function — the rescue path has no `self`.
fn build_request(api_key: &str, session_id: &str, cascade_id: &str, req: &CompletionRequest, jwt: &str) -> Vec<u8> {
    let metadata = build_metadata(api_key, Some(jwt), session_id, 1, &uuid());
    let mut body = encode_message(1, &metadata);
    for (msg, sys) in Windsurf::collapse_system(&req.messages, req.system.as_deref()) {
        let encoded = Windsurf::encode_prompt_message(&msg, sys.as_deref());
        body.extend(encode_message(3, &encoded));
    }
    body.extend(encode_varint_field(7, 5)); // request_type CASCADE
    body.extend(encode_message(8, &Windsurf::encode_completion_configuration(req)));
    for tool in &req.tools {
        body.extend(encode_message(10, &Windsurf::encode_tool_spec(tool)));
    }
    body.extend(encode_string(16, cascade_id));
    body.extend(encode_string(21, &req.model));
    body.extend(encode_string(22, &uuid()));
    body
}

impl Windsurf {
    pub fn new(api_key: impl Into<String>) -> Self {
        Windsurf {
            client: crate::client_builder().build().expect("reqwest client builds"),
            host: DEFAULT_HOST.into(),
            api_key: api_key.into(),
            jwt_cache: Arc::new(Mutex::new(None)),
            jwt_refresh_age: JWT_REFRESH_AGE,
            session_id: uuid(),
            cascade_id: uuid(),
        }
    }

    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        self.host = host.into().trim_end_matches('/').to_string();
        self
    }

    /// Test seam: compress the re-mint cadence so the proactive refresh
    /// path is exercisable in milliseconds instead of minutes.
    pub fn with_jwt_refresh_age(mut self, age: Duration) -> Self {
        self.jwt_refresh_age = age;
        self
    }

    /// Drop the cached JWT — the next completion re-mints. Called when a
    /// completion dies before producing any content: the cloud's auth
    /// rejection is deliberately misleading ("invalid_argument: an internal
    /// error occurred"), so any pre-content failure is treated as possible
    /// auth rot. The cost of a needless re-mint is one unary RPC; the cost
    /// of a missed one is a dead session.
    async fn invalidate_jwt(&self) {
        *self.jwt_cache.lock().await = None;
    }

    /// Mint or reuse the user JWT. GetUserJwt is a unary proto RPC: body is
    /// the metadata wrapper, response carries the jwt at field 1.
    async fn user_jwt(&self) -> anyhow::Result<String> {
        {
            let cache = self.jwt_cache.lock().await;
            if let Some((jwt, minted)) = cache.as_ref() {
                if minted.elapsed() < self.jwt_refresh_age {
                    return Ok(jwt.clone());
                }
            }
        }
        let jwt = mint_jwt(&self.client, &self.host, &self.api_key, &self.session_id).await?;
        *self.jwt_cache.lock().await = Some((jwt.clone(), Instant::now()));
        Ok(jwt)
    }

    /// The per-account model catalog — what the picker should show, because
    /// entitlement is per-tier and guessing uids probes retired models.
    /// Returns (uid, label, disabled) entries.
    pub async fn fetch_catalog(api_key: &str, host: &str) -> anyhow::Result<Vec<(String, String, bool)>> {
        let client = crate::client_builder().build().expect("reqwest client builds");
        let session = uuid();
        let meta = build_metadata(api_key, None, &session, 1, &uuid());
        let resp = client
            .post(format!("{}/exa.api_server_pb.ApiServerService/GetCascadeModelConfigs", host.trim_end_matches('/')))
            .header("content-type", "application/proto")
            .header("connect-protocol-version", "1")
            .body(encode_message(1, &meta))
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("windsurf catalog failed: {e}"))?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            anyhow::bail!("windsurf catalog HTTP {status}: {}", String::from_utf8_lossy(&bytes).chars().take(300).collect::<String>());
        }
        let mut models = Vec::new();
        for f in iter_fields(&bytes) {
            if f.num != 1 || f.wire != 2 {
                continue;
            }
            let Some(body) = f.value.as_bytes() else { continue };
            let mut label = String::new();
            let mut uid = String::new();
            let mut disabled = false;
            for sf in iter_fields(body) {
                match (sf.num, sf.wire) {
                    (1, 2) => {
                        if let Some(v) = sf.value.as_string() {
                            label = v;
                        }
                    }
                    (4, 0) => {
                        if let Some(v) = sf.value.as_varint() {
                            disabled = v == 1;
                        }
                    }
                    (22, 2) => {
                        if let Some(v) = sf.value.as_string() {
                            uid = v;
                        }
                    }
                    _ => {}
                }
            }
            if !uid.is_empty() {
                models.push((uid, label, disabled));
            }
        }
        Ok(models)
    }

    // -----------------------------------------------------------------------
    // Request encoding — field layout from the documented mitm capture:
    //   #1 metadata, #3 chat prompts (repeated), #7 request_type,
    //   #8 completion configuration, #10 tools (repeated), #16 cascade_id,
    //   #21 chat_model_uid, #22 prompt_id
    // -----------------------------------------------------------------------

    fn encode_prompt_message(msg: &Message, system_prefix: Option<&str>) -> Vec<u8> {
        let source = match msg.role {
            Role::User | Role::System => 1u64,
            Role::Assistant => 2,
            Role::Tool => 4,
        };
        let mut text = String::new();
        let mut images: Vec<(&String, &String)> = Vec::new();
        let mut tool_calls: Vec<(String, String, String)> = Vec::new();
        let mut tool_result_id: Option<String> = None;
        for part in &msg.parts {
            match part {
                Part::Text { text: t } => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(t);
                }
                Part::Image { mime, data } => images.push((mime, data)),
                Part::ToolCall { id, name, arguments } => {
                    tool_calls.push((id.clone(), name.clone(), arguments.to_string()));
                }
                Part::ToolResult { call_id, content, .. } => {
                    tool_result_id = Some(call_id.clone());
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(content);
                }
                // The model's own reasoning is never echoed back — no
                // provider accepts it, and it would burn input tokens.
                Part::Reasoning { .. } => {}
            }
        }
        if let Some(sys) = system_prefix {
            text = format!("<system>\n{sys}\n</system>\n{text}");
        }
        let mut parts = vec![
            encode_varint_field(2, source),
            encode_string(3, &text),
            encode_varint_field(4, (text.len() / 4).max(1) as u64),
            encode_varint_field(5, 1),
        ];
        if let Some(id) = tool_result_id {
            parts.push(encode_string(7, &id));
        }
        for (id, name, args) in &tool_calls {
            let tc = [encode_string(1, id), encode_string(2, name), encode_string(3, args)].concat();
            parts.push(encode_message(6, &tc));
        }
        for (mime, data) in images {
            let img = [encode_string(1, data), encode_string(2, mime)].concat();
            parts.push(encode_message(10, &img));
        }
        parts.concat()
    }

    /// System messages collapse into the first following user turn inside
    /// <system> tags — the cloud rejects raw source=3, and this is the
    /// exact shape the official IDE sends.
    fn collapse_system(messages: &[Message], system: Option<&str>) -> Vec<(Message, Option<String>)> {
        let mut pending: Vec<String> = Vec::new();
        if let Some(s) = system {
            if !s.is_empty() {
                pending.push(s.to_string());
            }
        }
        let mut out: Vec<(Message, Option<String>)> = Vec::new();
        let text_of = |m: &Message| -> String {
            m.parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        for m in messages {
            if m.role == Role::System {
                let t = text_of(m);
                if !t.is_empty() {
                    pending.push(t);
                }
                continue;
            }
            if !pending.is_empty() {
                out.push((m.clone(), Some(pending.join("\n\n"))));
                pending.clear();
            } else {
                out.push((m.clone(), None));
            }
        }
        if !pending.is_empty() {
            out.push((Message::user(""), Some(pending.join("\n\n"))));
        }
        out
    }

    fn encode_completion_configuration(req: &CompletionRequest) -> Vec<u8> {
        [
            encode_varint_field(1, 1),
            encode_varint_field(2, 64000),
            encode_varint_field(3, req.max_tokens.unwrap_or(128_000) as u64),
            encode_double_field(5, req.temperature.unwrap_or(0.7) as f64),
            encode_double_field(6, 0.95),
            encode_varint_field(7, 50),
            encode_double_field(8, 1.0),
            encode_double_field(11, 1.0),
        ]
        .concat()
    }

    fn encode_tool_spec(tool: &crate::types::ToolSpec) -> Vec<u8> {
        // The cloud validator rejects descriptions hitting exactly 7,000
        // chars with a misleading MCP error — verified char-precision by
        // the reference project. Truncate with margin.
        const MAX_DESC: usize = 6998;
        let desc = if tool.description.len() > MAX_DESC {
            // Byte-slicing the description panics when the cut lands inside a
            // multibyte character — MCP tools authored in Cyrillic or carrying
            // emoji hit exactly that, and the panic kills the whole completion
            // instead of trimming one description. (crate::truncate_on_boundary
            // appends a bare `…`; the cloud contract here wants the explicit
            // truncation notice instead, so only the boundary walk is shared.)
            let mut end = MAX_DESC - 24;
            while !tool.description.is_char_boundary(end) && end > 0 {
                end -= 1;
            }
            format!("{}\n…(truncated for cloud)", &tool.description[..end])
        } else {
            tool.description.clone()
        };
        [
            encode_string(1, &tool.name),
            encode_string(2, &desc),
            encode_string(3, &tool.parameters.to_string()),
        ]
        .concat()
    }

    pub async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<Pin<Box<dyn Stream<Item = ProviderEvent> + Send>>> {
        // Every completion gets exactly one second chance on a freshly
        // minted JWT. The 15-minute wall taught why: the cloud's auth
        // rejection is deliberately misleading, arrives fast, and kills
        // before the first token — indistinguishable from transport rot
        // without a retry, and a needless retry costs one unary mint.
        let url = format!("{}/exa.api_server_pb.ApiServerService/GetChatMessage", self.host);
        let mut last_err: Option<anyhow::Error> = None;
        let mut response = None;
        for attempt in 0..2 {
            let jwt = self.user_jwt().await?;
            let proto = build_request(&self.api_key, &self.session_id, &self.cascade_id, &req, &jwt);
            let result = self
                .client
                .post(&url)
                .header("content-type", "application/connect+proto")
                .header("connect-protocol-version", "1")
                .body(frame_connect(&proto))
                .send()
                .await;
            match result {
                Ok(resp) if resp.status().is_success() => {
                    response = Some(resp);
                    break;
                }
                Ok(resp) => {
                    let status = resp.status();
                    let headers = resp.headers().clone();
                    let mut text = response_text_limited(resp).await;
                    if text.contains("no longer available") {
                        text.push_str(" — the catalog moves fast; refresh the model list in settings");
                    }
                    last_err = Some(crate::retry::http_status_error(status.as_u16(), &headers, crate::truncate_on_boundary(&text, 500)));
                }
                Err(e) => {
                    last_err = Some(anyhow::anyhow!("windsurf request failed: {e}"));
                }
            }
            if attempt == 0 {
                self.invalidate_jwt().await;
            }
        }
        let Some(response) = response else {
            return Err(last_err.unwrap_or_else(|| anyhow::anyhow!("windsurf request failed before any response")));
        };

        // The stream carries clones of everything a mid-stream auth rescue
        // needs — the returned stream is 'static and cannot borrow self.
        let rescue = Rescue {
            client: self.client.clone(),
            host: self.host.clone(),
            api_key: self.api_key.clone(),
            session_id: self.session_id.clone(),
            cascade_id: self.cascade_id.clone(),
            jwt_cache: self.jwt_cache.clone(),
            req: req.clone(),
        };
        let mut byte_stream = response.bytes_stream();
        let stream = stream! {
            // Mid-stream auth rescue: a completion that dies BEFORE any
            // content is possibly auth rot — the cloud reports expired JWTs
            // as a deliberately misleading invalid_argument in the trailer,
            // never as anything matchable. One restart on a fresh mint; a
            // second failure surfaces honestly. Content already emitted
            // makes restart impossible — partial output is the user's.
            let mut content_emitted = false;
            let mut attempt = 0u8;
            'attempts: loop {
                attempt += 1;
                let mut frames = ConnectFrameParser::new();
                let mut open_tool: Option<(usize, String)> = None; // (index, id)
                let mut tool_count = 0usize;
                let mut done_emitted = false;
                // Usage is cumulative-snapshot on this wire and arrives more than
                // once per completion (a zeroed sentinel first, real numbers
                // last) — the runtime SUMS every Usage event it sees, so yielding
                // them raw double-counts. Buffer and emit only the final snapshot.
                let mut pending_usage: Option<crate::types::Usage> = None;
                let mut rescueable_error: Option<String> = None;
                // One completion frame can carry several logical events — decode
                // per proto frame, in field order.
                'outer: while let Some(chunk) = byte_stream.next().await {
                    let chunk = match chunk {
                        Ok(c) => c,
                        Err(e) => {
                            yield ProviderEvent::Error { message: format!("stream read error: {e}"), retryable: true };
                            return;
                        }
                    };
                    let parsed = match frames.feed(&chunk) {
                        Ok(f) => f,
                        Err(e) => {
                            yield ProviderEvent::Error { message: format!("connect frame corrupt: {e}"), retryable: false };
                            return;
                        }
                    };
                    for (flags, payload) in parsed {
                        if flags & 0x02 != 0 {
                            // End-of-stream trailer: JSON, empty on success or
                            // {"error":{code,message}} when the cloud failed
                            // mid-stream — including the retired-model refusal.
                            let trailer = String::from_utf8_lossy(&payload);
                            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&trailer) {
                                if let Some(err) = json.get("error") {
                                    let message = err.get("message").and_then(|m| m.as_str()).unwrap_or("unknown cloud error");
                                    let code = err.get("code").and_then(|c| c.as_str()).unwrap_or("");
                                    if !content_emitted && attempt == 1 {
                                        rescueable_error = Some(format!("{message} ({code})"));
                                    } else {
                                        let retryable = matches!(code, "unavailable" | "resource_exhausted" | "deadline_exceeded");
                                        yield ProviderEvent::Error { message: format!("{message} ({code})"), retryable };
                                        return;
                                    }
                                }
                            }
                            break 'outer;
                        }
                        for event in decode_chat_frame(&payload, &mut open_tool, &mut tool_count) {
                            match event {
                                ProviderEvent::Usage(u) => pending_usage = Some(u),
                                ProviderEvent::Done { .. } => {
                                    done_emitted = true;
                                    if let Some(u) = pending_usage.take() {
                                        yield ProviderEvent::Usage(u);
                                    }
                                    yield event;
                                }
                                _ => {
                                    content_emitted = true;
                                    yield event;
                                }
                            }
                        }
                    }
                }

                if let Some(first_error) = rescueable_error {
                    // The rescue: fresh mint, rebuilt request, one resend.
                    // Failure at any step surfaces the ORIGINAL error — it
                    // describes the user's wall better than mint plumbing.
                    *rescue.jwt_cache.lock().await = None;
                    let rescued = async {
                        let jwt = mint_jwt(&rescue.client, &rescue.host, &rescue.api_key, &rescue.session_id).await?;
                        *rescue.jwt_cache.lock().await = Some((jwt.clone(), Instant::now()));
                        let proto = build_request(&rescue.api_key, &rescue.session_id, &rescue.cascade_id, &rescue.req, &jwt);
                        let resp = rescue
                            .client
                            .post(format!("{}/exa.api_server_pb.ApiServerService/GetChatMessage", rescue.host))
                            .header("content-type", "application/connect+proto")
                            .header("connect-protocol-version", "1")
                            .body(frame_connect(&proto))
                            .send()
                            .await
                            .map_err(|e| anyhow::anyhow!("windsurf rescue request failed: {e}"))?;
                        if !resp.status().is_success() {
                            anyhow::bail!("windsurf rescue HTTP {}", resp.status());
                        }
                        Ok::<_, anyhow::Error>(resp)
                    }
                    .await;
                    match rescued {
                        Ok(resp) => {
                            byte_stream = resp.bytes_stream();
                            continue 'attempts;
                        }
                        Err(_) => {
                            yield ProviderEvent::Error { message: first_error, retryable: false };
                            return;
                        }
                    }
                }

                // Stream end without a finish frame is abnormal but survivable
                // — close whatever is open so the runtime sees a complete turn,
                // and synthesize the Done the cloud never sent.
                if let Some((index, _)) = open_tool.take() {
                    yield ProviderEvent::ToolCallEnd { index };
                }
                if let Some(u) = pending_usage.take() {
                    yield ProviderEvent::Usage(u);
                }
                if !done_emitted {
                    yield ProviderEvent::Done { stop_reason: "stop".to_string() };
                }
                break 'attempts;
            }
        };
        Ok(Box::pin(stream))
    }

    pub fn name(&self) -> &str {
        "windsurf"
    }
}

impl std::fmt::Debug for Windsurf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Windsurf").field("host", &self.host).finish_non_exhaustive()
    }
}

/// Decode one streaming ChatMessage proto frame into canonical events.
/// Captured shape: #3 visible text delta, #9 reasoning delta, #6
/// ToolCallDelta{#1 id,#2 name,#3 args fragment}, #5 finish reason,
/// #28 usage stats. Tool-call ends are implicit — a new start or the finish
/// closes the open call.
fn decode_chat_frame(
    payload: &[u8],
    open_tool: &mut Option<(usize, String)>,
    tool_count: &mut usize,
) -> Vec<ProviderEvent> {
    let mut events = Vec::new();
    // Protobuf serializes fields in number order: #5 finish BEFORE #6 tool
    // delta. When the cloud packs the final argument fragment and the finish
    // reason into ONE frame, naive field order closes the call first and the
    // trailing delta falls into the void — truncated JSON arguments, and
    // nondeterministic because server-side packing varies by frame. Defer
    // the finish to the end of the frame so every delta lands first.
    let mut finish: Option<u64> = None;
    for f in iter_fields(payload) {
        match (f.num, f.wire) {
            (3, 2) => {
                if let Some(s) = f.value.as_string() {
                    if !s.is_empty() {
                        events.push(ProviderEvent::TextDelta(s));
                    }
                }
            }
            (9, 2) => {
                if let Some(s) = f.value.as_string() {
                    if !s.is_empty() {
                        events.push(ProviderEvent::ReasoningDelta(s));
                    }
                }
            }
            (6, 2) => {
                let Some(body) = f.value.as_bytes() else { continue };
                let mut id = None;
                let mut name = None;
                let mut args_delta = None;
                for sf in iter_fields(body) {
                    if sf.wire != 2 {
                        continue;
                    }
                    match sf.num {
                        1 => id = sf.value.as_string(),
                        2 => name = sf.value.as_string(),
                        3 => args_delta = sf.value.as_string(),
                        _ => {}
                    }
                }
                if let (Some(id), Some(name)) = (id.clone(), name) {
                    // Implicit end of the previous call — the wire has no
                    // end marker, a new start IS the end.
                    if let Some((prev_index, _)) = open_tool.take() {
                        events.push(ProviderEvent::ToolCallEnd { index: prev_index });
                    }
                    let index = *tool_count;
                    *tool_count += 1;
                    *open_tool = Some((index, id.clone()));
                    events.push(ProviderEvent::ToolCallStart { index, id, name });
                }
                if let Some(delta) = args_delta {
                    if let Some((index, _)) = open_tool.as_ref() {
                        events.push(ProviderEvent::ToolCallArgsDelta { index: *index, delta });
                    }
                }
            }
            (5, 0) => {
                if let Some(v) = f.value.as_varint() {
                    finish = Some(v);
                }
            }
            (28, 2) => {
                if let Some(usage) = decode_usage(f.value.as_bytes().unwrap_or(&[])) {
                    events.push(ProviderEvent::Usage(usage));
                }
            }
            _ => {}
        }
    }
    if let Some(v) = finish {
        // exa.codeium_common_pb.StopReason: 10=function_call,
        // 11=content_filter, 1/3=length, everything else stop.
        if let Some((index, _)) = open_tool.take() {
            events.push(ProviderEvent::ToolCallEnd { index });
        }
        let reason = match v {
            10 => "tool_calls",
            11 => "content_filter",
            1 | 3 => "length",
            _ => "stop",
        };
        events.push(ProviderEvent::Done { stop_reason: reason.to_string() });
    }
    events
}

/// UsageStats at frame field 28: entries at #2, each with metric_id at #5
/// and a display sub-message at #4 whose fixed32 float at #2 is the count.
fn decode_usage(buf: &[u8]) -> Option<Usage> {
    let mut usage = Usage::default();
    let mut saw_any = false;
    for f in iter_fields(buf) {
        if f.num != 2 || f.wire != 2 {
            continue;
        }
        let Some(entry) = f.value.as_bytes() else { continue };
        let mut metric = None;
        let mut value = None;
        for sf in iter_fields(entry) {
            if sf.num == 5 && sf.wire == 2 {
                metric = sf.value.as_string();
            } else if sf.num == 4 && sf.wire == 2 {
                if let Some(sub) = sf.value.as_bytes() {
                    for ssf in iter_fields(sub) {
                        if ssf.num == 2 && ssf.wire == 5 {
                            value = ssf.value.as_f32().map(|v| v as u64);
                        }
                    }
                }
            }
        }
        if let (Some(m), Some(v)) = (metric.as_deref(), value) {
            saw_any = true;
            match m {
                "input_tokens" => usage.input = v,
                "output_tokens" => usage.output = v,
                "cached_input_tokens" => usage.cache_read = v,
                "cache_creation_input_tokens" => usage.cache_write = v,
                _ => {}
            }
        }
    }
    saw_any.then_some(usage)
}

/// The catalog uids the picker should offer, filtered to what this account
/// can actually run — disabled entries are tier-gated and probing them
/// costs the user a misleading error.
pub async fn list_enabled_models(api_key: &str, host: &str) -> anyhow::Result<Vec<String>> {
    let catalog = Windsurf::fetch_catalog(api_key, host).await?;
    let mut uids: Vec<String> = catalog
        .into_iter()
        .filter(|(_, _, disabled)| !disabled)
        .map(|(uid, _, _)| uid)
        .collect();
    uids.sort();
    Ok(uids)
}

pub type SharedWindsurf = Arc<Windsurf>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_collapse_inlines_into_first_user_turn() {
        let msgs = vec![
            Message { role: Role::System, parts: vec![Part::text("be terse")] },
            Message::user("hello"),
        ];
        let out = Windsurf::collapse_system(&msgs, None);
        assert_eq!(out.len(), 1);
        assert!(out[0].1.as_deref().unwrap().contains("be terse"));
    }

    #[test]
    fn trailing_system_becomes_synthetic_user_turn() {
        let msgs = vec![Message { role: Role::System, parts: vec![Part::text("rules")] }];
        let out = Windsurf::collapse_system(&msgs, Some("extra"));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0.role, Role::User);
        let sys = out[0].1.as_deref().unwrap();
        assert!(sys.contains("extra") && sys.contains("rules"));
    }

    #[test]
    fn no_system_passes_messages_through_unwrapped() {
        let msgs = vec![Message::user("hi")];
        let out = Windsurf::collapse_system(&msgs, None);
        assert_eq!(out.len(), 1);
        assert!(out[0].1.is_none());
    }

    #[test]
    fn tool_call_frames_emit_implicit_end_on_new_start() {
        let mut open = None;
        let mut count = 0;
        // Start frame for call 1: field 6 with id+name.
        let tc = [encode_string(1, "call_1"), encode_string(2, "shell")].concat();
        let frame = encode_message(6, &tc);
        let events = decode_chat_frame(&frame, &mut open, &mut count);
        assert!(events.iter().any(|e| matches!(e, ProviderEvent::ToolCallStart { id, .. } if id == "call_1")));
        // Start frame for call 2 closes call 1 first.
        let tc2 = [encode_string(1, "call_2"), encode_string(2, "read_file")].concat();
        let frame2 = encode_message(6, &tc2);
        let events2 = decode_chat_frame(&frame2, &mut open, &mut count);
        let end_pos = events2.iter().position(|e| matches!(e, ProviderEvent::ToolCallEnd { index: 0 }));
        let start_pos = events2.iter().position(|e| matches!(e, ProviderEvent::ToolCallStart { index: 1, .. }));
        assert!(end_pos.is_some() && start_pos.is_some() && end_pos < start_pos);
    }

    #[test]
    fn finish_before_delta_in_one_frame_still_delivers_the_delta() {
        // Regression lock for the truncated-arguments flake: protobuf writes
        // #5 finish ahead of #6 delta, and the server packs both into the
        // closing frame when it feels like it. The delta must survive.
        let mut open = Some((0usize, "call_1".to_string()));
        let mut count = 1usize;
        let tc = encode_string(3, "\"}\"");
        let frame = [encode_varint_field(5, 10), encode_message(6, &tc)].concat();
        let events = decode_chat_frame(&frame, &mut open, &mut count);
        let delta_pos = events.iter().position(|e| matches!(e, ProviderEvent::ToolCallArgsDelta { .. }));
        let end_pos = events.iter().position(|e| matches!(e, ProviderEvent::ToolCallEnd { .. }));
        let done_pos = events.iter().position(|e| matches!(e, ProviderEvent::Done { .. }));
        assert!(delta_pos.is_some(), "trailing delta must not be dropped: {events:?}");
        assert!(delta_pos < end_pos && end_pos < done_pos, "order: delta, end, done — got {events:?}");
    }

    /// O4-13: a long Cyrillic/emoji description must truncate on a char
    /// boundary — the naive byte cut lands inside a multibyte character
    /// and panics, killing the completion. Cyrillic is 2 bytes/char and
    /// emoji up to 4, so padding the description to exactly MAX_DESC + n
    /// guarantees the byte cut at MAX_DESC - 24 falls mid-character for
    /// almost every alignment.
    #[test]
    fn tool_spec_truncates_multibyte_description_without_panicking() {
        // Build a description whose byte length exceeds MAX_DESC and whose
        // byte position MAX_DESC - 24 sits inside a multibyte character.
        // "А" is 2 bytes; an odd byte offset inside it is never a boundary.
        let base: String = "А".repeat(4000); // 8000 bytes of Cyrillic
        assert!(base.len() > 6998);
        let tool = crate::types::ToolSpec {
            name: "demo".into(),
            description: base.clone(),
            parameters: serde_json::json!({"type": "object"}),
        };
        // Must not panic; the encoded spec must embed a boundary-cut string.
        let spec = Windsurf::encode_tool_spec(&tool);
        assert!(!spec.is_empty());
        // Emoji variant: 4-byte characters, same guarantee.
        let emoji: String = "🔥".repeat(2000); // 8000 bytes of emoji
        let tool2 = crate::types::ToolSpec {
            name: "demo2".into(),
            description: emoji,
            parameters: serde_json::json!({"type": "object"}),
        };
        let spec2 = Windsurf::encode_tool_spec(&tool2);
        assert!(!spec2.is_empty());
    }

    #[test]
    fn finish_reason_maps_correctly() {
        let mut open = None;
        let mut count = 0;
        for (wire_val, expect) in [(10u64, "tool_calls"), (2, "stop"), (3, "length"), (11, "content_filter")] {
            let frame = encode_varint_field(5, wire_val);
            let events = decode_chat_frame(&frame, &mut open, &mut count);
            assert!(
                events.iter().any(|e| matches!(e, ProviderEvent::Done { stop_reason } if stop_reason == expect)),
                "wire {wire_val} should map to {expect}"
            );
        }
    }
}
