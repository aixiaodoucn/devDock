//! SQLPad 3.x 独立会话，默认逐次审批，可由主窗口为当前只读连接临时授权。
mod credentials;
pub(crate) mod history;
mod query;
use crate::{config::Result, ensure_backend_window};
pub(crate) use query::valid_query_args;
use reqwest::{header, redirect::Policy, Client, Response, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tauri::{State, WebviewWindow};
use tokio::sync::Mutex;

const AUTH_REQUIRED: &str = "AUTH_REQUIRED: 请重新登录生产 SQLPad";
const REQUEST_REJECTED: &str = "SQLPad 拒绝请求，请检查登录信息和权限";
const INVALID_RESPONSE: &str = "SQLPad 响应格式不兼容";
const BODY_LIMIT: usize = 512 * 1024;

#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub(crate) struct Connection {
    #[serde(rename(deserialize = "_id"), alias = "id")]
    id: String,
    name: String,
    driver: String,
}

// 授权与编译共用驱动白名单，不能将无法生成只读 SQL 的连接交给 MCP。
fn driver_quote(driver: &str) -> Option<char> {
    match driver {
        "mysql" | "mysql2" => Some('`'),
        "postgres" | "postgresql" => Some('"'),
        _ => None,
    }
}

#[derive(Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    connected: bool,
    base_url: String,
    username: Option<String>,
    connections: Vec<Connection>,
    selected_id: Option<String>,
    allowed_ids: Vec<String>,
    auto_approve: bool,
    remembered: bool,
    password_remembered: bool,
    warning: Option<String>,
}

#[derive(Clone)]
struct Session {
    generation: uuid::Uuid,
    client: Client,
    jar: Arc<credentials::Jar>,
    saved: Option<String>,
    pub(super) password: Option<String>,
    pending_connections: Vec<Connection>,
    pending_default: Option<String>,
    root: Url,
    status: Status,
}

#[derive(Default)]
pub(crate) struct Runtime {
    session: Mutex<Option<Session>>,
    restore_attempted: AtomicBool,
    credential_empty: AtomicBool,
}

impl Runtime {
    pub(crate) async fn connected_snapshot(&self) -> Option<bool> {
        let slot = self.session.try_lock().ok()?;
        let mut session = slot.clone();
        let loaded = self.restore_attempted.load(Ordering::Relaxed);
        drop(slot);
        if session.is_none() && !loaded {
            if let Some(value) = credentials::load().await.ok()? {
                session = match credentials::Jar::restore(&value) {
                    Ok(session) => Some(session),
                    Err(error) if error == AUTH_REQUIRED => return Some(false),
                    Err(_) => return None,
                };
            }
        }
        let Some(mut session) = session else {
            return Some(false);
        };
        // 在副本上刷新，避免托盘查询改动授权库或持久化会话。
        match session.refresh().await {
            Ok(()) => Some(session.status.connected),
            Err(error) if error == AUTH_REQUIRED => Some(false),
            Err(_) => None,
        }
    }

    pub(crate) async fn restore_ready(&self) -> Result<bool> {
        if self.ready().await {
            return Ok(true);
        }
        Ok(!self.status().await?.allowed_ids.is_empty())
    }

    async fn status(&self) -> Result<Status> {
        let mut slot = self.session.lock().await;
        if slot.is_none() && !self.restore_attempted.swap(true, Ordering::Relaxed) {
            match credentials::load().await {
                Ok(Some(value)) => match credentials::Jar::restore(&value) {
                    Ok(mut restored) => {
                        restored.saved = Some(value);
                        restored.status.remembered = true;
                        restored.status.password_remembered = restored.password.is_some();
                        *slot = Some(restored);
                    }
                    Err(_) => {
                        return Ok(Status {
                            warning: self.forget().await,
                            ..Default::default()
                        })
                    }
                },
                Ok(None) => self.credential_empty.store(true, Ordering::Relaxed),
                Err(_) => {
                    self.restore_attempted.store(false, Ordering::Relaxed);
                    return Ok(Status {
                        warning: Some(credentials::WARNING.into()),
                        ..Default::default()
                    });
                }
            }
        }
        let Some(session) = slot.as_mut() else {
            return Ok(Status::default());
        };
        match session.refresh_or_reauthenticate().await {
            Ok(()) => {
                if session.status.remembered {
                    self.persist(session).await;
                }
                Ok(session.status.clone())
            }
            Err(e) => {
                if e == AUTH_REQUIRED {
                    *slot = None;
                    return Ok(Status {
                        warning: self.forget().await,
                        ..Default::default()
                    });
                }
                Err(e)
            }
        }
    }

