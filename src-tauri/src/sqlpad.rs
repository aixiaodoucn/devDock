//! SQLPad 3.x 独立会话，仅允许查询桌面端已授权的只读连接。
pub(crate) mod backup;
mod credentials;
pub(crate) mod history;
mod query;
use crate::{config::Result, ensure_backend_window};
use credentials::{Entry, PasswordSnapshot};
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
    remembered: bool,
    password_remembered: bool,
    warning: Option<String>,
    #[serde(skip)]
    disconnected_unknown: bool,
}

struct Session {
    generation: uuid::Uuid,
    client: Client,
    #[cfg(test)]
    jar: Arc<credentials::Jar>,
    // 仅显式记住时保留；探测和状态都不会携带密码。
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
    disconnected: Mutex<Status>,
    credentials: credentials::Storage,
}

impl Runtime {
    pub(crate) async fn refresh_connection(&self) -> Option<bool> {
        let mut slot = self.session.lock().await;
        match self.status_locked(&mut slot, true).await {
            Ok(status) if !status.disconnected_unknown => Some(status.connected),
            Err(error) if status_rejected(&error) => Some(false),
            _ => None,
        }
    }

    pub(crate) async fn restore_ready(&self) -> Result<bool> {
        if self.ready().await {
            return Ok(true);
        }
        Ok(!self.status().await?.allowed_ids.is_empty())
    }

    // 仅实际状态、启动或查询进入这里；会话锁保证冷启动最多尝试一次。
    async fn restore_if_needed(
        &self,
        slot: &mut Option<Session>,
        allow_legacy: bool,
    ) -> Result<Option<Status>> {
        if slot.is_some() || self.restore_attempted.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let saved = self.credentials.load(Entry::Password).await;
        // 自动入口跳过旧 Cookie，保留主动进入设置时的兼容恢复机会。
        if !allow_legacy && matches!(&saved, Ok(None)) {
            return Ok(None);
        }
        self.restore_attempted.store(true, Ordering::Relaxed);
        let mut disconnected_unknown = false;
        let warning = match saved {
            Ok(Some(value)) => {
                let restored = match PasswordSnapshot::decode(&value) {
                    Ok((saved, root)) => self.restore_password(slot, saved, root).await,
                    Err(error) => Status {
                        warning: self.forget().await.or(Some(error)),
                        ..Default::default()
                    },
                };
                if slot.is_none() {
                    *self.disconnected.lock().await = restored.clone();
                }
                return Ok(Some(restored));
            }
            // 只有确实没有密码快照才兼容旧 Cookie，避免误恢复另一个账号。
            Ok(None) => match self.credentials.load(Entry::LegacyCookie).await {
                Ok(Some(value)) => match credentials::Jar::restore(&value) {
                    Ok(session) => {
                        *slot = Some(session);
                        return self.refresh_status(slot, false).await.map(Some);
                    }
                    Err(_) => self.clear_entry(Entry::LegacyCookie).await,
                },
                Ok(None) => None, // 兼容层会跳过历史系统凭据标记。
                Err(error) => {
                    disconnected_unknown = true;
                    Some(error)
                }
            },
            Err(error) => {
                disconnected_unknown = true;
                Some(error)
            }
        };
        let status = Status {
            warning,
            disconnected_unknown,
            ..Default::default()
        };
        *self.disconnected.lock().await = status.clone();
        Ok(Some(status))
    }

    async fn restore_password(
        &self,
        slot: &mut Option<Session>,
        saved: PasswordSnapshot,
        root: Url,
    ) -> Status {
        let allowed_count = saved.allowed.len();
        let default_id = saved.default_id;
        let result = async {
            let mut session = Session::new(root, Default::default())?;
            session.pending_connections = saved.allowed;
            session.pending_default = default_id.clone();
            session
                .authenticate(saved.email, saved.password, true)
                .await?;
            Ok::<_, String>(session)
        }
        .await;
        match result {
            Ok(mut session) => {
                session.status.password_remembered = true;
                // 已撤销或变更的授权不能在下次重启时从快照重新出现。
                if allowed_count != session.status.allowed_ids.len()
                    || default_id != session.status.selected_id
                {
                    self.persist_password(&mut session).await;
                }
                slot.insert(session).status.clone()
            }
            Err(error) if error == AUTH_REQUIRED => Status {
                warning: self
                    .forget()
                    .await
                    .or(Some(credentials::RESTORE_WARNING.into())),
                ..Default::default()
            },
            Err(error) => Status {
                disconnected_unknown: !status_rejected(&error),
                password_remembered: true,
                warning: Some(credentials::RESTORE_WARNING.into()),
                ..Default::default()
            },
        }
    }

