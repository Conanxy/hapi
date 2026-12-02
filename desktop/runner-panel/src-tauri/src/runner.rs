use crate::memory::{self, RunnerMemory, SessionMemory};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt},
    process::Command,
};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunnerFile {
    pid: u32,
    http_port: u16,
    start_time: String,
    started_with_cli_version: String,
    last_heartbeat: Option<String>,
    runner_log_path: Option<PathBuf>,
    started_with_api_url: Option<String>,
    started_with_cli_api_token_hash: Option<String>,
    started_with_extra_headers_hash: Option<String>,
    started_with_argv: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalSession {
    happy_session_id: String,
    pid: u32,
    started_by: String,
    #[serde(skip_deserializing)]
    memory: Option<SessionMemory>,
}

#[derive(Deserialize)]
struct Children {
    children: Vec<LocalSession>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    status: &'static str,
    pid: Option<u32>,
    version: Option<String>,
    heartbeat: Option<String>,
    memory: RunnerMemory,
    sessions: Vec<LocalSession>,
    detail: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopOutcome {
    Stopped,
    AlreadyGone,
    StillAlive,
    Unknown,
}

#[derive(Deserialize)]
struct StopResponse {
    status: StopOutcome,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub api_url: Option<String>,
    pub server_url: Option<String>,
    pub cli_api_token: Option<String>,
    pub extra_headers: Option<BTreeMap<String, String>>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct LaunchProfile {
    home: PathBuf,
    hub_url: Option<String>,
    token_hash: Option<String>,
    headers_hash: Option<String>,
    workspace_roots: Vec<String>,
}

struct HubTarget {
    url: Url,
    fingerprints: Option<(Option<String>, Option<String>)>,
}

pub struct HubCredentials {
    pub url: Url,
    pub access_token: String,
    pub headers: BTreeMap<String, String>,
}

impl HubTarget {
    fn check(&self, token: &str, headers: &BTreeMap<String, String>) -> Result<(), String> {
        if let Some((token_hash, headers_hash)) = &self.fingerprints {
            match token_hash {
                Some(expected) if expected == &fingerprint(token) => {}
                Some(_) => return Err("HAPI 令牌与 Runner 使用的 Hub 配置不一致".into()),
                None => return Err("无法验证 Runner 保存的 Hub 凭据，请配置 Hub 地址和令牌".into()),
            }
            if &header_fingerprint(headers)? != headers_hash {
                return Err("HAPI 附加请求头与 Runner 使用的 Hub 配置不一致".into());
            }
        }
        Ok(())
    }
}

pub struct Runner {
    home: PathBuf,
    http: Client,
    last_known: Mutex<Option<RunnerFile>>,
    operation: tokio::sync::Mutex<()>,
    profile_path: PathBuf,
    profile: tokio::sync::Mutex<Option<LaunchProfile>>,
}

impl Runner {
    pub fn new(profile_path: PathBuf) -> Result<Self, Box<dyn std::error::Error>> {
        let user = dirs::home_dir().ok_or("无法确定当前用户目录")?;
        let home = env::var_os("HAPI_HOME")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .map(|path| match path.strip_prefix("~") {
                Ok(relative) => user.join(relative),
                Err(_) => path,
            })
            .unwrap_or_else(|| user.join(".hapi"));
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(1))
            .build()?;
        let profile = std::fs::read(&profile_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<LaunchProfile>(&bytes).ok())
            .filter(|profile| profile.home == home);
        Ok(Self {
            home,
            http,
            last_known: Mutex::new(None),
            operation: Default::default(),
            profile_path,
            profile: tokio::sync::Mutex::new(profile),
        })
    }

    pub async fn settings(&self) -> Result<Settings, String> {
        match fs::read(self.home.join("settings.json")).await {
            Ok(contents) => serde_json::from_slice(&contents)
                .map_err(|_| "无法读取 HAPI 设置，请检查 settings.json".into()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Settings::default()),
            Err(_) => Err("无法读取 HAPI 设置文件".into()),
        }
    }

    async fn state_file(&self) -> Result<Option<RunnerFile>, String> {
        let file = self.home.join("runner.state.json");
        // Runner may rewrite the file between open and read.
        for retry in [true, false] {
            match fs::read(&file).await {
                Ok(bytes) => match serde_json::from_slice::<RunnerFile>(&bytes) {
                    Ok(state) if state.pid > 0 && state.http_port > 0 => return Ok(Some(state)),
                    _ if retry => tokio::time::sleep(Duration::from_millis(50)).await,
                    _ => return Err("无法读取 Runner 状态文件".into()),
                },
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err("无法读取 Runner 状态文件".into()),
            }
        }
        unreachable!()
    }

    async fn remember(&self, state: RunnerFile) {
        let next = LaunchProfile {
            home: self.home.clone(),
            hub_url: state
                .started_with_api_url
                .as_deref()
                .and_then(|value| validate_hub_url(value).ok())
                .map(|url| url.to_string()),
            token_hash: state.started_with_cli_api_token_hash.clone(),
            headers_hash: state.started_with_extra_headers_hash.clone(),
            workspace_roots: workspace_roots(
                state.started_with_argv.as_deref().unwrap_or_default(),
            )
            .into_iter()
            .map(str::to_owned)
            .collect(),
        };
        *self.last_known.lock().unwrap() = Some(state);
        let mut profile = self.profile.lock().await;
        if profile.as_ref() == Some(&next) {
            return;
        }
        if let Some(dir) = self.profile_path.parent() {
            if let Ok(data) = serde_json::to_vec(&next) {
                let temp = self
                    .profile_path
                    .with_extension(format!("{}.tmp", std::process::id()));
                if fs::create_dir_all(dir).await.is_ok() && fs::write(&temp, data).await.is_ok() {
                    let _ = fs::rename(temp, &self.profile_path).await;
                }
            }
        }
        *profile = Some(next);
    }

    async fn hub_target(&self, settings: &Settings) -> Result<HubTarget, String> {
        let state = self.state_file().await?;
        let configured = env::var("HAPI_API_URL")
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| settings.api_url.clone())
            .or_else(|| settings.server_url.clone());
        if let Some(state) = state {
            if let Some(address) = state.started_with_api_url {
                let url = validate_hub_url(&address)?;
                let fingerprints = if state.started_with_cli_api_token_hash.is_some()
                    || configured
                        .as_deref()
                        .and_then(|value| validate_hub_url(value).ok())
                        .as_ref()
                        != Some(&url)
                {
                    Some((
                        state.started_with_cli_api_token_hash,
                        state.started_with_extra_headers_hash,
                    ))
                } else {
                    None
                };
                return Ok(HubTarget { url, fingerprints });
            }
        }
        if let Some(address) = configured {
            return Ok(HubTarget {
                url: validate_hub_url(&address)?,
                fingerprints: None,
            });
        }
        let profile = self.profile.lock().await;
        let saved = profile
            .as_ref()
            .ok_or("未找到 Hub 地址，请先完成 HAPI 本机配置")?;
        let address = saved
            .hub_url
            .as_deref()
            .ok_or("未找到 Hub 地址，请先完成 HAPI 本机配置")?;
        Ok(HubTarget {
            url: validate_hub_url(address)?,
            fingerprints: Some((saved.token_hash.clone(), saved.headers_hash.clone())),
        })
    }

    pub async fn hub_url(&self) -> Result<Url, String> {
        Ok(self.hub_target(&self.settings().await?).await?.url)
    }

    pub async fn hub_credentials(&self) -> Result<HubCredentials, String> {
        let settings = self.settings().await?;
        let target = self.hub_target(&settings).await?;
        let configured_url = settings
            .api_url
            .as_deref()
            .or(settings.server_url.as_deref());
        let use_saved_credentials = target.fingerprints.is_some()
            || configured_url
                .is_none_or(|address| validate_hub_url(address).ok().as_ref() == Some(&target.url));
        let access_token = env::var("CLI_API_TOKEN")
            .ok()
            .filter(|token| !token.trim().is_empty())
            .or_else(|| settings.cli_api_token.filter(|_| use_saved_credentials))
            .map(|token| token.trim().to_owned())
            .filter(|token| !token.is_empty())
            .ok_or("本机 HAPI 尚未登录，请先配置 HAPI 访问令牌")?;
        let headers = if let Ok(json) = env::var("HAPI_EXTRA_HEADERS_JSON") {
            serde_json::from_str(&json).map_err(|_| "HAPI 附加请求头格式无效")?
        } else {
            settings
                .extra_headers
                .filter(|_| use_saved_credentials)
                .unwrap_or_default()
        };
        target.check(&access_token, &headers)?;
        Ok(HubCredentials {
            url: target.url,
            access_token,
            headers,
        })
    }

    async fn post<T: serde::de::DeserializeOwned>(
        &self,
        state: &RunnerFile,
        path: &str,
        body: serde_json::Value,
        seconds: u64,
    ) -> Result<T, String> {
        let url = format!("http://127.0.0.1:{}{path}", state.http_port);
        let response = self
            .http
            .post(url)
            .timeout(Duration::from_secs(seconds))
            .json(&body)
            .send()
            .await
            .map_err(|_| "本机 Runner 控制接口无响应".to_string())?;
        if !response.status().is_success() {
            return Err(format!(
                "本机 Runner 返回 HTTP {}",
                response.status().as_u16()
            ));
        }
        response
            .json()
            .await
            .map_err(|_| "本机 Runner 返回了无效数据".into())
    }

    async fn children(&self, state: &RunnerFile) -> Result<Vec<LocalSession>, String> {
        self.post::<Children>(state, "/list", serde_json::json!({}), 2)
            .await
            .map(|x| x.children)
    }

    pub async fn snapshot(&self) -> Snapshot {
        let mut result = Snapshot {
            status: "stopped",
            pid: None,
            version: None,
            heartbeat: None,
            memory: RunnerMemory::default(),
            sessions: Vec::new(),
            detail: None,
        };
        match self.state_file().await {
            Ok(Some(state)) => {
                result.pid = Some(state.pid);
                result.version = Some(state.started_with_cli_version.clone());
                result.heartbeat = state.last_heartbeat.clone();
                match self.children(&state).await {
                    Ok(mut rows) => {
                        let pid = state.pid;
                        let session_pids: Vec<_> = rows.iter().map(|row| row.pid).collect();
                        if let Ok(sample) =
                            tokio::task::spawn_blocking(move || memory::sample(pid, &session_pids))
                                .await
                        {
                            for row in &mut rows {
                                row.memory = sample.sessions.get(&row.pid).copied();
                            }
                            result.memory = sample.runner;
                        }
                        self.remember(state).await;
                        result.status = "running";
                        result.sessions = rows;
                    }
                    Err(error) => {
                        if matches!(runner_process(state.pid).await, Ok(false)) {
                            result.pid = None;
                            result.version = None;
                            result.heartbeat = None;
                            result.detail = Some("上一次 Runner 已退出".into());
                        } else {
                            result.status = "unavailable";
                            result.detail = Some(error);
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(error) => {
                result.status = "unavailable";
                result.detail = Some(error);
            }
        }
        result
    }

    pub async fn stop_session(&self, session_id: &str) -> Result<StopOutcome, String> {
        let _operation = self.operation.lock().await;
        let state = self.state_file().await?.ok_or("Runner 已停止")?;
        if !self
            .children(&state)
            .await?
            .iter()
            .any(|row| row.happy_session_id == session_id)
        {
            return Ok(StopOutcome::Unknown);
        }
        let current = self.state_file().await?.ok_or("Runner 已停止")?;
        if (state.pid, state.http_port, &state.start_time)
            != (current.pid, current.http_port, &current.start_time)
        {
            return Err("Runner 已更换，请刷新后重试".into());
        }
        if !runner_process(current.pid).await? {
            return Ok(StopOutcome::Unknown);
        }
        self.post::<StopResponse>(
            &current,
            "/stop-session",
            serde_json::json!({ "sessionId": session_id }),
            35,
        )
        .await
        .map(|response| response.status)
    }

    pub async fn service(&self, start: bool) -> Result<(), String> {
        let _operation = self.operation.lock().await;
        let current = self.state_file().await?;
        if let Some(state) = current {
            if runner_process(state.pid).await? {
                if start {
                    return Err("Runner 已在运行".into());
                }
                self.children(&state).await?;
                self.remember(state).await;
            } else if !start {
                return Err("上一次 Runner 已退出，请刷新状态".into());
            }
        } else if !start {
            return Ok(());
        }
        let cli =
            find_hapi().ok_or("找不到 hapi，请设置 HAPI_RUNNER_PANEL_CLI 为 hapi 的绝对路径")?;
        let inherited = env::var_os("PATH").unwrap_or_default();
        let paths = cli
            .parent()
            .into_iter()
            .map(Path::to_path_buf)
            .chain(env::split_paths(&inherited));
        let path = env::join_paths(paths).map_err(|_| "无法构建 hapi 的 PATH")?;
        let mut command = Command::new(cli);
        command
            .args(["runner", if start { "start" } else { "stop" }])
            .env("HAPI_HOME", &self.home)
            .env("PATH", path)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if start {
            let credentials = self.hub_credentials().await?;
            command
                .env("HAPI_API_URL", credentials.url.as_str())
                .env("CLI_API_TOKEN", credentials.access_token)
                .env(
                    "HAPI_EXTRA_HEADERS_JSON",
                    serde_json::to_string(&credentials.headers)
                        .map_err(|_| "无法读取 HAPI 附加请求头")?,
                );
            if let Some(profile) = self.profile.lock().await.as_ref() {
                command.args(&profile.workspace_roots);
            }
        }
        let status = tokio::time::timeout(Duration::from_secs(22), command.status())
            .await
            .map_err(|_| "Runner 启停请求超时，请刷新状态")?
            .map_err(|_| "无法执行本机 hapi")?;
        if !status.success() {
            return Err("Runner 启停失败，请查看 Runner 日志".into());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        loop {
            let state = self.state_file().await?;
            match (start, state) {
                (false, None) => return Ok(()),
                (true, Some(state)) if self.children(&state).await.is_ok() => {
                    self.remember(state).await;
                    return Ok(());
                }
                _ if tokio::time::Instant::now() >= deadline => {
                    return Err("Runner 尚未确认完成启停，请刷新状态".into());
                }
                _ => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
    }

    pub async fn log_tail(&self) -> Result<String, String> {
        let dir = fs::canonicalize(self.home.join("logs"))
            .await
            .map_err(|_| "没有 Runner 日志目录")?;
        let preferred = self
            .state_file()
            .await
            .ok()
            .flatten()
            .or_else(|| self.last_known.lock().unwrap().clone())
            .and_then(|state| state.runner_log_path);
        let path = match preferred {
            Some(path) => match fs::canonicalize(path).await {
                Ok(path) if path.starts_with(&dir) => Some(path),
                _ => None,
            },
            None => None,
        };
        let path = if let Some(path) = path {
            path
        } else {
            let mut dir_entries = fs::read_dir(&dir)
                .await
                .map_err(|_| "无法读取 Runner 日志目录")?;
            let mut newest = None;
            while let Some(entry) = dir_entries
                .next_entry()
                .await
                .map_err(|_| "无法扫描 Runner 日志")?
            {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if (name.contains("runner") && name.ends_with(".log"))
                    && entry.file_type().await.is_ok_and(|t| t.is_file())
                {
                    let modified = entry
                        .metadata()
                        .await
                        .ok()
                        .and_then(|info| info.modified().ok());
                    if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
                        newest = Some((modified, entry.path()));
                    }
                }
            }
            newest.map(|(_, path)| path).ok_or("没有找到 Runner 日志")?
        };
        let mut file = fs::File::open(path)
            .await
            .map_err(|_| "无法打开 Runner 日志")?;
        let meta = file
            .metadata()
            .await
            .map_err(|_| "无法读取 Runner 日志信息")?;
        if !meta.is_file() {
            return Err("Runner 日志路径不是普通文件".into());
        }
        let offset = meta.len().saturating_sub(48 * 1024);
        file.seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(|_| "无法定位 Runner 日志")?;
        let mut bytes = Vec::new();
        file.take(48 * 1024)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "无法读取 Runner 日志")?;
        if offset > 0 {
            if let Some(end) = bytes.iter().position(|b| *b == b'\n') {
                bytes.drain(..=end);
            }
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn fingerprint(value: &str) -> String {
    let mut output = String::with_capacity(64);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in Sha256::digest(value.as_bytes()) {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 15)]));
    }
    output
}

fn header_fingerprint(headers: &BTreeMap<String, String>) -> Result<Option<String>, String> {
    if headers.is_empty() {
        return Ok(None);
    }
    // The CLI hashes Object.entries(headers) sorted by header name.
    let entries: Vec<_> = headers.iter().collect();
    let encoded = serde_json::to_string(&entries).map_err(|_| "无法校验 HAPI 附加请求头")?;
    Ok(Some(fingerprint(&encoded)))
}

fn validate_hub_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "HAPI 中的 Hub 地址无效")?;
    let loopback = url
        .host_str()
        .is_some_and(|host| matches!(host, "localhost" | "127.0.0.1" | "[::1]"));
    if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Hub 地址需要 HTTPS，本机 Hub 可使用 HTTP".into());
    }
    Ok(url)
}

async fn runner_process(pid: u32) -> Result<bool, String> {
    let mut command = Command::new("/bin/ps");
    command
        .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
        .kill_on_drop(true);
    let result = tokio::time::timeout(Duration::from_secs(1), command.output())
        .await
        .map_err(|_| "检查 Runner 进程超时")?
        .map_err(|_| "无法检查 Runner 进程")?;
    if result.status.code() == Some(1) && result.stdout.is_empty() {
        return Ok(false);
    }
    let line = String::from_utf8_lossy(&result.stdout);
    if !result.status.success() || line.trim().is_empty() {
        return Err("无法确认 Runner 进程身份".into());
    }
    let mut arguments = line.split_whitespace();
    Ok(arguments.any(|arg| arg == "runner") && arguments.any(|arg| arg == "start-sync"))
}

fn workspace_roots(args: &[String]) -> Vec<&str> {
    let mut roots = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--workspace-root" {
            if let Some(path) = args.next().filter(|path| !path.starts_with("--")) {
                roots.extend([arg, path]);
            }
        } else if arg.starts_with("--workspace-root=") {
            roots.push(arg);
        }
    }
    roots
}