    // 仅在持有会话锁时更新标记；已知没有旧条目时不再访问本机凭据。
    async fn forget(&self) -> Option<String> {
        self.restore_attempted.store(true, Ordering::Relaxed);
        if self.credential_empty.load(Ordering::Relaxed) {
            return None;
        }
        if credentials::clear().await.is_err() {
            return Some(credentials::CLEAR_WARNING.into());
        }
        self.credential_empty.store(true, Ordering::Relaxed);
        None
    }

    async fn persist(&self, s: &mut Session) {
        let snapshot = s.jar.snapshot(
            &s.root,
            s.status.username.as_deref(),
            s.granted_connections(),
            s.status.selected_id.clone(),
            s.password.as_deref(),
        );
        if let Ok(value) = snapshot {
            if s.saved.as_ref() == Some(&value) {
                return;
            }
            self.credential_empty.store(false, Ordering::Relaxed);
            if credentials::save(value.clone()).await.is_ok() {
                s.saved = Some(value);
                s.status.remembered = true;
                s.status.password_remembered = s.password.is_some();
                return;
            }
        }
        s.saved = None;
        s.password = None;
        s.status.password_remembered = false;
        s.status.remembered = false;
        s.status.warning = self
            .forget()
            .await
            .or_else(|| Some(credentials::WARNING.into()));
    }
}

fn root_url(input: &str) -> Result<Url> {
    let url = Url::parse(input.trim()).map_err(|_| "请输入 SQLPad HTTPS 根地址")?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("请输入不含凭据、查询参数或页面路径的 SQLPad HTTPS 根地址".into());
    }
    Ok(url)
}