    async fn status(&self) -> Result<Status> {
        let mut slot = self.session.lock().await;
        let mut status = self.status_locked(&mut slot, false).await?;
        if !status.connected {
            match backup::read_profile(self).await {
                Ok(Some(profile)) => {
                    status.base_url = profile.base_url;
                    status.username = Some(profile.username);
                }
                Err(error) => {
                    status.warning.get_or_insert(error);
                }
                Ok(None) => (),
            }
        }
        Ok(status)
    }

    async fn status_locked(&self, slot: &mut Option<Session>, automatic: bool) -> Result<Status> {
        if let Some(status) = self.restore_if_needed(slot, !automatic).await? {
            return Ok(status);
        }
        self.refresh_status(slot, automatic).await
    }

    async fn refresh_status(&self, slot: &mut Option<Session>, automatic: bool) -> Result<Status> {
        let Some(session) = slot.as_mut() else {
            return Ok(self.disconnected.lock().await.clone());
        };
        let generation = session.generation;
        match session.refresh().await {
            Ok(()) => {
                if generation != session.generation {
                    self.persist_password(session).await;
                }
                Ok(session.status.clone())
            }
            // 保存失败的内存密码仍可由原有的主动入口使用。
            Err(e)
                if e == AUTH_REQUIRED
                    && automatic
                    && session.password.is_some()
                    && !session.status.password_remembered =>
            {
                Err(e)
            }
            Err(e) if e == AUTH_REQUIRED => match self.recover_expired(slot).await {
                Ok(session) => Ok(session.status.clone()),
                Err(_) => Ok(self.disconnected.lock().await.clone()),
            },
            Err(e) => Err(e),
        }
    }

