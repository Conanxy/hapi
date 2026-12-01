use crate::runner::Runner;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::{header::HeaderMap, Client, RequestBuilder, Response, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use tauri::ipc::Channel;
use tokio::sync::Mutex;

#[derive(Clone, PartialEq)]
struct Profile {
    url: Url,
    access_token: String,
    headers: HeaderMap,
}

#[derive(Deserialize)]
struct AuthResponse {
    token: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionMetadata {
    name: Option<String>,
    prompt_title: Option<String>,
    path: Option<String>,
    flavor: Option<String>,
    summary: Option<Summary>,
}

#[derive(Serialize, Deserialize)]
struct Summary {
    text: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    id: String,
    active: bool,
    thinking: bool,
    updated_at: u64,
    #[serde(default)]
    pending_request_kinds: Vec<String>,
    #[serde(default)]
    background_task_count: u64,
    #[serde(default)]
    derived_tool_work: bool,
    metadata: Option<SessionMetadata>,
}

#[derive(Serialize, Deserialize)]
pub struct Sessions {
    sessions: Vec<Session>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    id: String,
    local_id: Option<String>,
    seq: Option<u64>,
    content_revision: Option<u64>,
    #[serde(rename(deserialize = "content"), deserialize_with = "read_preview")]
    preview: Option<Preview>,
    created_at: u64,
    invoked_at: Option<u64>,
    scheduled_at: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    author: &'static str,
    text: String,
    tone: &'static str,
    stream_id: Option<String>,
    live: bool,
}

fn make_preview(author: &'static str, tone: &'static str, text: &str) -> Preview {
    const LIMIT: usize = 24_000;
    let end = text.floor_char_boundary(LIMIT.min(text.len()));
    let mut text_preview = text[..end].to_owned();
    if end < text.len() {
        text_preview.push_str("\n…");
    }
    Preview {
        author,
        tone,
        text: text_preview,
        stream_id: None,
        live: false,
    }
}

fn read_preview<'de, D>(deserializer: D) -> Result<Option<Preview>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(message_preview(&Value::deserialize(deserializer)?))
}

fn message_preview(value: &Value) -> Option<Preview> {
    if let Some(text) = value.as_str() {
        if text.starts_with('{') {
            if let Ok(content) = serde_json::from_str::<Value>(text) {
                return message_preview(&content);
            }
        }
        return Some(make_preview("消息", "agent", text));
    }
    let value = if value.get("role").is_some() {
        value
    } else {
        ["/message", "/data/message", "/payload/message"]
            .into_iter()
            .filter_map(|path| value.pointer(path))
            .find(|message| message.get("role").is_some() && message.get("content").is_some())?
    };
    let content = value.get("content")?;
    if value.get("role").and_then(Value::as_str) == Some("user") {
        return content
            .get("text")
            .and_then(Value::as_str)
            .map(|text| make_preview("你", "user", text));
    }
    let data = content.get("data").unwrap_or(content);
    let child = data.get("type").and_then(Value::as_str) == Some("agent-run-trace");
    let data = if child { data.get("message")? } else { data };
    let kind = data.get("type").and_then(Value::as_str);
    if matches!(
        kind,
        Some("reasoning" | "token_count" | "turn_moderation_metadata")
    ) {
        return None;
    }
    if kind == Some("context_compacted") {
        return Some(make_preview("上下文", "tool", "已压缩上下文"));
    }
    let author = if child { "子会话" } else { "助手" };
    if let Some(text) = ["message", "text", "summary"]
        .into_iter()
        .filter_map(|key| data.get(key).and_then(Value::as_str))
        .find(|text| !text.trim().is_empty())
    {
        let mut preview = make_preview(author, "agent", text);
        // Match the Hub's text-stream identity, independent of its message row ID.
        if value.get("role").and_then(Value::as_str) == Some("agent")
            && content.get("type").and_then(Value::as_str) == Some("codex")
            && !child
            && kind == Some("message")
        {
            preview.stream_id = data
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned);
            preview.live = preview.stream_id.is_some()
                && data.get("live").and_then(Value::as_bool) == Some(true);
        }
        return Some(preview);
    }
    if let Some(blocks) = data
        .pointer("/message/content")
        .or_else(|| data.get("content"))
        .and_then(Value::as_array)
    {
        let mut text = String::new();
        for block in blocks {
            if block.get("type").and_then(Value::as_str) == Some("text") {
                if let Some(part) = block.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    let capacity = 24_004usize.saturating_sub(text.len());
                    text.push_str(&part[..part.floor_char_boundary(capacity.min(part.len()))]);
                    if text.len() >= 24_000 {
                        break;
                    }
                }
            }
        }
        if !text.trim().is_empty() {
            return Some(make_preview(author, "agent", &text));
        }
    }
    ["name", "toolName", "title"]
        .into_iter()
        .find_map(|key| data.get(key).and_then(Value::as_str))
        .map(|name| make_preview("工具", "tool", name))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagePage {
    has_more: bool,
    next_before_at: Option<u64>,
    next_before_seq: Option<u64>,
    epoch: u64,
    reset: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Messages {
    messages: Vec<Message>,
    page: MessagePage,
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum Feed {
    Connected {
        resumed: bool,
    },
    Reset,
    Disconnected {
        detail: String,
    },
    Message {
        message: Message,
    },
    Consumed {
        local_ids: Vec<String>,
        invoked_at: u64,
    },
    Cancelled {
        message_id: String,
    },
    Invalidate,
}

#[derive(Deserialize)]
struct Handshake {
    status: String,
    resume: Option<String>,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
enum HubEvent {
    ConnectionChanged {
        data: Handshake,
    },
    MessageReceived {
        message: Message,
    },
    MessagesConsumed {
        local_ids: Vec<String>,
        invoked_at: u64,
    },
    MessageCancelled {
        message_id: String,
    },
    SessionRemoved,
    MessagesInvalidated,
    MessagesRequeued,
    ScheduledMatured,
    #[serde(other)]
    Other,
}

pub struct Hub {
    client: Client,
    token_cache: Mutex<Option<(Profile, String)>>,
}

impl Hub {
    pub fn new() -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .build()?,
            token_cache: Default::default(),
        })
    }

    pub async fn base_url(runner: &Runner) -> Result<Url, String> {
        runner.hub_url().await
    }

    async fn profile(runner: &Runner) -> Result<Profile, String> {
        let credentials = runner.hub_credentials().await?;
        let mut headers = HeaderMap::new();
        for (name, value) in credentials.headers {
            let name = reqwest::header::HeaderName::try_from(name)
                .map_err(|_| "HAPI 附加请求头名称无效")?;
            if matches!(
                name.as_str(),
                "authorization"
                    | "host"
                    | "content-type"
                    | "accept"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
            ) {
                continue;
            }
            let mut value = reqwest::header::HeaderValue::from_str(&value)
                .map_err(|_| "HAPI 附加请求头内容无效")?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        Ok(Profile {
            url: credentials.url,
            access_token: credentials.access_token,
            headers,
        })
    }

    async fn jwt(&self, profile: &Profile, rejected: Option<&str>) -> Result<String, String> {
        let mut cache = self.token_cache.lock().await;
        if let Some((current, token)) = cache.as_ref() {
            if current == profile && rejected != Some(token.as_str()) {
                return Ok(token.clone());
            }
        }
        let response = self
            .client
            .post(endpoint(&profile.url, &["api", "auth"])?)
            .headers(profile.headers.clone())
            .timeout(Duration::from_secs(7))
            .json(&serde_json::json!({ "accessToken": profile.access_token }))
            .send()
            .await
            .map_err(network_error)?;
        let auth: AuthResponse = read_json(response).await?;
        *cache = Some((profile.clone(), auth.token.clone()));
        Ok(auth.token)
    }

    async fn request(
        &self,
        profile: &Profile,
        make: impl Fn() -> Result<RequestBuilder, String>,
    ) -> Result<Response, String> {
        let token = self.jwt(profile, None).await?;
        let request = |token: &str| -> Result<_, String> {
            Ok(make()?
                .headers(profile.headers.clone())
                .bearer_auth(token)
                .send())
        };
        let response = tokio::time::timeout(Duration::from_secs(8), request(&token)?)
            .await
            .map_err(|_| "连接 Hub 超时".to_string())?
            .map_err(network_error)?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let token = self.jwt(profile, Some(&token)).await?;
        tokio::time::timeout(Duration::from_secs(8), request(&token)?)
            .await
            .map_err(|_| "连接 Hub 超时".to_string())?
            .map_err(network_error)
    }

    pub async fn sessions(
        &self,
        runner: &Runner,
        session_ids: &[String],
    ) -> Result<Sessions, String> {
        let profile = Self::profile(runner).await?;
        let batches: Vec<_> = if session_ids.is_empty() {
            vec![session_ids]
        } else {
            session_ids.chunks(80).collect()
        };
        let mut sessions = Vec::new();
        for batch in batches {
            let response = self
                .request(&profile, || {
                    let mut url = endpoint(&profile.url, &["api", "sessions"])?;
                    let mut query = url.query_pairs_mut();
                    if batch.is_empty() {
                        query.append_pair("sessionId", "").append_pair("limit", "1");
                    } else {
                        query
                            .append_pair("active", "true")
                            .append_pair("limit", "500")
                            .extend_pairs(batch.iter().map(|id| ("sessionId", id)));
                    }
                    drop(query);
                    Ok(self.client.get(url).timeout(Duration::from_secs(7)))
                })
                .await?;
            let response: Sessions = read_json(response).await?;
            // The desktop panel always displays only Runner's local IDs.
            sessions.extend(
                response
                    .sessions
                    .into_iter()
                    .filter(|row| batch.contains(&row.id)),
            );
        }
        Ok(Sessions { sessions })
    }

    pub async fn messages(
        &self,
        runner: &Runner,
        session_id: &str,
        before: Option<(u64, u64, u64)>,
    ) -> Result<Messages, String> {
        let profile = Self::profile(runner).await?;
        let response = self
            .request(&profile, || {
                let mut url = endpoint(&profile.url, &["api", "sessions", session_id, "messages"])?;
                url.query_pairs_mut().append_pair("limit", "50");
                if let Some((at, seq, epoch)) = before {
                    url.query_pairs_mut()
                        .append_pair("beforeAt", &at.to_string())
                        .append_pair("beforeSeq", &seq.to_string())
                        .append_pair("epoch", &epoch.to_string());
                }
                Ok(self.client.get(url).timeout(Duration::from_secs(7)))
            })
            .await?;
        read_json(response).await
    }

    pub async fn subscribe(&self, runner: &Runner, session_id: &str, feed: Channel<Feed>) {
        let mut delay = 1;
        let mut cursor = String::new();
        let mut last_profile = None;
        loop {
            let result = match Self::profile(runner).await {
                Ok(profile) => {
                    if last_profile
                        .as_ref()
                        .is_some_and(|previous| previous != &profile)
                    {
                        cursor.clear();
                        if feed.send(Feed::Reset).is_err() {
                            return;
                        }
                    }
                    last_profile = Some(profile.clone());
                    self.stream_once(&profile, session_id, &feed, &mut cursor, &mut delay)
                        .await
                }
                Err(error) => Err(error),
            };
            let Err(detail) = result else {
                return;
            };
            if feed.send(Feed::Disconnected { detail }).is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(30);
        }
    }

    async fn stream_once(
        &self,
        profile: &Profile,
        session_id: &str,
        feed: &Channel<Feed>,
        cursor: &mut String,
        delay: &mut u64,
    ) -> Result<(), String> {
        let response = self
            .request(profile, || {
                let mut url = endpoint(&profile.url, &["api", "events"])?;
                url.query_pairs_mut().append_pair("sessionId", session_id);
                let mut request = self.client.get(url).header("accept", "text/event-stream");
                if !cursor.is_empty() {
                    request = request.header("Last-Event-ID", cursor.as_str());
                }
                Ok(request)
            })
            .await?;
        if !response.status().is_success() {
            return Err(status_error(response.status()));
        }
        let mut stream = response.bytes_stream().eventsource();
        loop {
            let item = tokio::time::timeout(Duration::from_secs(65), stream.next())
                .await
                .map_err(|_| "Hub 实时连接心跳超时".to_string())?
                .ok_or("Hub 实时连接已断开")?
                .map_err(|_| "Hub 实时连接已断开".to_string())?;
            let update = match serde_json::from_str::<HubEvent>(&item.data) {
                Ok(HubEvent::ConnectionChanged { data }) if data.status == "connected" => {
                    *delay = 1;
                    let resumed = data.resume.as_deref() == Some("ok");
                    if !resumed {
                        cursor.clear();
                    }
                    Some(Feed::Connected { resumed })
                }
                Ok(HubEvent::MessageReceived { message }) => Some(Feed::Message { message }),
                Ok(HubEvent::MessagesConsumed {
                    local_ids,
                    invoked_at,
                }) => Some(Feed::Consumed {
                    local_ids,
                    invoked_at,
                }),
                Ok(HubEvent::MessageCancelled { message_id }) => {
                    Some(Feed::Cancelled { message_id })
                }
                Ok(
                    HubEvent::SessionRemoved
                    | HubEvent::MessagesInvalidated
                    | HubEvent::MessagesRequeued
                    | HubEvent::ScheduledMatured,
                )
                | Err(_) => Some(Feed::Invalidate),
                _ => None,
            };
            if let Some(update) = update {
                if feed.send(update).is_err() {
                    return Ok(());
                }
            }
            // The channel is ordered. The view repairs any overflow with a recent page.
            if !item.id.is_empty() {
                *cursor = item.id;
            }
        }
    }
}

fn endpoint(base: &Url, path: &[&str]) -> Result<Url, String> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| "Hub 地址无效")?
        .pop_if_empty()
        .extend(path);
    Ok(url)
}