fn find_hapi() -> Option<PathBuf> {
    if let Some(path) = env::var_os("HAPI_RUNNER_PANEL_CLI").map(PathBuf::from) {
        return (path.is_absolute() && path.is_file()).then_some(path);
    }
    let path = env::var_os("PATH").unwrap_or_default();
    let user = dirs::home_dir()?;
    let common = [
        user.join(".local/bin"),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
    ];
    if let Some(path) = env::split_paths(&path)
        .chain(common)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("hapi"))
        .find(|path| path.is_file())
    {
        return Some(path);
    }
    // Finder-launched apps do not receive the interactive nvm PATH.
    let nvm = env::var_os("NVM_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| user.join(".nvm"));
    if let Ok(entries) = std::fs::read_dir(nvm.join("versions/node")) {
        return entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let version: Vec<u32> = entry
                    .file_name()
                    .to_str()?
                    .trim_start_matches('v')
                    .split('.')
                    .map(str::parse)
                    .collect::<Result<_, _>>()
                    .ok()?;
                let cli = entry.path().join("bin/hapi");
                cli.is_file().then_some((version, cli))
            })
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, cli)| cli);
    }
    None
}

pub fn session_url(mut base: Url, session_id: &str) -> Result<Url, String> {
    base.path_segments_mut()
        .map_err(|_| "无法构建会话链接")?
        .pop_if_empty()
        .extend(["sessions", session_id]);
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_runner_with_only_the_previous_workspace_flags() {
        let args = [
            "runner",
            "start-sync",
            "--workspace-root",
            "/a b",
            "--other",
            "arg",
            "--workspace-root=/c",
        ]
        .map(String::from);
        assert_eq!(
            workspace_roots(&args),
            ["--workspace-root", "/a b", "--workspace-root=/c"]
        );
    }

    #[test]
    fn builds_hub_session_path_with_escaped_id() {
        assert_eq!(
            session_url(Url::parse("https://example.com/hapi/").unwrap(), "a/b")
                .unwrap()
                .as_str(),
            "https://example.com/hapi/sessions/a%2Fb"
        );
    }
    #[test]
    fn checks_the_runner_credential_fingerprints_before_using_its_address() {
        assert_eq!(
            fingerprint("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let headers = BTreeMap::from([("Z".into(), "one".into()), ("A".into(), "two".into())]);
        assert_eq!(
            header_fingerprint(&headers).unwrap(),
            Some(fingerprint(r#"[["A","two"],["Z","one"]]"#))
        );
        let mut target = HubTarget {
            url: Url::parse("https://example.com").unwrap(),
            fingerprints: Some((
                Some(fingerprint("expected")),
                header_fingerprint(&headers).unwrap(),
            )),
        };
        assert!(target.check("expected", &headers).is_ok());
        assert!(target.check("a different token", &headers).is_err());
        assert!(target.check("expected", &BTreeMap::new()).is_err());
        target.fingerprints = Some((None, None));
        assert!(target.check("unverified", &BTreeMap::new()).is_err());
    }

    #[test]
    #[ignore = "requires an already-running local Runner"]
    fn lists_local_sessions_with_an_unreachable_hub() {
        use crate::hub::Hub;

        let dir = env::temp_dir().join(format!("hapi-runner-panel-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let mut runner = Runner::new(dir.join("panel.json")).unwrap();
        let live_state = std::fs::read(runner.home.join("runner.state.json")).unwrap();
        let state: RunnerFile = serde_json::from_slice(&live_state).unwrap();
        let state = serde_json::json!({
            "pid": state.pid,
            "httpPort": state.http_port,
            "startTime": state.start_time,
            "startedWithCliVersion": state.started_with_cli_version,
            "startedWithApiUrl": "http://127.0.0.1:0",
            "startedWithCliApiTokenHash": fingerprint("local-test")
        });
        std::fs::write(dir.join("runner.state.json"), state.to_string()).unwrap();
        std::fs::write(dir.join("settings.json"), r#"{"cliApiToken":"local-test"}"#).unwrap();
        runner.home = dir;

        tauri::async_runtime::block_on(async {
            let hub = Hub::new().unwrap();
            let (local, remote) =
                futures_util::future::join(runner.snapshot(), hub.sessions(&runner, &[])).await;
            assert_eq!(local.status, "running", "{:?}", local.detail);
            #[cfg(target_os = "macos")]
            {
                assert!(local.memory.process.is_some());
                if !local.sessions.is_empty() {
                    assert!(local
                        .sessions
                        .iter()
                        .any(|session| session.memory.and_then(|memory| memory.reading).is_some()));
                }
                assert!(local.memory.total.is_some());
                assert!(local
                    .sessions
                    .iter()
                    .all(|session| session.memory.is_some()));
            }
            assert!(matches!(remote, Err(ref reason) if reason.contains("连接 Hub")));
        });
    }
}
