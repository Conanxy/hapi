use crate::runner::Runner;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::{header::HeaderMap, Client, RequestBuilder, Response, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::{env, time::Duration};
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
    #[serde(rename(deserialize = "content"), deserialize_with = "read_preview")]
    preview: Option<Preview>,
    created_at: u64,
    invoked_at: Option<u64>,
    scheduled_at: Option<u64>,
}

#[derive(Serialize)]
struct Preview {
    author: &'static str,
    text: String,
    tone: &'static str,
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
        return Some(make_preview(author, "agent", text));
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
    Connected,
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
        runner.hub_url(&runner.settings().await?).await
    }

    async fn profile(runner: &Runner) -> Result<Profile, String> {
        let settings = runner.settings().await?;
        let url = runner.hub_url(&settings).await?;
        let access_token = env::var("CLI_API_TOKEN")
            .ok()
            .filter(|token| !token.trim().is_empty())
            .or(settings.cli_api_token)
            .filter(|token| !token.trim().is_empty())
            .ok_or("本机 HAPI 尚未登录，请先配置 HAPI 访问令牌")?;
        let mut headers = HeaderMap::new();
        let configured = if let Ok(json) = env::var("HAPI_EXTRA_HEADERS_JSON") {
            serde_json::from_str(&json).map_err(|_| "HAPI 附加请求头格式无效")?
        } else {
            settings.extra_headers.unwrap_or_default()
        };
        for (name, value) in configured {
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
            url,
            access_token,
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
        runner: &Runner,
        make: impl Fn(&Profile) -> Result<RequestBuilder, String>,
    ) -> Result<Response, String> {
        let profile = Self::profile(runner).await?;
        let token = self.jwt(&profile, None).await?;
        let request = |token: &str| -> Result<_, String> {
            Ok(make(&profile)?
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
        let token = self.jwt(&profile, Some(&token)).await?;
        tokio::time::timeout(Duration::from_secs(8), request(&token)?)
            .await
            .map_err(|_| "连接 Hub 超时".to_string())?
            .map_err(network_error)
    }

    pub async fn sessions(&self, runner: &Runner) -> Result<Sessions, String> {
        let response = self
            .request(runner, |profile| {
                Ok(self
                    .client
                    .get(endpoint(&profile.url, &["api", "sessions"])?)
                    .query(&[("active", "true"), ("limit", "500")])
                    .timeout(Duration::from_secs(7)))
            })
            .await?;
        read_json(response).await
    }

    pub async fn messages(
        &self,
        runner: &Runner,
        session_id: &str,
        before: Option<(u64, u64, u64)>,
    ) -> Result<Messages, String> {
        let response = self
            .request(runner, |profile| {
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
        loop {
            let result = self
                .stream_once(runner, session_id, &feed, &mut delay)
                .await;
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
        runner: &Runner,
        session_id: &str,
        feed: &Channel<Feed>,
        delay: &mut u64,
    ) -> Result<(), String> {
        let response = self
            .request(runner, |profile| {
                let mut url = endpoint(&profile.url, &["api", "events"])?;
                url.query_pairs_mut().append_pair("sessionId", session_id);
                Ok(self.client.get(url).header("accept", "text/event-stream"))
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
            let Ok(event) = serde_json::from_str::<Value>(&item.data) else {
                continue;
            };
            let wire_type = event.get("type").and_then(Value::as_str);
            let update = match wire_type {
                Some("connection-changed")
                    if event.pointer("/data/status").and_then(Value::as_str)
                        == Some("connected") =>
                {
                    *delay = 1;
                    Feed::Connected
                }
                Some("message-received") => event
                    .get("message")
                    .cloned()
                    .and_then(|message| serde_json::from_value(message).ok())
                    .map(|message| Feed::Message { message })
                    .unwrap_or(Feed::Invalidate),
                Some("messages-consumed") => {
                    match (
                        event
                            .get("localIds")
                            .cloned()
                            .and_then(|ids| serde_json::from_value(ids).ok()),
                        event.get("invokedAt").and_then(Value::as_u64),
                    ) {
                        (Some(local_ids), Some(invoked_at)) => Feed::Consumed {
                            local_ids,
                            invoked_at,
                        },
                        _ => Feed::Invalidate,
                    }
                }
                Some("message-cancelled") => event
                    .get("messageId")
                    .and_then(Value::as_str)
                    .map(|id| Feed::Cancelled {
                        message_id: id.to_owned(),
                    })
                    .unwrap_or(Feed::Invalidate),
                Some(
                    "session-removed"
                    | "messages-invalidated"
                    | "messages-requeued"
                    | "scheduled-matured",
                ) => Feed::Invalidate,
                _ => continue,
            };
            if feed.send(update).is_err() {
                return Ok(());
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
    fn caps_large_previews_on_a_character_boundary() {
        let large = "交".repeat(10_000);
        let preview = make_preview("助手", "agent", &large);
        assert!(preview.text.ends_with("…"));
        assert!(preview.text.len() <= 24_004);
    }
}