fn network_error(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "连接 Hub 超时".into()
    } else {
        "无法连接 Hub".into()
    }
}

fn status_error(status: StatusCode) -> String {
    match status {
        StatusCode::UNAUTHORIZED => "Hub 拒绝登录，请检查 HAPI 访问令牌".into(),
        StatusCode::NOT_FOUND => "Hub 中找不到该会话或接口".into(),
        _ => format!("Hub 返回 HTTP {}", status.as_u16()),
    }
}

async fn read_json<T: DeserializeOwned>(response: Response) -> Result<T, String> {
    if !response.status().is_success() {
        return Err(status_error(response.status()));
    }
    response.json().await.map_err(|error| {
        if error.is_timeout() {
            network_error(error)
        } else {
            "Hub 返回了无法识别的数据".into()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_hub_chat_shapes_without_sending_raw_payloads_to_the_view() {
        for fixture in [
            include_str!("../../../../shared/fixtures/chat/claude-assistant-text.json"),
            include_str!(
                "../../../../shared/fixtures/chat/codex-compaction-summary-before-boundary.json"
            ),
        ] {
            let document: Value = serde_json::from_str(fixture).unwrap();
            let messages = document
                .pointer("/input/messages")
                .unwrap()
                .as_array()
                .unwrap();
            let previews: Vec<_> = messages
                .iter()
                .map(|raw| {
                    let message: Message = serde_json::from_value(raw.clone()).unwrap();
                    let payload = serde_json::to_value(message).unwrap();
                    assert!(payload.get("content").is_none());
                    payload
                })
                .collect();
            assert!(previews
                .iter()
                .any(|row| row.pointer("/preview/tone").and_then(Value::as_str) == Some("agent")));
        }
    }

    #[test]
    fn retains_stream_identity_and_content_revision_on_hub_events() {
        let event = serde_json::json!({
            "type": "message-received",
            "message": {
                "id": "db-id",
                "seq": 8,
                "createdAt": 10,
                "contentRevision": 9,
                "content": {
                    "role": "agent",
                    "content": {
                        "type": "codex",
                        "data": { "type": "message", "id": "stream-id", "live": true, "message": "partial" }
                    }
                }
            }
        });
        let HubEvent::MessageReceived { message } = serde_json::from_value(event).unwrap() else {
            panic!()
        };
        let preview = message.preview.unwrap();
        assert_eq!(preview.stream_id.as_deref(), Some("stream-id"));
        assert!(preview.live);
        assert_eq!(message.content_revision, Some(9));
    }

    #[test]
    fn caps_large_previews_on_a_character_boundary() {
        let large = "交".repeat(10_000);
        let preview = make_preview("助手", "agent", &large);
        assert!(preview.text.ends_with("…"));
        assert!(preview.text.len() <= 24_004);
    }
}