async fn json_response(mut response: Response) -> Result<Value> {
    let code = response.status();
    if code.as_u16() == 401
        || (code.is_redirection()
            && response
                .headers()
                .get(header::LOCATION)
                .and_then(|s| s.to_str().ok())
                .and_then(|s| response.url().join(s).ok())
                .is_some_and(|u| u.origin() == response.url().origin() && u.path() == "/signin"))
    {
        return Err(AUTH_REQUIRED.into());
    }
    if !code.is_success() {
        return Err(format!("SQLPad 请求失败（HTTP {}）", code.as_u16()));
    }
    if !response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|s| s.to_str().ok())
        .is_some_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
        })
    {
        return Err(INVALID_RESPONSE.into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "SQLPad 响应读取失败")? {
        if chunk.len() > BODY_LIMIT - bytes.len() {
            return Err("SQLPad 响应过大".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let json: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID_RESPONSE)?;
    if json
        .get("error")
        .is_some_and(|e| !e.is_null() && e != false && e != "")
    {
        return Err(REQUEST_REJECTED.into());
    }
    Ok(json)
}

impl Session {
    fn new(root: Url, jar: credentials::Jar) -> Result<Self> {
        let jar = Arc::new(jar);
        let client = Client::builder()
            .cookie_provider(jar.clone())
            .retry(reqwest::retry::never())
            .redirect(Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| "无法创建 SQLPad 会话")?;
        Ok(Self {
            generation: uuid::Uuid::new_v4(),
            status: Status {
                connected: true,
                base_url: root.to_string(),
                ..Default::default()
            },
            root,
            jar,
            client,
            saved: None,
            password: None,
            pending_connections: vec![],
            pending_default: None,
        })
    }

    // 每次授权变更都使已准备的查询及临时免审批失效。
    fn replace_grant(&mut self, allowed: Vec<String>, id: Option<String>) {
        self.status.allowed_ids = allowed;
        self.generation = uuid::Uuid::new_v4();
        self.status.selected_id = id;
        self.status.auto_approve = false;
    }

    fn switch_default(&mut self, id: String) -> Result<()> {
        if !self.status.allowed_ids.contains(&id) {
            return Err("目标库未获授权，请刷新连接列表".into());
        }
        if self.status.selected_id.as_ref() != Some(&id) {
            self.replace_grant(self.status.allowed_ids.clone(), Some(id));
        }
        Ok(())
    }

    fn configure(&mut self, ids: Vec<String>, default: Option<String>) -> Result<()> {
        let mut seen = HashSet::new();
        if ids.iter().any(|id| {
            !seen.insert(id)
                || !self
                    .status
                    .connections
                    .iter()
                    .any(|c| &c.id == id && driver_quote(&c.driver).is_some())
        }) || !default
            .as_ref()
            .map_or(ids.is_empty(), |id| ids.contains(id))
        {
            return Err("请选择可见的授权连接，并指定其中一个作为默认库".into());
        }
        self.replace_grant(ids, default);
        Ok(())
    }

    // 保存用户刚确认的目录快照：同一 ID 换名称或驱动后不能静默重新授权。
    fn configure_after_refresh(
        &mut self,
        previous: &[Connection],
        ids: Vec<String>,
        default: Option<String>,
    ) -> Result<()> {
        if ids.iter().any(|id| {
            let old = previous.iter().find(|c| &c.id == id);
            old.is_none() || old != self.status.connections.iter().find(|c| &c.id == id)
        }) {
            return Err("连接目录已变更，请刷新后重新确认授权".into());
        }
        self.configure(ids, default)
    }

    fn set_auto_approve(&mut self, id: &str, allowed_ids: &[String], enabled: bool) -> Result<()> {
        // 仅允许为桌面端刚核对的完整授权集合开启，过期的勾选不能扩大范围。
        if allowed_ids.is_empty()
            || allowed_ids != self.status.allowed_ids
            || self.status.selected_id.as_deref() != Some(id)
        {
            return Err("请选择当前账号可见的连接".into());
        }
        // 切换授权即作废已准备但尚未发送的请求，防止旧授权被重新使用。
        if self.status.auto_approve != enabled {
            self.generation = uuid::Uuid::new_v4();
            self.status.auto_approve = enabled;
        }
        Ok(())
    }

    fn granted_connections(&self) -> Vec<Connection> {
        self.status
            .allowed_ids
            .iter()
            .filter_map(|id| {
                self.status
                    .connections
                    .iter()
                    .find(|c| &c.id == id)
                    .cloned()
            })
            .collect()
    }

    async fn sign_in(&self, email: &str, password: &str) -> Result<()> {
        let body =
            serde_json::to_vec(&serde_json::json!({"email":email.trim(),"password":password}))
                .map_err(|_| INVALID_RESPONSE)?;
        let response = self
            .client
            .post(self.root.join("api/signin").map_err(|_| INVALID_RESPONSE)?)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| "无法连接 SQLPad")?;
        // SQLPad 不同版本使用 HTTP 错误或 200 + error 表示口令被拒绝。
        if matches!(response.status().as_u16(), 400 | 401 | 403) {
            return Err(AUTH_REQUIRED.into());
        }
        json_response(response).await.map(|_| ()).map_err(|error| {
            if error == REQUEST_REJECTED {
                AUTH_REQUIRED.into()
            } else {
                error
            }
        })
    }

    async fn refresh_or_reauthenticate(&mut self) -> Result<()> {
        match self.refresh().await {
            Err(error) if error == AUTH_REQUIRED => self.reauthenticate().await,
            result => result,
        }
    }

    // 调用方持有会话锁。先撤销审批，再用全新 CookieJar 登录；只重取目录，绝不重放查询。
    async fn reauthenticate(&mut self) -> Result<()> {
        if self.pending_connections.is_empty() {
            self.pending_connections = self.granted_connections();
            self.pending_default = self.status.selected_id.clone();
        }
        self.replace_grant(vec![], None);
        self.status.connections.clear();
        self.status.connected = false;
        let email = self.status.username.as_deref().ok_or(AUTH_REQUIRED)?;
        let password = self.password.as_deref().ok_or(AUTH_REQUIRED)?;
        let mut fresh = Session::new(self.root.clone(), Default::default())?;
        fresh.sign_in(email, password).await?;
        fresh.pending_connections = self.pending_connections.clone();
        fresh.pending_default = self.pending_default.clone();
        fresh.refresh().await?;
        fresh.status.username = self.status.username.clone();
        fresh.status.remembered = self.status.remembered;
        fresh.status.password_remembered = self.status.password_remembered;
        fresh.password = self.password.take();
        fresh.saved = self.saved.take();
        *self = fresh;
        Ok(())
    }

    async fn refresh(&mut self) -> Result<()> {
        let response = self
            .client
            .get(
                self.root
                    .join("api/connections/")
                    .map_err(|_| INVALID_RESPONSE)?,
            )
            .send()
            .await
            .map_err(|_| "无法连接 SQLPad")?;
        let mut data = json_response(response).await?;
        // 明确使用字段白名单。上游可能附带主机和连接参数，不转发、不持久化。
        let rows = data.get_mut("connections").ok_or(INVALID_RESPONSE)?.take();
        let connections: Vec<Connection> =
            serde_json::from_value(rows).map_err(|_| INVALID_RESPONSE)?;
        self.update_connections(connections)?;
        self.status.connected = true;
        Ok(())
    }

    fn update_connections(&mut self, mut connections: Vec<Connection>) -> Result<()> {
        let mut ids = HashSet::new();
        if connections
            .iter()
            .any(|c| c.id.is_empty() || c.name.is_empty() || !ids.insert(&c.id))
        {
            return Err(INVALID_RESPONSE.into());
        }
        connections.retain(|c| driver_quote(&c.driver).is_some());
        // 本机保存的连接只是候选；必须与当前会话刚获取的 ID、名称和驱动一致才恢复。
        let (candidates, default) = if !self.pending_connections.is_empty() {
            (
                std::mem::take(&mut self.pending_connections),
                self.pending_default.take(),
            )
        } else {
            (self.granted_connections(), self.status.selected_id.clone())
        };
        let allowed: Vec<_> = candidates
            .into_iter()
            .filter(|c| connections.contains(c))
            .map(|c| c.id)
            .collect();
        let default = default.filter(|id| allowed.contains(id));
        if allowed != self.status.allowed_ids || default != self.status.selected_id {
            self.replace_grant(allowed, default);
        }
        self.status.connections = connections;
        Ok(())
    }
}

#[tauri::command]
pub(crate) async fn sqlpad_login(
    window: WebviewWindow,
    runtime: State<'_, Runtime>,
    base_url: String,
    email: String,
    password: String,
    remember: bool,
    remember_password: Option<bool>,
) -> Result<Status> {
    ensure_backend_window(&window)?;
    if remember_password == Some(true) && !remember {
        return Err("记住密码需要同时记住登录".into());
    }
    let mut slot = runtime.session.lock().await;
    *slot = None;
    runtime.restore_attempted.store(true, Ordering::Relaxed);
    let root = root_url(&base_url)?;
    if email.trim().is_empty() || password.is_empty() {
        return Err("请输入 SQLPad 邮箱和密码".into());
    }
    let mut session = Session::new(root, credentials::Jar::default())?;
    session.sign_in(email.trim(), &password).await?;
    session.refresh().await?;
    session.status.username = Some(email.trim().to_owned());
    session.password = remember_password.unwrap_or(false).then_some(password);
    if remember {
        runtime.persist(&mut session).await;
    } else {
        session.status.warning = runtime.forget().await;
    }
    let status = session.status.clone();
    *slot = Some(session);
    Ok(status)
}

#[tauri::command]
pub(crate) async fn sqlpad_status(
    window: WebviewWindow,
    runtime: State<'_, Runtime>,
) -> Result<Status> {
    ensure_backend_window(&window)?;
    runtime.status().await
}

#[tauri::command]
pub(crate) async fn sqlpad_select_connection(
    window: WebviewWindow,
    runtime: State<'_, Runtime>,
    connection_id: String,
) -> Result<Status> {
    sqlpad_set_connections(
        window,
        runtime,
        vec![connection_id.clone()],
        Some(connection_id),
    )
    .await
}

#[tauri::command]
pub(crate) async fn sqlpad_set_connections(
    window: WebviewWindow,
    runtime: State<'_, Runtime>,
    allowed_ids: Vec<String>,
    default_id: Option<String>,
) -> Result<Status> {
    ensure_backend_window(&window)?;
    let mut slot = runtime.session.lock().await;
    let session = slot.as_mut().ok_or(AUTH_REQUIRED)?;
    let previous = session.status.connections.clone();
    if let Err(e) = session.refresh_or_reauthenticate().await {
        if e == AUTH_REQUIRED {
            *slot = None;
            if let Some(warning) = runtime.forget().await {
                return Err(warning);
            }
        }
        return Err(e);
    }
    let configured = session.configure_after_refresh(&previous, allowed_ids, default_id);
    // 即使调用方提交了过期选项，也不能留下刷新前的持久化授权。
    if session.status.remembered {
        runtime.persist(session).await;
    }
    configured?;
    Ok(session.status.clone())
}

#[tauri::command]
pub(crate) async fn sqlpad_set_default_connection(
    window: WebviewWindow,
    runtime: State<'_, Runtime>,
    connection_id: String,
) -> Result<Status> {
    ensure_backend_window(&window)?;
    let mut slot = runtime.session.lock().await;
    let session = slot.as_mut().ok_or(AUTH_REQUIRED)?;
    session.switch_default(connection_id)?;
    if session.status.remembered {
        runtime.persist(session).await;
    }
    Ok(session.status.clone())
}

#[tauri::command]
pub(crate) async fn sqlpad_set_auto_approve(
    window: WebviewWindow,
    runtime: State<'_, Runtime>,
    connection_id: String,
    allowed_ids: Vec<String>,
    enabled: bool,
) -> Result<Status> {
    ensure_backend_window(&window)?;
    let mut slot = runtime.session.lock().await;
    let session = slot.as_mut().ok_or(AUTH_REQUIRED)?;
    session.set_auto_approve(&connection_id, &allowed_ids, enabled)?;
    Ok(session.status.clone())
}

#[tauri::command]
pub(crate) async fn sqlpad_logout(
    window: WebviewWindow,
    runtime: State<'_, Runtime>,
) -> Result<Status> {
    ensure_backend_window(&window)?;
    // 本地退出，释放整个 CookieJar，不影响用户的浏览器会话。
    let mut slot = runtime.session.lock().await;
    *slot = None;
    Ok(Status {
        warning: runtime.forget().await,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restore_ready_reuses_selected_connection_and_handles_empty_session() {
        tauri::async_runtime::block_on(async {
            let runtime = Runtime::default();
            runtime.restore_attempted.store(true, Ordering::Relaxed);
            assert!(!runtime.restore_ready().await.unwrap());

            let mut session = Session::new(
                Url::parse("https://example.invalid/").unwrap(),
                Default::default(),
            )
            .unwrap();
            session.replace_grant(vec!["selected".into()], Some("selected".into()));
            *runtime.session.lock().await = Some(session);
            assert!(runtime.restore_ready().await.unwrap());
        });
    }

    #[test]
    fn save_rejects_changed_descriptors_for_new_and_existing_grants() {
        let mut s = Session::new(
            root_url("https://fixture.invalid").unwrap(),
            Default::default(),
        )
        .unwrap();
        let previous: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|id| Connection {
                id: id.into(),
                name: id.into(),
                driver: "mysql".into(),
            })
            .collect();
        s.update_connections(previous.clone()).unwrap();
        s.configure(vec!["a".into()], Some("a".into())).unwrap();
        s.set_auto_approve("a", &["a".into()], true).unwrap();
        let mut changed = previous.clone();
        changed[0].name = "replacement".into();
        changed[1].driver = "postgres".into();
        s.update_connections(changed).unwrap();
        for id in ["a", "b"] {
            assert!(s
                .configure_after_refresh(&previous, vec![id.into()], Some(id.into()))
                .is_err());
            assert!(s.status.allowed_ids.is_empty());
            assert!(!s.status.auto_approve);
        }
    }

    #[test]
    fn unsupported_driver_cannot_be_granted_or_restored() {
        let mut s = Session::new(
            root_url("https://fixture.invalid").unwrap(),
            Default::default(),
        )
        .unwrap();
        let unsupported = Connection {
            id: "id".into(),
            name: "db".into(),
            driver: "other".into(),
        };
        s.pending_connections = vec![unsupported.clone()];
        s.pending_default = Some(unsupported.id.clone());
        s.update_connections(vec![unsupported]).unwrap();
        assert!(s.status.connections.is_empty());
        assert!(s.status.allowed_ids.is_empty());
        assert!(s.status.selected_id.is_none());
        assert!(s.configure(vec!["id".into()], Some("id".into())).is_err());
    }

    #[test]
    fn accepts_only_https_origins() {
        assert!(root_url("https://example.invalid:1443").is_ok());
        for s in [
            "http://example.invalid",
            "https://name:secret@example.invalid/",
            "https://example.invalid/queries/new",
            "https://example.invalid/?q=1",
        ] {
            assert!(root_url(s).is_err());
        }
    }
    #[test]
    fn local_connection_list_rejects_expiry_without_following_redirect() {
        use std::io::{BufRead, BufReader, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let root = Url::parse(&format!("http://{}/", server.local_addr().unwrap())).unwrap();
        let worker = std::thread::spawn(move || {
            let data = r#"{"connections":[{"_id":"test","driver":"postgres","name":"Example"}]}"#;
            let success = format!("200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len());
            for response in [
                &success[..],
                &success,
                &success,
                "302 Found\r\nLocation: /signin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ] {
                let (mut stream, _) = server.accept().unwrap();
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                input.read_line(&mut first).unwrap();
                assert_eq!(first.trim_end(), "GET /api/connections/ HTTP/1.1");
                for line in input.lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                write!(stream, "HTTP/1.1 {response}").unwrap();
            }
        });
        tauri::async_runtime::block_on(async {
            let mut session = Session {
                jar: Default::default(),
                saved: None,
                password: None,
                pending_connections: vec![],
                pending_default: None,
                generation: uuid::Uuid::new_v4(),
                client: Client::builder()
                    .no_proxy()
                    .redirect(Policy::none())
                    .build()
                    .unwrap(),
                root,
                status: Status {
                    connected: true,
                    ..Default::default()
                },
            };
            session.refresh().await.unwrap();
            assert_eq!(session.status.connections[0].id, "test");
            assert!(session.status.selected_id.is_none());
            session.pending_connections = session.status.connections.clone();
            session.pending_default = Some("test".into());
            let runtime = Runtime::default();
            *runtime.session.lock().await = Some(session);
            assert_eq!(runtime.connected_snapshot().await, Some(true));
            assert!(runtime
                .session
                .lock()
                .await
                .as_ref()
                .unwrap()
                .status
                .allowed_ids
                .is_empty());
            assert!(runtime.restore_ready().await.unwrap());
            assert_eq!(runtime.connected_snapshot().await, Some(false));
            assert!(runtime.session.lock().await.is_some());
        });
        worker.join().unwrap();
    }
    const CATALOG: &str = r#"{"connections":[{"_id":"db","name":"orders","driver":"mysql"}]}"#;

    fn mock_api(
        steps: Vec<(&'static str, &'static str, &'static str)>,
    ) -> (Url, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let root = Url::parse(&format!("http://{}/", server.local_addr().unwrap())).unwrap();
        let worker = std::thread::spawn(move || {
            for (expected, status, body) in steps {
                let (mut stream, _) = server.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), format!("{expected} HTTP/1.1"));
                let mut size = 0;
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        size = value.trim().parse().unwrap();
                    }
                }
                let mut payload = vec![0; size];
                reader.read_exact(&mut payload).unwrap();
                if expected == "POST /api/signin" {
                    assert_eq!(
                        serde_json::from_slice::<Value>(&payload).unwrap(),
                        serde_json::json!({"email":"user", "password":"test-password"})
                    );
                }
                write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (root, worker)
    }

    #[test]
    fn restart_with_password_reauthenticates_and_revalidates_pending_grants() {
        const CHANGED: &str =
            r#"{"connections":[{"_id":"db","name":"replacement","driver":"mysql"}]}"#;
        let (root, worker) = mock_api(vec![
            ("GET /api/connections/", "401 Unauthorized", ""),
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CHANGED),
        ]);
        tauri::async_runtime::block_on(async {
            let allowed: Connection = serde_json::from_value(
                serde_json::from_str::<Value>(CATALOG).unwrap()["connections"][0].clone(),
            )
            .unwrap();
            let saved = credentials::Jar::default()
                .snapshot(
                    &root_url("https://fixture.invalid").unwrap(),
                    Some("user"),
                    vec![allowed],
                    Some("db".into()),
                    Some("test-password"),
                )
                .unwrap();
            let mut session = credentials::Jar::restore(&saved).unwrap();
            // 仅测试用本地 HTTP 服务替换已验证的 HTTPS 地址。
            session.root = root;
            let runtime = Runtime::default();
            *runtime.session.lock().await = Some(session);
            let status = runtime.status().await.unwrap();
            assert!(status.connected);
            assert!(status.allowed_ids.is_empty());
            assert!(status.selected_id.is_none() && !status.auto_approve);
        });
        worker.join().unwrap();
    }

    #[test]
    fn rejected_saved_password_is_discarded_without_another_attempt() {
        for (status, body) in [
            ("403 Forbidden", ""),
            ("200 OK", r#"{"error":"bad credentials"}"#),
        ] {
            let (root, worker) = mock_api(vec![
                ("GET /api/connections/", "401 Unauthorized", ""),
                ("POST /api/signin", status, body),
            ]);
            tauri::async_runtime::block_on(async {
                let mut session = Session::new(root, Default::default()).unwrap();
                session.status.username = Some("user".into());
                session.password = Some("test-password".into());
                let runtime = Runtime::default();
                runtime.credential_empty.store(true, Ordering::Relaxed);
                *runtime.session.lock().await = Some(session);
                assert!(!runtime.status().await.unwrap().connected);
                assert!(!runtime.status().await.unwrap().connected);
                assert!(runtime.session.lock().await.is_none());
            });
            worker.join().unwrap();
        }
    }

    #[test]
    fn concurrent_expired_queries_reauthenticate_once_and_never_replay_sql() {
        let (root, worker) = mock_api(vec![
            ("POST /api/query-result", "401 Unauthorized", ""),
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CATALOG),
        ]);
        tauri::async_runtime::block_on(async {
            let mut session = Session::new(root, Default::default()).unwrap();
            session.status.username = Some("user".into());
            session.password = Some("test-password".into());
            session
                .update_connections(
                    serde_json::from_value(
                        serde_json::from_str::<Value>(CATALOG).unwrap()["connections"].clone(),
                    )
                    .unwrap(),
                )
                .unwrap();
            session
                .configure(vec!["db".into()], Some("db".into()))
                .unwrap();
            session
                .set_auto_approve("db", &["db".into()], true)
                .unwrap();
            let runtime = Runtime::default();
            *runtime.session.lock().await = Some(session);
            let args = serde_json::json!({"table":"demo","columns":["name"]});
            let tool = "prod_db_query_readonly";
            let first = runtime.prepare(tool, &args).await.unwrap();
            let second = runtime.prepare(tool, &args).await.unwrap();
            let (a, b) =
                futures_util::future::join(runtime.execute(first), runtime.execute(second)).await;
            assert_eq!(a.unwrap_err(), "DB_STALE");
            assert_eq!(b.unwrap_err(), "DB_STALE");
            let slot = runtime.session.lock().await;
            let status = &slot.as_ref().unwrap().status;
            assert_eq!(status.selected_id.as_deref(), Some("db"));
            assert!(!status.auto_approve);
        });
        worker.join().unwrap();
    }
    #[test]
    fn exposes_only_connection_display_fields() {
        let c:Connection=serde_json::from_value(serde_json::json!({"_id":"demo","name":"example","driver":"mysql","password":"fixture","host":"example.invalid"})).unwrap();
        assert_eq!(
            serde_json::to_value(c).unwrap(),
            serde_json::json!({"id":"demo","name":"example","driver":"mysql"})
        );
    }
}