    // 先移除过期会话使已准备的查询失效。一次失败后不保留可继续尝试重登的内存密码。
    async fn recover_expired<'a>(
        &self,
        slot: &'a mut Option<Session>,
    ) -> std::result::Result<&'a mut Session, Option<String>> {
        let Some(expired) = slot.take() else {
            return Err(None);
        };
        self.restore_attempted.store(true, Ordering::Relaxed);
        let mut disconnected = Status::default();
        let clear_warning = if expired.password.is_none() {
            self.clear_entry(Entry::LegacyCookie).await
        } else {
            let allowed_ids = expired.status.allowed_ids.clone();
            let selected_id = expired.status.selected_id.clone();
            let password_remembered = expired.status.password_remembered;
            match expired.reauthenticate().await {
                Ok(mut fresh) => {
                    if allowed_ids != fresh.status.allowed_ids
                        || selected_id != fresh.status.selected_id
                    {
                        self.persist_password(&mut fresh).await;
                    }
                    return Ok(slot.insert(fresh));
                }
                Err(e) if e == AUTH_REQUIRED => self.forget().await,
                // 临时故障不删除已保存凭据；本次运行仍不会重复尝试冷启动。
                Err(error) => {
                    disconnected.disconnected_unknown = !status_rejected(&error);
                    disconnected.password_remembered = password_remembered;
                    disconnected.warning = Some(credentials::RESTORE_WARNING.into());
                    None
                }
            }
        };
        disconnected.warning = clear_warning.clone().or(disconnected.warning);
        *self.disconnected.lock().await = disconnected;
        Err(clear_warning)
    }

    async fn login(
        &self,
        root: Result<Url>,
        email: &str,
        password: String,
        remember: bool,
    ) -> Result<Status> {
        let mut slot = self.session.lock().await;
        *slot = None;
        // 显式登录替换旧账号。即使新登录失败，也不能在下次启动使用旧凭据。
        let warning = self.forget().await;
        *self.disconnected.lock().await = Status {
            warning: warning.clone(),
            ..Default::default()
        };
        let result = async {
            let root = root?;
            let email = email.trim();
            if email.is_empty() || password.is_empty() {
                return Err("请输入 SQLPad 邮箱和密码".into());
            }
            let mut session = Session::new(root, credentials::Jar::default())?;
            // 提示不可读时仍允许手动登录，但绝不恢复任何候选授权。
            let profile = backup::read_profile(self).await.unwrap_or(None);
            let imported = profile.is_some();
            if let Some(profile) = profile {
                profile.stage(&mut session, email)?;
            }
            session
                .authenticate(email.to_owned(), password, remember)
                .await?;
            // 成功后消费一次候选，避免撤销的连接在下一次登录时重新出现。
            if imported {
                self.credentials.clear(Entry::Profile).await?;
            }
            Ok::<_, String>(session)
        }
        .await;
        let mut session = result.map_err(|error| match &warning {
            Some(warning) => format!("{error}；{warning}"),
            None => error,
        })?;
        session.status.warning = warning;
        self.persist_password(&mut session).await;
        Ok(slot.insert(session).status.clone())
    }

    async fn logout(&self) -> Status {
        // 本地退出，释放密码和 CookieJar，不影响用户的浏览器会话。
        let mut slot = self.session.lock().await;
        *slot = None;
        let status = Status {
            warning: self.forget().await,
            ..Default::default()
        };
        *self.disconnected.lock().await = status.clone();
        status
    }

    async fn clear_entry(&self, entry: Entry) -> Option<String> {
        self.credentials.clear(entry).await.err()
    }

    // 在会话锁内同时清除旧会话和新密码；一个文件失败不阻止另一个文件清理。
    async fn forget(&self) -> Option<String> {
        self.restore_attempted.store(true, Ordering::Relaxed);
        let password = self.clear_entry(Entry::Password).await;
        let cookie = self.clear_entry(Entry::LegacyCookie).await;
        password.or(cookie)
    }

    async fn persist_password(&self, session: &mut Session) {
        let (Some(email), Some(password)) = (&session.status.username, &session.password) else {
            return;
        };
        let snapshot = PasswordSnapshot {
            root: session.root.to_string(),
            email: email.clone(),
            password: password.clone(),
            allowed: session.granted_connections(),
            default_id: session.status.selected_id.clone(),
        };
        match self.credentials.save_password(snapshot).await {
            Ok(()) => session.status.password_remembered = true,
            Err(error) => {
                session.status.password_remembered = false;
                // 写失败也不能留下包含旧授权的快照。保留内存密码以便本次运行重登。
                let clear = self.clear_entry(Entry::Password).await;
                session.status.warning = Some(match clear.or(session.status.warning.take()) {
                    Some(warning) => format!("{error}；{warning}"),
                    None => error,
                });
            }
        }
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

fn status_rejected(error: &str) -> bool {
    matches!(
        error,
        AUTH_REQUIRED | REQUEST_REJECTED | "SQLPad 请求失败（HTTP 403）"
    )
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

    // 每次授权变更都使已准备的查询失效。
    fn replace_grant(&mut self, allowed: Vec<String>, id: Option<String>) {
        self.status.allowed_ids = allowed;
        self.generation = uuid::Uuid::new_v4();
        self.status.selected_id = id;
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

    async fn authenticate(
        &mut self,
        email: String,
        password: String,
        remember: bool,
    ) -> Result<()> {
        self.sign_in(&email, &password).await?;
        // 新会话必须重新读取目录，确认登录及授权；不重放原请求。
        self.refresh().await?;
        self.status.username = Some(email);
        self.password = remember.then_some(password);
        Ok(())
    }

    async fn reauthenticate(mut self) -> Result<Self> {
        let email = self.status.username.take().ok_or(AUTH_REQUIRED)?;
        let password = self.password.take().ok_or(AUTH_REQUIRED)?;
        // 新会话使用独立 CookieJar 与 generation。
        let mut fresh = Self::new(self.root.clone(), Default::default())?;
        fresh.pending_connections = self.granted_connections();
        fresh.pending_default = self.status.selected_id.take();
        fresh.authenticate(email, password, true).await?;
        fresh.status.password_remembered = self.status.password_remembered;
        fresh.status.warning = self.status.warning;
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
        .login(root_url(&base_url), &email, password, remember)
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
    let generation = session.generation;
    match session.refresh().await {
        Ok(()) => {
            let result = session.configure_after_refresh(&previous, allowed_ids, default_id);
            // 即使新设置未获确认，也要保存本次刷新发现的授权收缩。
            if generation != session.generation {
                runtime.persist_password(session).await;
            }
            result?;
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
    let generation = session.generation;
    session.switch_default(connection_id)?;
    if generation != session.generation {
        runtime.persist_password(session).await;
    }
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
        let mut changed = previous.clone();
        changed[0].name = "replacement".into();
        changed[1].driver = "postgres".into();
        s.update_connections(changed).unwrap();
        for id in ["a", "b"] {
            assert!(s
                .configure_after_refresh(&previous, vec![id.into()], Some(id.into()))
                .is_err());
            assert!(s.status.allowed_ids.is_empty());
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
            assert_eq!(runtime.refresh_connection().await, Some(true));
            assert!(runtime.ready().await);
            assert_eq!(runtime.refresh_connection().await, Some(true));
            assert_eq!(runtime.refresh_connection().await, Some(false));
            assert!(runtime.session.lock().await.is_none());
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
    fn automatic_refresh_skips_legacy_cookie_and_respects_logout() {
        tauri::async_runtime::block_on(async {
            let runtime = Runtime::default();
            runtime.credentials.fixture.write().unwrap().cookie = Some("legacy fixture".into());
            let busy = runtime.session.lock().await;
            let refresh = runtime.refresh_connection();
            futures_util::pin_mut!(refresh);
            assert!(futures_util::poll!(refresh.as_mut()).is_pending());
            drop(busy);
            assert_eq!(refresh.await, Some(false));
            assert!(!runtime.restore_attempted.load(Ordering::Relaxed));
            assert!(runtime.credentials.fixture.read().unwrap().cookie.is_some());
            runtime.status().await.unwrap();
            assert!(runtime.restore_attempted.load(Ordering::Relaxed));
            assert!(runtime.credentials.fixture.read().unwrap().cookie.is_none());

            runtime.logout().await;
            runtime
                .credentials
                .fixture
                .write()
                .unwrap()
                .fail_load_password = true;
            assert_eq!(runtime.refresh_connection().await, Some(false));
        });
    }

    #[test]
    fn automatic_refresh_only_recovers_expired_sessions_with_remembered_passwords() {
        for remember in [false, true] {
            let mut steps = vec![
                ("GET /api/connections/", "200 OK", CATALOG),
                ("GET /api/connections/", "401 Unauthorized", ""),
            ];
            if remember {
                steps.extend([
                    ("POST /api/signin", "200 OK", "{}"),
                    ("GET /api/connections/", "200 OK", CATALOG),
                ]);
            }
            let (root, worker) = mock_api(steps);
            tauri::async_runtime::block_on(async {
                let runtime = mock_expiring_runtime(root, remember);
                let args = serde_json::json!({"table":"demo","columns":["name"]});
                let prepared = runtime
                    .prepare("prod_db_query_readonly", &args)
                    .await
                    .unwrap();
                assert_eq!(runtime.refresh_connection().await, Some(true));
                assert_eq!(runtime.refresh_connection().await, Some(remember));
                let expected = if remember { "DB_STALE" } else { AUTH_REQUIRED };
                assert_eq!(runtime.execute(prepared).await.unwrap_err(), expected);
                if remember {
                    let slot = runtime.session.lock().await;
                    let status = &slot.as_ref().unwrap().status;
                    assert_eq!(status.allowed_ids, ["db"]);
                    assert_eq!(status.selected_id.as_deref(), Some("db"));
                }
                runtime.logout().await;
                assert_eq!(runtime.refresh_connection().await, Some(false));
            });
            worker.join().unwrap();
        }
    }

    #[test]
    fn automatic_refresh_reports_rejection_and_transient_recovery_failure_separately() {
        for (response, expected) in [("403 Forbidden", Some(false)), ("503 Unavailable", None)] {
            let (root, worker) = mock_api(vec![
                ("GET /api/connections/", "401 Unauthorized", ""),
                ("POST /api/signin", response, ""),
            ]);
            tauri::async_runtime::block_on(async {
                let runtime = mock_expiring_runtime(root, true);
                assert_eq!(runtime.refresh_connection().await, expected);
                assert_eq!(runtime.refresh_connection().await, expected);
                assert_eq!(
                    runtime
                        .credentials
                        .fixture
                        .read()
                        .unwrap()
                        .password
                        .is_some(),
                    expected.is_none()
                );
            });
            worker.join().unwrap();
        }
    }

    #[test]
    fn expired_status_discards_session_without_signing_in() {
        let (root, worker) = mock_api(vec![("GET /api/connections/", "401 Unauthorized", "")]);
        tauri::async_runtime::block_on(async {
            let mut session = Session::new(root, Default::default()).unwrap();
            session.status.username = Some("user".into());
            session.status.remembered = true;
            let runtime = Runtime::default();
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
    fn login_only_remembers_password_when_requested() {
        let (root, worker) = mock_api(vec![
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CATALOG),
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CATALOG),
        ]);
        tauri::async_runtime::block_on(async {
            let runtime = Runtime::default();
            runtime.credentials.fixture.write().unwrap().cookie = Some("legacy cookie".into());
            for remember in [true, false] {
                let status = runtime
                    .login(Ok(root.clone()), "user", "test-password".into(), remember)
                    .await
                    .unwrap();
                let json = serde_json::to_value(&status).unwrap();
                assert_eq!(json["passwordRemembered"], remember);
                assert!(!json.to_string().contains("test-password"));
                assert!(!status.remembered);
                let fixture = runtime.credentials.fixture.read().unwrap();
                assert!(fixture.cookie.is_none());
                assert_eq!(fixture.password.is_some(), remember);
                drop(fixture);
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
    fn login_save_failure_warns_and_keeps_opted_in_memory_reauthentication() {
        let (root, worker) = mock_api(vec![
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CATALOG),
            ("GET /api/connections/", "401 Unauthorized", ""),
            ("GET /api/connections/", "401 Unauthorized", ""),
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CATALOG),
        ]);
        tauri::async_runtime::block_on(async {
            let runtime = Runtime::default();
            runtime.credentials.fixture.write().unwrap().fail_save = true;
            let status = runtime
                .login(Ok(root), "user", "test-password".into(), true)
                .await
                .unwrap();
            assert!(!status.password_remembered);
            assert_eq!(status.warning.as_deref(), Some(credentials::SAVE_WARNING));
            assert!(runtime
                .credentials
                .fixture
                .read()
                .unwrap()
                .password
                .is_none());
            assert_eq!(runtime.refresh_connection().await, Some(false));
            let restored = runtime.status().await.unwrap();
            assert!(restored.connected && !restored.password_remembered);
            assert_eq!(restored.warning.as_deref(), Some(credentials::SAVE_WARNING));
        });
        worker.join().unwrap();
    }

    #[test]
    fn opt_out_even_on_failed_login_and_logout_clear_both_entries() {
        let (root, worker) = mock_api(vec![("POST /api/signin", "403 Forbidden", "")]);
        tauri::async_runtime::block_on(async {
            let runtime = Runtime::default();
            for logout in [false, true] {
                {
                    let mut fixture = runtime.credentials.fixture.write().unwrap();
                    fixture.cookie = Some("old cookie fixture".into());
                    fixture.password = Some("old password fixture".into());
                }
                if logout {
                    assert!(!runtime.logout().await.password_remembered);
                } else {
                    assert!(matches!(
                        runtime.login(Ok(root.clone()), "user", "test-password".into(), false).await,
                        Err(error) if error == AUTH_REQUIRED
                    ));
                }
                let fixture = runtime.credentials.fixture.read().unwrap();
                assert!(fixture.cookie.is_none() && fixture.password.is_none());
            }
        });
        worker.join().unwrap();
    }

    #[test]
    fn startup_password_load_failure_does_not_restore_legacy_identity_or_retry() {
        tauri::async_runtime::block_on(async {
            let runtime = Runtime::default();
            {
                let mut fixture = runtime.credentials.fixture.write().unwrap();
                fixture.cookie = Some("legacy fixture would be cleared if accessed".into());
                fixture.fail_load_password = true;
            }
            assert!(!runtime.restore_attempted.load(Ordering::Relaxed));
            assert_eq!(runtime.refresh_connection().await, None);
            assert!(runtime.list_allowed_connections().await.is_err());
            assert!(runtime.restore_attempted.load(Ordering::Relaxed));
            runtime
                .credentials
                .fixture
                .write()
                .unwrap()
                .fail_load_password = false;
            let status = runtime.status().await.unwrap();
            assert_eq!(status.warning.as_deref(), Some(credentials::LOAD_WARNING));
            assert!(!status.connected && !status.password_remembered);
            assert!(runtime.credentials.fixture.read().unwrap().cookie.is_some());
        });
    }

    #[test]
    fn restored_password_snapshot_uses_fresh_catalog_and_prunes_saved_grants() {
        let (root, worker) = mock_api(vec![
            ("POST /api/signin", "200 OK", "{}"),
            ("GET /api/connections/", "200 OK", CATALOG),
        ]);
        tauri::async_runtime::block_on(async {
            let runtime = Runtime::default();
            let saved = PasswordSnapshot {
                root: "https://fixture.invalid/".into(),
                email: "user".into(),
                password: "test-password".into(),
                allowed: vec![
                    Connection {
                        id: "db".into(),
                        name: "orders".into(),
                        driver: "mysql".into(),
                    },
                    Connection {
                        id: "removed".into(),
                        name: "legacy".into(),
                        driver: "mysql".into(),
                    },
                ],
                default_id: Some("db".into()),
            };
            runtime.credentials.save_password(saved).await.unwrap();
            let value = runtime
                .credentials
                .load(Entry::Password)
                .await
                .unwrap()
                .unwrap();
            let (saved, validated_root) = PasswordSnapshot::decode(&value).unwrap();
            assert_eq!(validated_root.as_str(), "https://fixture.invalid/");
            let status = {
                // 请求部分只连本测试的 loopback API；生产恢复始终使用上面的 HTTPS 校验结果。
                let mut slot = runtime.session.lock().await;
                runtime.restore_password(&mut slot, saved, root).await
            };
            assert!(status.connected && status.password_remembered && !status.remembered);
            assert_eq!(status.allowed_ids, ["db"]);
            assert_eq!(status.selected_id.as_deref(), Some("db"));
            let value = runtime
                .credentials
                .load(Entry::Password)
                .await
                .unwrap()
                .unwrap();
            let snapshot: PasswordSnapshot = serde_json::from_str(&value).unwrap();
            assert_eq!(snapshot.allowed.len(), 1);
            assert_eq!(snapshot.allowed[0].id, "db");
            assert_eq!(
                runtime.list_allowed_connections().await.unwrap(),
                serde_json::json!({"connections":[{"id":"db","name":"orders","isDefault":true}]})
            );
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
            let transient = steps[1].1.starts_with("500");
            let (root, worker) = mock_api(steps);
            tauri::async_runtime::block_on(async {
                let runtime = mock_expiring_runtime(root, true);
                for _ in 0..2 {
                    let status = runtime.status().await.unwrap();
                    assert!(!status.connected);
                    assert_eq!(status.password_remembered, transient);
                    assert!(status.allowed_ids.is_empty());
                    assert_eq!(status.warning.is_some(), transient);
                }
                assert!(runtime.session.lock().await.is_none());
                assert_eq!(
                    runtime
                        .credentials
                        .fixture
                        .read()
                        .unwrap()
                        .password
                        .is_some(),
                    transient
                );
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
        let runtime = Runtime {
            session: Mutex::new(Some(session)),
            restore_attempted: AtomicBool::new(true),
            ..Default::default()
        };
        if remember {
            runtime.credentials.fixture.write().unwrap().password = Some("saved fixture".into());
        }
        runtime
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
                        r#"{"queryResult":{"rows":[{"name":"restored connection"}]}}"#,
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
                    let result = runtime.execute(fresh).await.unwrap();
                    assert_eq!(
                        result["rows"],
                        serde_json::json!([{"name":"restored connection"}])
                    );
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
