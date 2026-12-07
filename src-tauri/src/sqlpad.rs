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

struct Session {
    generation: uuid::Uuid,
    client: Client,
    #[cfg(test)]
    jar: Arc<credentials::Jar>,
    // 仅显式勾选时保留；不会被序列化或复制到会话探测任务。
    password: Option<String>,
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
        let probe = slot.as_ref().map(|s| (s.client.clone(), s.root.clone()));
        let loaded = self.restore_attempted.load(Ordering::Relaxed);
        drop(slot);
        let (client, root) = match probe {
            Some(probe) => probe,
            None if !loaded => {
                let Some(value) = credentials::load().await.ok()? else {
                    return Some(false);
                };
                match credentials::Jar::restore(&value) {
                    Ok(session) => (session.client, session.root),
                    Err(error) if error == AUTH_REQUIRED => return Some(false),
                    Err(_) => return None,
                }
            }
            None => return Some(false),
        };
        // 托盘只探测连接，不读取密码、不更新授权，也不触发重登。
        match Session::fetch_connections(&client, &root)
            .await
            .and_then(|rows| Session::validate_connections(&rows))
        {
            Ok(()) => Some(true),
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
                    Ok(restored) => *slot = Some(restored),
                    Err(_) => {
                        return Ok(Status {
                            warning: self.forget().await,
                            ..Default::default()
                        })
                    }
                },
                // 无会话也可能是忽略了旧标记；显式退出时仍需清除本机文件。
                Ok(None) => (),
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
        match session.refresh().await {
            Ok(()) => Ok(session.status.clone()),
            Err(e) if e == AUTH_REQUIRED => match self.recover_expired(&mut slot).await {
                Ok(session) => Ok(session.status.clone()),
                Err(warning) => Ok(Status {
                    warning,
                    ..Default::default()
                }),
            },
            Err(e) => Err(e),
        }
    }

    // 持有会话锁：先移除过期会话使旧审批失效。无论如何只尝试一次；失败不留密码可供重试。
    async fn recover_expired<'a>(
        &self,
        slot: &'a mut Option<Session>,
    ) -> std::result::Result<&'a mut Session, Option<String>> {
        if let Some(expired) = slot.take() {
            if let Ok(fresh) = expired.reauthenticate().await {
                return Ok(slot.insert(fresh));
            }
        }
        Err(self.forget().await)
    }

    async fn login(
        &self,
        root: Url,
        email: &str,
        password: String,
        remember: bool,
    ) -> Result<Status> {
        let mut slot = self.session.lock().await;
        *slot = None;
        self.restore_attempted.store(true, Ordering::Relaxed);
        let email = email.trim();
        if email.is_empty() || password.is_empty() {
            return Err("请输入 SQLPad 邮箱和密码".into());
        }
        let mut session = Session::new(root, credentials::Jar::default())?;
        session.sign_in(email, &password).await?;
        session.password = remember.then_some(password);
        session.refresh().await?;
        session.status.username = Some(email.to_owned());
        session.status.password_remembered = session.password.is_some();
        session.status.warning = self.forget().await;
        Ok(slot.insert(session).status.clone())
    }

    async fn logout(&self) -> Status {
        // 本地退出，释放密码和 CookieJar，不影响用户的浏览器会话。
        let mut slot = self.session.lock().await;
        *slot = None;
        Status {
            warning: self.forget().await,
            ..Default::default()
        }
    }

    // 持有会话锁时清理本机文件；已成功清理后不用重复操作。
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
            #[cfg(test)]
            jar,
            client,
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

    async fn reauthenticate(mut self) -> Result<Self> {
        let email = self.status.username.take().ok_or(AUTH_REQUIRED)?;
        let password = self.password.take().ok_or(AUTH_REQUIRED)?;
        // 新会话使用独立 CookieJar 和审批绑定；只重取目录，不重放原请求。
        let mut fresh = Self::new(self.root.clone(), Default::default())?;
        fresh.sign_in(&email, &password).await?;
        fresh.pending_connections = self.granted_connections();
        fresh.pending_default = self.status.selected_id.take();
        fresh.refresh().await?;
        fresh.status.username = Some(email);
        fresh.status.password_remembered = true;
        fresh.password = Some(password);
        Ok(fresh)
    }

    async fn fetch_connections(client: &Client, root: &Url) -> Result<Vec<Connection>> {
        let response = client
            .get(
                root.join("api/connections/")
                    .map_err(|_| INVALID_RESPONSE)?,
            )
            .send()
            .await
            .map_err(|_| "无法连接 SQLPad")?;
        let mut data = json_response(response).await?;
        // 明确使用字段白名单。上游可能附带主机和连接参数，不转发、不持久化。
        let rows = data.get_mut("connections").ok_or(INVALID_RESPONSE)?.take();
        serde_json::from_value(rows).map_err(|_| INVALID_RESPONSE.into())
    }

    async fn refresh(&mut self) -> Result<()> {
        let connections = Self::fetch_connections(&self.client, &self.root).await?;
        self.update_connections(connections)?;
        self.status.connected = true;
        Ok(())
    }

    fn validate_connections(connections: &[Connection]) -> Result<()> {
        let mut ids = HashSet::new();
        if connections
            .iter()
            .any(|c| c.id.is_empty() || c.name.is_empty() || !ids.insert(&c.id))
        {
            return Err(INVALID_RESPONSE.into());
        }
        Ok(())
    }

    fn update_connections(&mut self, mut connections: Vec<Connection>) -> Result<()> {
        Self::validate_connections(&connections)?;
        connections.retain(|c| driver_quote(&c.driver).is_some());
        // 旧连接只是候选；必须与当前会话刚获取的 ID、名称和驱动一致才恢复。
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
) -> Result<Status> {
    ensure_backend_window(&window)?;
    runtime
        .login(root_url(&base_url)?, &email, password, remember)
        .await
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
    match session.refresh().await {
        Ok(()) => {
            session.configure_after_refresh(&previous, allowed_ids, default_id)?;
            Ok(session.status.clone())
        }
        Err(e) if e == AUTH_REQUIRED => match runtime.recover_expired(&mut slot).await {
            Ok(_) => Err("SQLPad 已重新登录，请刷新后重新确认授权".into()),
            Err(warning) => Err(warning.unwrap_or(e)),
        },
        Err(e) => Err(e),
    }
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
    Ok(runtime.logout().await)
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
    fn expired_status_discards_session_without_signing_in() {
        let (root, worker) = mock_api(vec![("GET /api/connections/", "401 Unauthorized", "")]);
        tauri::async_runtime::block_on(async {
            let mut session = Session::new(root, Default::default()).unwrap();
            session.status.username = Some("user".into());
            session.status.remembered = true;
            let runtime = Runtime::default();
            // 模拟会话文件已不存在，不访问开发环境的真实存储。
            runtime.credential_empty.store(true, Ordering::Relaxed);
            *runtime.session.lock().await = Some(session);
            let status = runtime.status().await.unwrap();
            assert!(!status.connected && !status.remembered);
            assert!(status.username.is_none() && status.allowed_ids.is_empty());
            assert!(runtime.session.lock().await.is_none());
            assert!(!runtime.status().await.unwrap().connected);
        });
        worker.join().unwrap();
    }

    #[test]
    fn login_only_remembers_password_in_memory_when_requested() {
        let (root, worker) = mock_api(vec![
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CATALOG),
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CATALOG),
        ]);
        tauri::async_runtime::block_on(async {
            let runtime = Runtime::default();
            runtime.credential_empty.store(true, Ordering::Relaxed);
            for remember in [true, false] {
                let status = runtime
                    .login(root.clone(), "user", "test-password".into(), remember)
                    .await
                    .unwrap();
                let json = serde_json::to_value(&status).unwrap();
                assert_eq!(json["passwordRemembered"], remember);
                assert!(!json.to_string().contains("test-password"));
                assert!(!status.remembered);
                assert_eq!(
                    runtime
                        .session
                        .lock()
                        .await
                        .as_ref()
                        .unwrap()
                        .password
                        .is_some(),
                    remember
                );
            }
            assert!(!runtime.logout().await.connected);
            assert!(runtime.session.lock().await.is_none());
        });
        worker.join().unwrap();
    }

    #[test]
    fn status_reauthenticates_after_expiry_and_revalidates_grants() {
        const CHANGED: &str =
            r#"{"connections":[{"_id":"db","name":"replacement","driver":"mysql"}]}"#;
        let (root, worker) = mock_api(vec![
            ("GET /api/connections/", "401 Unauthorized", ""),
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CATALOG),
            ("GET /api/connections/", "401 Unauthorized", ""),
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CHANGED),
        ]);
        tauri::async_runtime::block_on(async {
            let runtime = mock_expiring_runtime(root, true);
            let status = runtime.status().await.unwrap();
            assert!(status.connected && status.password_remembered && !status.remembered);
            assert_eq!(status.allowed_ids, ["db"]);
            assert!(!status.auto_approve);

            let status = runtime.status().await.unwrap();
            assert!(status.connected && status.password_remembered);
            assert!(status.allowed_ids.is_empty() && status.selected_id.is_none());
        });
        worker.join().unwrap();
    }

    #[test]
    fn failed_automatic_login_drops_session_without_repeated_attempts() {
        for response in [
            vec![("POST /api/signin", "403 Forbidden", "")],
            vec![("POST /api/signin", "500 Internal Server Error", "")],
            vec![
                ("POST /api/signin", "200 OK", "{}"),
                ("GET /api/connections/", "401 Unauthorized", ""),
            ],
        ] {
            let mut steps = vec![("GET /api/connections/", "401 Unauthorized", "")];
            steps.extend(response);
            let (root, worker) = mock_api(steps);
            tauri::async_runtime::block_on(async {
                let runtime = mock_expiring_runtime(root, true);
                for _ in 0..2 {
                    let status = runtime.status().await.unwrap();
                    assert!(!status.connected && !status.password_remembered);
                    assert!(status.allowed_ids.is_empty());
                }
                assert!(runtime.session.lock().await.is_none());
            });
            worker.join().unwrap();
        }
    }

    fn mock_expiring_runtime(root: Url, remember: bool) -> Runtime {
        let mut session = Session::new(root, Default::default()).unwrap();
        session.status.username = Some("user".into());
        session.password = remember.then(|| "test-password".into());
        session.status.password_remembered = remember;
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
        // 用内存标记替代真实本机文件。
        Runtime {
            session: Mutex::new(Some(session)),
            restore_attempted: AtomicBool::new(true),
            credential_empty: AtomicBool::new(true),
        }
    }

    #[test]
    fn concurrent_expired_queries_reauthenticate_only_with_opt_in_and_never_replay_sql() {
        for remember in [false, true] {
            let mut steps = vec![("POST /api/query-result", "401 Unauthorized", "")];
            if remember {
                steps.extend([
                    ("POST /api/signin", "200 OK", "{}"),
                    ("GET /api/connections/", "200 OK", CATALOG),
                    (
                        "POST /api/query-result",
                        "200 OK",
                        r#"{"queryResult":{"rows":[{"name":"newly approved"}]}}"#,
                    ),
                ]);
            }
            let (root, worker) = mock_api(steps);
            tauri::async_runtime::block_on(async {
                let runtime = mock_expiring_runtime(root, remember);
                let args = serde_json::json!({"table":"demo","columns":["name"]});
                let tool = "prod_db_query_readonly";
                let first = runtime.prepare(tool, &args).await.unwrap();
                let second = runtime.prepare(tool, &args).await.unwrap();
                let (a, b) =
                    futures_util::future::join(runtime.execute(first), runtime.execute(second))
                        .await;
                let expected = if remember { "DB_STALE" } else { AUTH_REQUIRED };
                assert_eq!(a.unwrap_err(), expected);
                assert_eq!(b.unwrap_err(), expected);
                if remember {
                    let fresh = runtime.prepare(tool, &args).await.unwrap();
                    assert!(!fresh.auto_approve);
                    runtime.execute(fresh).await.unwrap();
                } else {
                    assert!(runtime.session.lock().await.is_none());
                }
            });
            worker.join().unwrap();
        }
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
