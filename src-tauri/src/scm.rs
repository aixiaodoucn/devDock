//! SCM 项目读取与创建协议适配；Cookie 和登录凭据始终留在 Rust 内。

pub(crate) mod backup;
pub mod deployment;
mod log_runtime;
pub mod prodlog;
pub mod project_create;
pub use log_runtime::LogRuntime;

use reqwest::{
    cookie::{CookieStore, Jar},
    redirect::Policy,
    Client, Url,
};
use scraper::{ElementRef, Html, Selector};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tauri::{async_runtime::Mutex, AppHandle, Manager};

type Result<T> = std::result::Result<T, String>;
pub(crate) const SESSION_EXPIRED: &str = "SessionExpired: SCM 会话已过期，请重新登录";
pub(crate) const SESSION_RESTORED: &str =
    "SessionRestored: SCM 已重新登录，本次请求未重放；请刷新或重新准备，写入或部署请先核对结果";
const CREDENTIAL_WARNING: &str = "Credential: 无法读取本机 SCM 登录记录，请手动登录";
const PASSWORD_SAVE_WARNING: &str = "Credential: 无法将 SCM 密码保存到本机，本次运行仍可自动登录";
const PASSWORD_CLEAR_WARNING: &str =
    "Credential: 无法删除本机之前保存的 SCM 密码，下次启动仍可能尝试使用旧记录";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// 仅在对应的 SCM 页面通过远端验证后为 true。
    pub connected: bool,
    pub base_url: Option<String>,
    pub username: Option<String>,
    /// 是否从旧本机 Cookie 恢复；新登录不写入 Cookie。
    pub remembered: bool,
    pub password_remembered: bool,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScmProject {
    pub id: String,
    pub name: String,
    pub status: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScmModule {
    pub git_id: Option<String>,
    pub module_name: String,
    pub git_remote_url: Option<String>,
    pub branch: String,
}

// 此类型不能导出给前端，也不实现 Debug，避免意外泄露会话。
#[derive(Deserialize)]
struct RememberedSession {
    base_url: String,
    username: String,
    cookie: String,
}

// 密码记录和旧 Cookie 使用不同存储条目；两者均不实现 Debug。
#[derive(Deserialize, Serialize)]
struct RememberedPassword {
    base_url: String,
    username: String,
    password: String,
}

struct SessionPassword {
    value: String,
    persisted: bool,
}

trait CredentialStore: Send + Sync {
    fn load(&self) -> Result<Option<String>>;
    fn save(&self, value: &str) -> Result<()>;
    fn clear(&self) -> Result<()>;
}

#[derive(Clone, Copy)]
enum LoginPage {
    Projects,
    Prodlog,
}

impl LoginPage {
    fn path(self) -> &'static str {
        match self {
            Self::Projects => "/kpi/project/list",
            Self::Prodlog => "/kpi/prodlog/index",
        }
    }

    async fn verify(self, session: &Session) -> Result<()> {
        let html = session.get(self.path(), &[]).await?;
        match self {
            Self::Projects => parse_projects(&html).map(|_| ()),
            Self::Prodlog => log_runtime::parse_log_modules(&html).map(|_| ()),
        }
    }
}

struct LocalCredentialStore(&'static str);

impl LoginPage {
    fn legacy_key(self) -> &'static str {
        match self {
            Self::Projects => "scm",
            Self::Prodlog => "scm-prodlog",
        }
    }

    fn password_key(self) -> &'static str {
        match self {
            Self::Projects => "scm-password",
            Self::Prodlog => "scm-prodlog-password",
        }
    }
}

impl CredentialStore for LocalCredentialStore {
    fn load(&self) -> Result<Option<String>> {
        crate::local_credentials::load(self.0)
    }

    fn save(&self, value: &str) -> Result<()> {
        crate::local_credentials::save(self.0, value)
    }

    fn clear(&self) -> Result<()> {
        crate::local_credentials::clear(self.0)
    }
}

#[derive(Clone)]
struct Session {
    // 部署计划只允许对应登录会话运行，重新登录同一账号也必须重新准备。
    generation: uuid::Uuid,
    page: LoginPage,
    base: Url,
    username: String,
    jar: Arc<Jar>,
    client: Client,
    remembered: bool,
}

#[derive(Default)]
struct RuntimeState {
    loaded: bool,
    // None 表示尚未读取或读取失败；显式内存登录仍需清理可能存在的旧账号。
    credential_present: Option<bool>,
    session: Option<Session>,
    // 不放入可克隆的 Session，也不参与序列化或 Debug。
    password: Option<SessionPassword>,
    message: Option<String>,
    disconnected_unknown: bool,
}

pub struct Runtime {
    page: LoginPage,
    state: Mutex<RuntimeState>,
    profile: Arc<dyn CredentialStore>,
    credentials: Arc<dyn CredentialStore>,
    password_credentials: Arc<dyn CredentialStore>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::for_page(LoginPage::Projects)
    }
}

impl Runtime {
    fn for_page(page: LoginPage) -> Self {
        Self {
            page,
            state: Mutex::new(RuntimeState::default()),
            #[cfg(test)]
            profile: Arc::new(tests::FakeCredentialStore::default()),
            #[cfg(not(test))]
            profile: Arc::new(LocalCredentialStore(match page {
                LoginPage::Projects => "scm-profile",
                LoginPage::Prodlog => "scm-prodlog-profile",
            })),
            credentials: Arc::new(LocalCredentialStore(page.legacy_key())),
            password_credentials: Arc::new(LocalCredentialStore(page.password_key())),
        }
    }
}

fn validate_base(value: &str) -> Result<Url> {
    let url = Url::parse(value.trim()).map_err(|_| "InvalidInput: SCM 地址格式无效".to_string())?;
    if value.contains('@')
        || value.contains('\\')
        || value.chars().any(char::is_control)
        || url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(
            "InvalidInput: SCM 地址必须为 HTTPS 根地址，不能包含凭据、路径、查询或片段".into(),
        );
    }
    Ok(url)
}

fn allowed_redirect(base: &Url, target: &Url, hops: usize) -> bool {
    hops <= 5
        && target.origin() == base.origin()
        && target.scheme() == "https"
        && target.username().is_empty()
        && target.password().is_none()
}

fn new_session(page: LoginPage, base: Url, username: String) -> Result<Session> {
    let origin = base.clone();
    let jar = Arc::new(Jar::default());
    let client = Client::builder()
        .cookie_provider(jar.clone())
        .timeout(Duration::from_secs(25))
        .connect_timeout(Duration::from_secs(10))
        .redirect(Policy::custom(move |attempt| {
            // 307/308 会原样重放 POST。项目修改和解除关联不能因跳转再次提交。
            let replay = matches!(attempt.status().as_u16(), 307 | 308)
                && attempt.previous().last().is_some_and(|url| {
                    matches!(
                        url.path(),
                        "/kpi/project/addSmt"
                            | "/kpi/project/modifySmt"
                            | "/kpi/project/deleteMode"
                            | "/kpi/compile/start"
                            | "/kpi/publish/release"
                            | "/kpi/review/doDeploy"
                            | "/kpi/compile/setCompileFlag"
                    )
                });
            if !replay && allowed_redirect(&origin, attempt.url(), attempt.previous().len()) {
                attempt.follow()
            } else {
                attempt.error("SCM redirect rejected")
            }
        }))
        .build()
        .map_err(|_| "Network: 无法创建 SCM HTTPS 客户端".to_string())?;
    Ok(Session {
        generation: uuid::Uuid::new_v4(),
        page,
        base,
        username,
        jar,
        client,
        remembered: false,
    })
}

impl Session {
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String> {
        let url = self
            .base
            .join(path)
            .map_err(|_| "InvalidInput: SCM 请求路径无效".to_string())?;
        let response = self
            .client
            .get(url)
            .query(query)
            .send()
            .await
            .map_err(network_error)?;
        response_html(response, true).await
    }

    fn cookie(&self) -> Option<String> {
        let url = self.base.join(self.page.path()).ok()?;
        let header = self.jar.cookies(&url)?;
        header.to_str().ok()?.split(';').find_map(|pair| {
            let (key, value) = pair.trim().split_once('=')?;
            (key == "PHPSESSID" && valid_cookie(value)).then(|| value.to_owned())
        })
    }
}

fn valid_cookie(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_,".contains(&b))
}

fn network_error(error: reqwest::Error) -> String {
    // reqwest 错误可能携带 URL、重定向信息等，不直接输出底层错误。
    if error.is_timeout() {
        "Network: SCM 请求超时，请稍后重试".into()
    } else if error.is_redirect() {
        "Network: SCM 重定向超出五跳或离开同一 HTTPS 站点，已拒绝".into()
    } else {
        "Network: 无法安全连接 SCM，请检查地址、网络及系统证书".into()
    }
}

async fn response_html(response: reqwest::Response, authenticated: bool) -> Result<String> {
    if authenticated
        && (is_login_path(response.url()) || response.status() == reqwest::StatusCode::UNAUTHORIZED)
    {
        return Err(SESSION_EXPIRED.into());
    }
    if !response.status().is_success() {
        return Err(format!(
            "Network: SCM 返回 HTTP {}",
            response.status().as_u16()
        ));
    }
    let text = response.text().await.map_err(network_error)?;
    if authenticated && is_login_page(&text) {
        return Err(SESSION_EXPIRED.into());
    }
    Ok(text)
}

fn status_rejected(error: &str) -> bool {
    matches!(error, SESSION_EXPIRED | "Network: SCM 返回 HTTP 403")
        || error.starts_with("Authentication:")
}

fn is_login_path(url: &Url) -> bool {
    matches!(
        url.path().trim_end_matches('/'),
        "/kpi/login" | "/kpi/loginSmt"
    )
}

async fn credential_load(store: Arc<dyn CredentialStore>) -> Result<Option<String>> {
    tauri::async_runtime::spawn_blocking(move || store.load())
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .ok_or_else(|| CREDENTIAL_WARNING.to_owned())
}

async fn credential_save(store: Arc<dyn CredentialStore>, value: String) -> bool {
    matches!(
        tauri::async_runtime::spawn_blocking(move || store.save(&value)).await,
        Ok(Ok(()))
    )
}

async fn credential_clear(store: Arc<dyn CredentialStore>) -> bool {
    matches!(
        tauri::async_runtime::spawn_blocking(move || store.clear()).await,
        Ok(Ok(()))
    )
}
impl RuntimeState {
    fn begin_login(&mut self) {
        // 手动登录开始即撤销旧内存会话，磁盘记录由登录或退出流程处理。
        self.loaded = true;
        self.session = None;
        self.password = None;
        self.message = None;
        self.disconnected_unknown = false;
    }

    fn warn(&mut self, message: &str) {
        match &mut self.message {
            Some(warning) => {
                warning.push('。');
                warning.push_str(message);
            }
            None => self.message = Some(message.to_owned()),
        }
    }

    fn status(&self) -> Status {
        let session = self.session.as_ref();
        Status {
            connected: session.is_some(),
            base_url: session.map(|s| s.base.to_string()),
            username: session.map(|s| s.username.clone()),
            remembered: session.is_some_and(|s| s.remembered),
            password_remembered: self.password.as_ref().is_some_and(|p| p.persisted),
            message: self.message.clone(),
        }
    }
}

impl Runtime {
    async fn clear_legacy(&self, state: &mut RuntimeState) {
        if credential_clear(self.credentials.clone()).await {
            state.credential_present = Some(false);
        } else {
            state.warn("Credential: 无法删除本机之前保存的 SCM Cookie，下次启动仍可能恢复旧会话");
        }
    }

    async fn clear_password(&self, state: &mut RuntimeState) {
        if !credential_clear(self.password_credentials.clone()).await {
            state.warn(PASSWORD_CLEAR_WARNING);
        }
    }

    async fn revoke_saved_login(&self, state: &mut RuntimeState) {
        // 若之前删除旧 Cookie 失败，不让它在下次启动时替代已撤销的密码。
        if state.credential_present != Some(false) {
            self.clear_legacy(state).await;
        }
        self.clear_password(state).await;
    }

    async fn finish_login(
        &self,
        state: &mut RuntimeState,
        session: Session,
        password: Option<String>,
    ) -> Status {
        if state.credential_present != Some(false) {
            self.clear_legacy(state).await;
        }
        match password {
            Some(value) => {
                let record = RememberedPassword {
                    base_url: session.base.to_string(),
                    username: session.username.clone(),
                    password: value,
                };
                let persisted = match serde_json::to_string(&record) {
                    Ok(json) => credential_save(self.password_credentials.clone(), json).await,
                    Err(_) => false,
                };
                if !persisted {
                    state.warn(PASSWORD_SAVE_WARNING);
                    // 原子写盘失败时可能还留着另一账号的密码。
                    self.clear_password(state).await;
                }
                state.password = Some(SessionPassword {
                    value: record.password,
                    persisted,
                });
            }
            None => {
                state.password = None;
                self.clear_password(state).await;
            }
        }
        state.session = Some(session);
        state.status()
    }

    async fn restore(&self, state: &mut RuntimeState) -> Result<()> {
        self.restore_with(state, true, async |base, username, password| {
            self.authenticate(base, username, password).await
        })
        .await
    }

    async fn restore_with(
        &self,
        state: &mut RuntimeState,
        allow_legacy: bool,
        authenticate: impl AsyncFnOnce(Url, String, &str) -> Result<Session>,
    ) -> Result<()> {
        if state.loaded {
            return Ok(());
        }
        let value = credential_load(self.password_credentials.clone()).await;
        // 自动入口跳过旧 Cookie，保留主动进入设置时的兼容恢复机会。
        if !allow_legacy && matches!(&value, Ok(None)) {
            return Ok(());
        }
        state.loaded = true;
        let value = match value {
            Ok(Some(value)) => value,
            Ok(None) => return self.restore_legacy(state).await,
            Err(message) => {
                state.disconnected_unknown = true;
                state.warn(&message);
                return Ok(());
            }
        };
        let login = serde_json::from_str::<RememberedPassword>(&value)
            .ok()
            .and_then(|record| {
                let base = validate_base(&record.base_url).ok()?;
                (!record.username.trim().is_empty() && !record.password.is_empty()).then_some((
                    base,
                    record.username,
                    record.password,
                ))
            });
        let Some((base, username, password)) = login else {
            state.warn("Credential: 本机 SCM 密码记录格式无效，请重新登录");
            self.revoke_saved_login(state).await;
            return Ok(());
        };
        self.authenticate_saved(
            state,
            base,
            username,
            SessionPassword {
                value: password,
                persisted: true,
            },
            authenticate,
        )
        .await;
        Ok(())
    }

    async fn restore_legacy(&self, state: &mut RuntimeState) -> Result<()> {
        let value = match credential_load(self.credentials.clone()).await {
            Ok(value) => value,
            Err(message) => {
                state.disconnected_unknown = true;
                state.message = Some(message);
                return Ok(());
            }
        };
        state.credential_present = Some(value.is_some());
        let Some(value) = value else {
            return Ok(());
        };
        let remembered = serde_json::from_str::<RememberedSession>(&value)
            .map_err(|_| "Credential: 已记住的 SCM 会话格式无效，请重新登录".to_string())?;
        if !valid_cookie(&remembered.cookie) {
            return Err("Credential: 已记住的 SCM 会话格式无效，请重新登录".into());
        }
        let mut session = new_session(
            self.page,
            validate_base(&remembered.base_url)?,
            remembered.username,
        )?;
        session.jar.add_cookie_str(
            &format!("PHPSESSID={}; Path=/; Secure; HttpOnly", remembered.cookie),
            &session.base,
        );
        session.remembered = true;
        state.session = Some(session);
        Ok(())
    }

    async fn reauthenticate(&self, state: &mut RuntimeState, error: &str) -> bool {
        self.reauthenticate_with(state, error, async |base, username, password| {
            self.authenticate(base, username, password).await
        })
        .await
    }

    async fn reauthenticate_with(
        &self,
        state: &mut RuntimeState,
        error: &str,
        authenticate: impl AsyncFnOnce(Url, String, &str) -> Result<Session>,
    ) -> bool {
        if error != SESSION_EXPIRED {
            return false;
        }
        // 由调用方持有 Runtime 锁；先撤销旧会话并取走密码，失败或取消时均不再重试。
        let (Some(session), Some(password)) = (state.session.take(), state.password.take()) else {
            return false;
        };
        self.authenticate_saved(
            state,
            session.base,
            session.username,
            password,
            authenticate,
        )
        .await
    }

    async fn authenticate_saved(
        &self,
        state: &mut RuntimeState,
        base: Url,
        username: String,
        password: SessionPassword,
        authenticate: impl AsyncFnOnce(Url, String, &str) -> Result<Session>,
    ) -> bool {
        match authenticate(base, username, &password.value).await {
            Ok(session) => {
                state.session = Some(session);
                state.password = Some(password);
                true
            }
            Err(error) => {
                state.disconnected_unknown = !status_rejected(&error);
                state.warn(&error);
                // 确认认证失败才撤销持久记录；网络故障允许下次启动恢复。
                if password.persisted && error.starts_with("Authentication:") {
                    self.revoke_saved_login(state).await;
                }
                false
            }
        }
    }

    async fn finish_request<T>(&self, state: &mut RuntimeState, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            if self.reauthenticate(state, error).await {
                // 无法知道写入是否已生效，也不能用旧审批/计划在新会话中执行。
                return Err(SESSION_RESTORED.into());
            }
        }
        result
    }

    async fn with_session<T>(&self, f: impl AsyncFnOnce(&Session) -> Result<T>) -> Result<T> {
        let mut state = self.state.lock().await;
        self.restore(&mut state).await?;
        let session = state.session.as_ref().ok_or(SESSION_EXPIRED)?;
        let result = f(session).await;
        self.finish_request(&mut state, result).await
    }
}

pub async fn login(
    app: &AppHandle,
    base_url: String,
    username: String,
    password: String,
    remember: bool,
) -> Result<Status> {
    let runtime = app.state::<Runtime>();
    runtime.login(base_url, username, password, remember).await
}
pub async fn status(app: &AppHandle) -> Result<Status> {
    app.state::<Runtime>().status().await
}
pub async fn logout(app: &AppHandle) -> Result<Status> {
    app.state::<Runtime>().logout().await
}
pub async fn projects(app: &AppHandle, project_name: Option<&str>) -> Result<Vec<ScmProject>> {
    app.state::<Runtime>().projects(project_name).await
}
pub async fn project_modules(app: &AppHandle, project_id: String) -> Result<Vec<ScmModule>> {
    app.state::<Runtime>().project_modules(project_id).await
}

impl Runtime {
    pub async fn login(
        &self,
        base_url: String,
        username: String,
        password: String,
        remember: bool,
    ) -> Result<Status> {
        let mut state = self.state.lock().await;
        state.begin_login();
        let result = async {
            let base = validate_base(&base_url)?;
            let username = username.trim().to_string();
            if username.is_empty() || password.is_empty() {
                return Err("InvalidInput: 请输入 SCM 账号和密码".into());
            }
            self.authenticate(base, username, &password).await
        }
        .await;
        let session = match result {
            Ok(session) => session,
            Err(error) => {
                if !remember {
                    self.revoke_saved_login(&mut state).await;
                    if state.message.is_some() {
                        state.warn(&error);
                        return Ok(state.status());
                    }
                }
                return Err(error);
            }
        };
        // 登录提示不可读或清理失败时，不阻止已验证的手动登录。
        let cleared = credential_clear(self.profile.clone()).await;
        self.finish_login(&mut state, session, remember.then_some(password))
            .await;
        if !cleared {
            state.warn("无法清除本机 SCM 登录提示");
        }
        Ok(state.status())
    }

    async fn authenticate(&self, base: Url, username: String, password: &str) -> Result<Session> {
        let session = new_session(self.page, base, username)?;
        let login_url = session
            .base
            .join("/kpi/login")
            .map_err(|_| "InvalidInput: 登录地址无效".to_string())?;
        let response = session
            .client
            .get(login_url)
            .query(&[("ref", self.page.path())])
            .send()
            .await
            .map_err(network_error)?;
        response_html(response, false).await?;
        let login_url = session
            .base
            .join("/kpi/loginSmt")
            .map_err(|_| "InvalidInput: 登录地址无效".to_string())?;
        let response = session
            .client
            .post(login_url)
            .form(&[
                ("username", session.username.as_str()),
                ("password", password),
                ("ref", self.page.path()),
                ("act", "loginSubmit"),
                ("submit", "Enter"),
            ])
            .send()
            .await
            .map_err(network_error)?;
        const REJECTED: &str = "Authentication: SCM 登录未成功，请检查账号和密码";
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(REJECTED.into());
        }
        let html = response_html(response, false).await?;
        if is_login_page(&html) {
            return Err(REJECTED.into());
        }
        self.page.verify(&session).await.map_err(|error| {
            if error == SESSION_EXPIRED {
                REJECTED.into()
            } else {
                error
            }
        })?;
        if session.cookie().is_none() {
            return Err("Authentication: SCM 未建立有效会话，请重新登录".into());
        }
        Ok(session)
    }

    pub(crate) async fn has_live_session(&self) -> bool {
        self.state.lock().await.session.is_some()
    }

    pub(crate) async fn refresh_connection(&self) -> Option<bool> {
        let mut state = self.state.lock().await;
        match self.status_locked(&mut state, true).await {
            Ok(status) if status.connected => Some(true),
            Ok(_) if !state.disconnected_unknown => Some(false),
            Err(error) if status_rejected(&error) => Some(false),
            _ => None,
        }
    }

    pub async fn status(&self) -> Result<Status> {
        let mut state = self.state.lock().await;
        let mut status = self.status_locked(&mut state, false).await?;
        if !status.connected {
            match backup::read_profile(self).await {
                Ok(Some(profile)) => {
                    status.base_url = Some(profile.base_url);
                    status.username = Some(profile.username);
                }
                Err(error) => {
                    status.message.get_or_insert(error);
                }
                Ok(None) => (),
            }
        }
        Ok(status)
    }

    async fn status_locked(&self, state: &mut RuntimeState, automatic: bool) -> Result<Status> {
        let already_loaded = state.loaded;
        self.restore_with(state, !automatic, async |base, username, password| {
            self.authenticate(base, username, password).await
        })
        .await?;
        // 密码恢复已验证页面，仍需探测旧 Cookie 和之前已加载的会话。
        if let Some(session) = state
            .session
            .as_ref()
            .filter(|s| already_loaded || s.remembered)
        {
            if let Err(error) = self.page.verify(session).await {
                // 保存失败的内存密码仍可由原有的主动入口使用。
                if automatic && state.password.as_ref().is_some_and(|p| !p.persisted) {
                    return Err(error);
                }
                if !self.reauthenticate(state, &error).await
                    && (state.session.is_some() || state.message.is_none())
                {
                    return Err(error);
                }
            }
        }
        Ok(state.status())
    }

    pub async fn logout(&self) -> Result<Status> {
        let mut state = self.state.lock().await;
        state.begin_login();
        self.clear_legacy(&mut state).await;
        self.clear_password(&mut state).await;
        // 仅清本地会话，不请求站点的 loginOut。
        Ok(state.status())
    }

    pub async fn projects(&self, project_name: Option<&str>) -> Result<Vec<ScmProject>> {
        self.with_session(async |session| {
            // 只取筛选后的首页；项目名交由 SCM 查询，不依赖页面的翻页结构。
            let html = session
                .get(
                    LoginPage::Projects.path(),
                    &[
                        ("author", session.username.as_str()),
                        ("show", "1"),
                        ("project_name", project_name.unwrap_or_default().trim()),
                    ],
                )
                .await?;
            parse_projects(&html)
        })
        .await
    }

    pub async fn project_modules(&self, project_id: String) -> Result<Vec<ScmModule>> {
        self.scoped_project_modules(project_id, None).await
    }

    pub async fn scoped_project_modules(
        &self,
        project_id: String,
        filter: Option<Vec<ModuleFilter>>,
    ) -> Result<Vec<ScmModule>> {
        if !numeric_id(&project_id) {
            return Err("InvalidInput: SCM 项目 ID 必须为数字".into());
        }
        self.with_session(async |session| {
            let html = session
                .get(
                    "/kpi/project/project",
                    &[("show_type", "2"), ("id", &project_id)],
                )
                .await?;
            let repos = session.get("/kpi/gitmode/list", &[]).await?;
            parse_modules_scoped(&html, &parse_repositories(&repos)?, filter.as_deref())
        })
        .await
    }
}

fn selector(value: &str) -> Selector {
    Selector::parse(value).expect("static SCM selector")
}
fn text(element: ElementRef<'_>) -> String {
    element.text().collect::<String>().trim().to_string()
}
fn numeric_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 20 && value.bytes().all(|b| b.is_ascii_digit())
}
fn is_login_page(html: &str) -> bool {
    let document = Html::parse_document(html);
    document
        .select(&selector(
            "input[type='password'], input[name='password'], form[action*='loginSmt']",
        ))
        .next()
        .is_some()
}
fn check_html(html: &str) -> Result<()> {
    if is_login_page(html) {
        Err(SESSION_EXPIRED.into())
    } else {
        Ok(())
    }
}

fn table_rows(html: &str, required: &[&str]) -> Result<(Vec<String>, Vec<Vec<ElementData>>)> {
    check_html(html)?;
    let document = Html::parse_document(html);
    for table in document.select(&selector("table")) {
        let mut headers = None;
        let mut rows = Vec::new();
        for row in table.select(&selector("tr")) {
            let cells: Vec<_> = row.select(&selector("th, td")).collect();
            let labels: Vec<_> = cells
                .iter()
                .map(|cell| text(*cell).replace(char::is_whitespace, ""))
                .collect();
            if headers.is_none()
                && required
                    .iter()
                    .all(|name| labels.iter().any(|label| label.eq_ignore_ascii_case(name)))
            {
                headers = Some(labels);
            } else if headers.is_some() {
                rows.push(
                    cells
                        .iter()
                        .map(|cell| ElementData {
                            text: text(*cell),
                            links: cell
                                .select(&selector("a[href]"))
                                .filter_map(|link| link.value().attr("href").map(str::to_owned))
                                .collect(),
                        })
                        .collect(),
                );
            }
        }
        if let Some(headers) = headers {
            return Ok((headers, rows));
        }
    }
    Err("Parse: SCM 页面缺少预期的表格结构，请确认账号权限或站点版本".into())
}
struct ElementData {
    text: String,
    links: Vec<String>,
}
fn column(headers: &[String], name: &str) -> usize {
    headers
        .iter()
        .position(|h| h.eq_ignore_ascii_case(name))
        .expect("validated table header")
}
fn query_id(link: &str, name: &str) -> Option<String> {
    let base = Url::parse("https://example.invalid/").ok()?;
    let url = base.join(link).ok()?;
    url.query_pairs()
        .find_map(|(key, value)| (key == name && numeric_id(&value)).then(|| value.into_owned()))
}

fn parse_projects(html: &str) -> Result<Vec<ScmProject>> {
    let (headers, rows) = table_rows(html, &["项目ID", "项目名称", "项目状态"])?;
    let id_col = column(&headers, "项目ID");
    let name_col = column(&headers, "项目名称");
    let status_col = column(&headers, "项目状态");
    let mut projects = Vec::new();
    let mut seen = HashSet::new();
    let base = Url::parse("https://example.invalid/").expect("static URL");
    for row in rows {
        let (Some(id), Some(name), Some(status)) =
            (row.get(id_col), row.get(name_col), row.get(status_col))
        else {
            continue;
        };
        if !numeric_id(&id.text) || name.text.is_empty() {
            continue;
        }
        // 待处理项目不一定带标准详情链接，以项目表中的合法 ID/名称为准。
        // 只有明确的详情链接与本行 ID 冲突时才排除，不请求开始/修改等操作链接。
        let conflicting_link = row.iter().flat_map(|cell| &cell.links).any(|link| {
            base.join(link).ok().is_some_and(|url| {
                url.path() == "/kpi/project/project"
                    && query_id(link, "id").is_some_and(|linked_id| linked_id != id.text)
            })
        });
        if conflicting_link {
            continue;
        }
        if !seen.insert(id.text.clone()) {
            return Err("Parse: SCM 项目 ID 重复".into());
        }
        projects.push(ScmProject {
            id: id.text.clone(),
            name: name.text.clone(),
            status: (!status.text.is_empty()).then(|| status.text.clone()),
        });
    }
    Ok(projects)
}

struct Repository {
    id: String,
    name: String,
    remote: Option<String>,
}
fn parse_repositories(html: &str) -> Result<Vec<Repository>> {
    let (headers, rows) = table_rows(html, &["gitID", "模块名", "git地址"])?;
    let mut repos = Vec::new();
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    for row in rows {
        let (Some(id), Some(name), Some(remote)) = (
            row.get(column(&headers, "gitID")),
            row.get(column(&headers, "模块名")),
            row.get(column(&headers, "git地址")),
        ) else {
            continue;
        };
        if !numeric_id(&id.text) || name.text.is_empty() {
            continue;
        }
        if !ids.insert(id.text.clone()) || !names.insert(name.text.clone()) {
            return Err("Parse: SCM 仓库映射重复，无法确定模块".into());
        }
        repos.push(Repository {
            id: id.text.clone(),
            name: name.text.clone(),
            // 无地址的其他模块不应阻断整个目录，保留 ID 供用户明确匹配。
            remote: sanitize_remote(&remote.text).ok(),
        });
    }
    Ok(repos)
}

fn sanitize_remote(value: &str) -> Result<String> {
    let invalid = || "Parse: SCM 仓库地址格式无效或包含不安全凭据".to_string();
    if value.chars().any(char::is_whitespace) || value.is_empty() {
        return Err(invalid());
    }
    if value.contains("://") {
        let mut url = Url::parse(value).map_err(|_| invalid())?;
        if !matches!(url.scheme(), "https" | "http" | "ssh" | "git") || url.host_str().is_none() {
            return Err(invalid());
        }
        // URL 形式去掉全部 userInfo（包括 SSH 用户名）；scp 形式单独验证。
        url.set_username("").map_err(|_| invalid())?;
        url.set_password(None).map_err(|_| invalid())?;
        url.set_query(None);
        url.set_fragment(None);
        return Ok(url.to_string());
    }
    if let Some((user_host, path)) = value.split_once(':') {
        if let Some((user, host)) = user_host.split_once('@') {
            if !user.is_empty()
                && !host.is_empty()
                && !path.is_empty()
                && user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
                && !path.contains('@')
            {
                return Ok(value.to_string());
            }
        }
    }
    Err(invalid())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleFilter {
    module_name: String,
    git_id: Option<String>,
}

#[cfg(test)]
fn parse_modules(html: &str, repositories: &[Repository]) -> Result<Vec<ScmModule>> {
    parse_modules_scoped(html, repositories, None)
}

fn parse_modules_scoped(
    html: &str,
    repositories: &[Repository],
    filter: Option<&[ModuleFilter]>,
) -> Result<Vec<ScmModule>> {
    check_html(html)?;
    let document = Html::parse_document(html);
    let branch_pattern =
        regex::Regex::new(r"分支\s*[:：]\s*([^\s]+)").expect("static branch regex");
    let mut modules = Vec::new();
    let mut seen = HashSet::new();
    let mut skipped_identifiable = false;
    for container in document.select(&selector(".modelist")) {
        // 页面包含供“添加模块”克隆的隐藏模板，不能当作已关联模块解析。
        if container.value().attr("id") == Some("mode_template")
            || container
                .ancestors()
                .filter_map(ElementRef::wrap)
                .any(|ancestor| ancestor.value().attr("id") == Some("mode_template"))
        {
            continue;
        }
        let name = container
            .select(&selector(".subpro[id]"))
            .next()
            .and_then(|module| module.value().attr("id"))
            .unwrap_or_default()
            .trim();
        let git_ids: HashSet<_> = container
            .select(&selector("a[href]"))
            .filter_map(|a| query_id(a.value().attr("href")?, "g_pid"))
            .collect();
        // 先按任一标识确定是否参与对比，避免无关测试模块的异常阻断开发项目。
        if filter.is_some_and(|items| {
            !items.iter().any(|item| {
                item.module_name == name
                    || item.git_id.as_ref().is_some_and(|id| git_ids.contains(id))
            })
        }) {
            skipped_identifiable |= !name.is_empty() || !git_ids.is_empty();
            continue;
        }
        if name.is_empty() {
            return Err("Parse: SCM 模块缺少名称".into());
        }
        if !seen.insert(name.to_string()) {
            return Err("Parse: SCM 模块名称缺失或重复".into());
        }
        let branch = container
            .select(&selector(".message"))
            .find_map(|message| {
                branch_pattern
                    .captures(&text(message))
                    .map(|capture| capture[1].to_string())
            })
            .ok_or_else(|| "Parse: SCM 模块缺少分支信息".to_string())?;
        if git_ids.len() > 1 {
            return Err("Parse: SCM 模块存在冲突的仓库 ID".into());
        }
        let git_id = git_ids.into_iter().next();
        let by_name = repositories.iter().find(|repo| repo.name == name);
        let by_id = git_id
            .as_ref()
            .and_then(|id| repositories.iter().find(|repo| &repo.id == id));
        if by_id.is_some_and(|repo| repo.name != name)
            || by_name.is_some_and(|repo| git_id.as_ref().is_some_and(|id| &repo.id != id))
        {
            // 诊断仅展示模块标识和数字 ID，不将页面片段或远程地址带入 MCP。
            let display_name = |value: &str| {
                if value.chars().count() <= 128
                    && value
                        .chars()
                        .all(|c| c.is_alphanumeric() || "._-/".contains(c))
                {
                    value.to_owned()
                } else {
                    "名称含特殊字符或过长，已隐藏".to_owned()
                }
            };
            return Err(format!(
                "Parse: SCM 模块名称与仓库 ID 映射不一致：页面模块「{}」（g_pid={}）；仓库目录：该 ID 对应「{}」，同名仓库 ID={}",
                display_name(name), git_id.as_deref().unwrap_or("未找到"),
                by_id.map(|repo| display_name(&repo.name)).unwrap_or_else(|| "未找到".into()),
                by_name.map(|repo| repo.id.as_str()).unwrap_or("未找到"),
            ));
        }
        let repo = by_id.or(by_name);
        modules.push(ScmModule {
            git_id: git_id.or_else(|| repo.map(|r| r.id.clone())),
            module_name: name.to_string(),
            git_remote_url: repo.and_then(|r| r.remote.clone()),
            branch,
        });
    }
    if modules.is_empty() && !skipped_identifiable {
        return Err("Parse: SCM 项目页未找到模块结构".into());
    }
    Ok(modules)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECTS: &str = r#"<table><tr><th>项目名称</th><th>项目状态</th><th>项目ID</th></tr>
      <tr><td><a href='/kpi/project/project?id=12'>Example app</a></td><td>开发中</td><td>12</td></tr>
      <tr><td>Example pending</td><td>待处理</td><td>99</td></tr>
      <tr><td colspan='3'>汇总</td></tr>
      <tr><td>Invalid row</td><td>待处理</td><td>not-an-id</td></tr></table>"#;
    const REPOS: &str = r#"<table><tr><th>模块名</th><th>git地址</th><th>gitID</th></tr>
      <tr><td>example-api</td><td>git@example.invalid:group/api.git</td><td>7</td></tr></table>"#;
    const MODULES: &str = r#"<div class='modelist'><div class='subpro' id='example-api'></div>
      <div class='message'>分支: feature/example-12</div><a href='/kpi/log?g_pid=7'>日志</a></div>"#;

    #[test]
    fn comparison_validates_only_development_modules() {
        let repos = parse_repositories(REPOS).unwrap();
        let filter = [ModuleFilter {
            module_name: "example-api".into(),
            git_id: Some("7".into()),
        }];
        let unrelated = MODULES
            .replace("example-api", "test-only")
            .replace("g_pid=7", "g_pid=340")
            .replace("分支:", "");
        let scoped = |html: &str| parse_modules_scoped(html, &repos, Some(&filter));
        assert_eq!(scoped(&format!("{unrelated}{MODULES}")).unwrap().len(), 1);
        assert!(scoped(&unrelated).unwrap().is_empty());
        assert!(scoped("<div>unexpected</div>").is_err());
        for matched in [
            MODULES.replace("example-api", "wrong-name"),
            MODULES.replace("g_pid=7", "g_pid=340"),
        ] {
            assert!(scoped(&matched).unwrap_err().contains("映射不一致"));
        }
    }

    #[test]
    fn ignores_hidden_module_template_and_tolerates_missing_repository_address() {
        let html = format!("<div id='mode_template'><div class='modelist'><div class='subpro_add'></div></div></div>{MODULES}");
        let repositories = parse_repositories(REPOS).unwrap();
        assert_eq!(parse_modules(&html, &repositories).unwrap().len(), 1);
        let html = REPOS.replace(
            "</table>",
            "<tr><td>unrelated-module</td><td></td><td>99</td></tr></table>",
        );
        let repositories = parse_repositories(&html).unwrap();
        assert_eq!(
            parse_modules(MODULES, &repositories).unwrap()[0]
                .git_id
                .as_deref(),
            Some("7")
        );
        let missing = REPOS.replace("git@example.invalid:group/api.git", "");
        let repositories = parse_repositories(&missing).unwrap();
        let modules = parse_modules(MODULES, &repositories).unwrap();
        assert!(modules[0].git_remote_url.is_none());
        assert_eq!(modules[0].branch, "feature/example-12");
    }

    #[test]
    fn rejects_non_root_and_unsafe_urls() {
        for value in [
            "http://example.invalid",
            "https://u:p@example.invalid",
            "https://@example.invalid",
            "https://example.invalid/\n",
            "https://example.invalid/path",
            "https://example.invalid/?q=x",
            "https://example.invalid/#x",
        ] {
            assert!(validate_base(value).is_err());
        }
        assert!(validate_base("https://example.invalid/").is_ok());
        let base = validate_base("https://example.invalid").unwrap();
        assert!(allowed_redirect(
            &base,
            &base.join("/kpi/project/list").unwrap(),
            5
        ));
        assert!(!allowed_redirect(&base, &base, 6));
        assert!(!allowed_redirect(
            &base,
            &Url::parse("https://other.example.invalid/").unwrap(),
            1
        ));
        assert!(!allowed_redirect(
            &base,
            &Url::parse("http://example.invalid/").unwrap(),
            1
        ));
    }

    #[test]
    fn parses_project_headers_and_filters_non_project_rows() {
        let rows = parse_projects(PROJECTS).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "12");
        assert_eq!(rows[0].name, "Example app");
        assert_eq!(rows[0].status.as_deref(), Some("开发中"));
        assert_eq!(rows[1].id, "99");
        assert_eq!(rows[1].status.as_deref(), Some("待处理"));
        assert!(parse_projects("<html>unexpected</html>").is_err());
        let conflicting = parse_projects(&PROJECTS.replace("id=12", "id=13")).unwrap();
        assert_eq!(conflicting.len(), 1);
        assert_eq!(conflicting[0].id, "99");
    }

    #[test]
    fn project_list_requests_first_page_with_optional_name_for_current_account() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let username = "synthetic+user@example.invalid";
        for project_name in [None, Some("  测试 & A+B  ")] {
            let expected_name = project_name.unwrap_or_default().trim();
            let expected_id = if expected_name.is_empty() {
                "101"
            } else {
                "207"
            };
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first_line = String::new();
                reader.read_line(&mut first_line).unwrap();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let mut request = first_line.split_whitespace();
                assert_eq!(request.next(), Some("GET"));
                let url = Url::parse("http://example.invalid/")
                    .unwrap()
                    .join(request.next().unwrap())
                    .unwrap();
                assert_eq!(url.path(), "/kpi/project/list");
                let query: std::collections::HashMap<_, _> =
                    url.query_pairs().into_owned().collect();
                assert_eq!(query.len(), 3);
                assert_eq!(query.get("show").map(String::as_str), Some("1"));
                assert_eq!(query.get("author").map(String::as_str), Some(username));
                assert_eq!(
                    query.get("project_name").map(String::as_str),
                    Some(expected_name)
                );
                // 默认列表与搜索结果均带有翻页链接，客户端应只消费本次响应。
                let html = format!("<table><tr><th>项目ID</th><th>项目名称</th><th>项目状态</th></tr><tr><td>{expected_id}</td><td>项目</td><td>待处理</td></tr></table><a href='?page=2'>下一页</a>");
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", html.len(), html).unwrap();
            });
            // 测试会话仅连接 loopback；公开登录入口仍要求 HTTPS。
            let mut session = new_session(LoginPage::Projects, base, username.into()).unwrap();
            session.client = Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap();
            let store = Arc::new(FakeCredentialStore::default());
            let runtime = Runtime {
                page: LoginPage::Projects,
                state: Mutex::new(RuntimeState {
                    loaded: true,
                    session: Some(session),
                    ..Default::default()
                }),
                profile: Arc::new(FakeCredentialStore::default()),
                credentials: store.clone(),
                password_credentials: Arc::new(FakeCredentialStore::default()),
            };
            let result = tauri::async_runtime::block_on(runtime.projects(project_name));
            server.join().unwrap();
            let projects = result.unwrap();
            assert_eq!(projects.len(), 1);
            assert_eq!(projects[0].id, expected_id);
            assert_eq!(store.counts(), (0, 0, 0));
        }
    }

    #[test]
    fn includes_pending_projects_without_standard_detail_links() {
        let html = r#"<table><tr><td>Navigation</td></tr></table>
          <table><tr><th>项目ID</th><th>项目名称</th><th>项目状态</th><th>处理</th></tr>
          <tr><td>101</td><td>Synthetic pending A</td><td>待处理</td><td>我要开始 修改</td></tr>
          <tr><td>102</td><td><a>Synthetic pending B</a></td><td>待处理</td><td>我要开始 修改</td></tr>
          <tr><td>103</td><td><a href='#'>Synthetic pending C</a></td><td>待处理</td><td>我要开始 修改</td></tr>
          <tr><td>104</td><td><a href='/synthetic/details?id=104'>Synthetic pending D</a></td><td>待处理</td><td>我要开始 修改</td></tr>
          <tr><td>105</td><td>Synthetic pending E</td><td>待处理</td><td><a href='/synthetic/start?id=105'>我要开始</a> 修改</td></tr>
          <tr><td>106</td><td><a href='/kpi/project/project?id=106'>Synthetic testing A</a></td><td>测试环境</td><td>提交测试</td></tr>
          <tr><td>107</td><td><a href='/kpi/project/project?show_type=2&amp;id=107'>Synthetic testing B</a></td><td>测试环境</td><td>提交测试</td></tr>
          </table>"#;
        let rows = parse_projects(html).unwrap();
        assert_eq!(
            rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            vec!["101", "102", "103", "104", "105", "106", "107"]
        );
        assert!(rows[..5]
            .iter()
            .all(|row| row.status.as_deref() == Some("待处理")));
    }

    #[test]
    fn project_detail_links_only_reject_explicit_conflicting_ids() {
        for (links, accepted) in [
            ("", true),
            ("<a href='/kpi/project/project?id=101'>Details</a>", true),
            ("<a href='/kpi/project/project?id=bad'>Details</a>", true),
            ("<a href='/kpi/project/project-extra?id=999'>Other</a>", true),
            ("<a href='/other?next=/kpi/project/project&amp;id=999'>Other</a>", true),
            ("<a href='/kpi/project/project?id=102'>Wrong project</a>", false),
            ("<a href='/kpi/project/project?id=101'>Details</a><a href='/kpi/project/project?id=102'>Wrong project</a>", false),
        ] {
            let html = format!("<table><tr><th>项目ID</th><th>项目名称</th><th>项目状态</th></tr><tr><td>101</td><td>Synthetic project {links}</td><td>待处理</td></tr></table>");
            assert_eq!(parse_projects(&html).unwrap().len(), usize::from(accepted), "{links}");
        }
    }

    #[test]
    fn project_rows_still_require_valid_unique_ids_and_names() {
        let header = "<table><tr><th>项目ID</th><th>项目名称</th><th>项目状态</th></tr>";
        let html = format!("{header}<tr><td></td><td>Empty id</td><td>待处理</td></tr><tr><td>abc</td><td>Bad id</td><td>待处理</td></tr><tr><td>123456789012345678901</td><td>Long id</td><td>待处理</td></tr><tr><td>101</td><td> </td><td>待处理</td></tr><tr><td colspan='3'>Total</td></tr><tr><td>102</td><td>Synthetic project</td><td></td></tr></table>");
        let rows = parse_projects(&html).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "102");
        assert!(rows[0].status.is_none());
        let duplicate = format!("{header}<tr><td>101</td><td>First</td><td>待处理</td></tr><tr><td>101</td><td>Duplicate</td><td>测试环境</td></tr></table>");
        assert!(parse_projects(&duplicate).unwrap_err().contains("ID 重复"));
    }

    #[test]
    fn detects_expired_session_even_with_200() {
        let html = "<form action='/kpi/loginSmt'><input name='username'><input name='password' type='password'></form>";
        assert!(is_login_page(html));
        assert!(parse_projects(html)
            .unwrap_err()
            .starts_with("SessionExpired:"));
    }

    #[test]
    fn module_branch_mapping_and_missing_mapping() {
        let repos = parse_repositories(REPOS).unwrap();
        let rows = parse_modules(MODULES, &repos).unwrap();
        assert_eq!(rows[0].git_id.as_deref(), Some("7"));
        assert_eq!(rows[0].branch, "feature/example-12");
        assert_eq!(
            rows[0].git_remote_url.as_deref(),
            Some("git@example.invalid:group/api.git")
        );
        let missing = parse_modules(MODULES, &[]).unwrap();
        assert!(missing[0].git_remote_url.is_none());
        assert!(parse_modules(&MODULES.repeat(2), &repos).is_err());
        assert!(parse_modules(&MODULES.replace("feature/example-12", ""), &repos).is_err());
        assert!(parse_repositories(&REPOS.replace(
            "</table>",
            &format!(
                "{} </table>",
                "<tr><td>example-api</td><td>https://example.invalid/a.git</td><td>7</td></tr>"
            )
        ))
        .is_err());
    }

    #[test]
    fn strips_remote_credentials_and_rejects_unsafe_remotes() {
        assert_eq!(
            sanitize_remote("https://user:secret@example.invalid/a.git").unwrap(),
            "https://example.invalid/a.git"
        );
        assert!(sanitize_remote("javascript:alert(1)").is_err());
        assert!(sanitize_remote("git:secret@example.invalid:a.git").is_err());
    }

    #[derive(Default)]
    pub(super) struct FakeCredentialStore {
        value: std::sync::Mutex<Option<String>>,
        fail: bool,
        fail_save: bool,
        loads: std::sync::atomic::AtomicUsize,
        saves: std::sync::atomic::AtomicUsize,
        clears: std::sync::atomic::AtomicUsize,
    }
    impl FakeCredentialStore {
        fn counts(&self) -> (usize, usize, usize) {
            use std::sync::atomic::Ordering::SeqCst;
            (
                self.loads.load(SeqCst),
                self.saves.load(SeqCst),
                self.clears.load(SeqCst),
            )
        }
    }
    impl CredentialStore for FakeCredentialStore {
        fn load(&self) -> Result<Option<String>> {
            self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail {
                return Err(CREDENTIAL_WARNING.into());
            }
            Ok(self.value.lock().unwrap().clone())
        }
        fn save(&self, value: &str) -> Result<()> {
            self.saves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail || self.fail_save {
                return Err(PASSWORD_SAVE_WARNING.into());
            }
            *self.value.lock().unwrap() = Some(value.to_owned());
            Ok(())
        }
        fn clear(&self) -> Result<()> {
            self.clears
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail {
                return Err("Credential: 无法删除已记住会话".into());
            }
            *self.value.lock().unwrap() = None;
            Ok(())
        }
    }

    fn cookie_session(cookie: &str) -> Session {
        let session = new_session(
            LoginPage::Projects,
            validate_base("https://example.invalid").unwrap(),
            "example-user".into(),
        )
        .unwrap();
        session.jar.add_cookie_str(
            &format!("PHPSESSID={cookie}; Path=/; Secure; HttpOnly"),
            &session.base,
        );
        session
    }

    fn fake_runtime(page: LoginPage, credentials: Arc<FakeCredentialStore>) -> Runtime {
        fake_runtime_with_password(page, credentials, Arc::new(FakeCredentialStore::default()))
    }

    fn fake_runtime_with_password(
        page: LoginPage,
        credentials: Arc<FakeCredentialStore>,
        password_credentials: Arc<FakeCredentialStore>,
    ) -> Runtime {
        Runtime {
            page,
            profile: Arc::new(FakeCredentialStore::default()),
            credentials,
            password_credentials,
            state: Mutex::new(RuntimeState::default()),
        }
    }

    fn password_store() -> Arc<FakeCredentialStore> {
        Arc::new(FakeCredentialStore {
            value: std::sync::Mutex::new(Some(
                r#"{"base_url":"https://example.invalid/","username":"example-user","password":"fixture-password"}"#
                    .to_owned(),
            )),
            ..Default::default()
        })
    }

    fn legacy_store(cookie: &str) -> Arc<FakeCredentialStore> {
        Arc::new(FakeCredentialStore {
            value: std::sync::Mutex::new(Some(
                serde_json::json!({
                    "base_url": "https://example.invalid/",
                    "username": "example-user",
                    "cookie": cookie,
                })
                .to_string(),
            )),
            ..Default::default()
        })
    }

    #[test]
    fn remembered_password_restores_once() {
        tauri::async_runtime::block_on(async {
            let legacy = Arc::new(FakeCredentialStore::default());
            let passwords = password_store();
            let runtime =
                fake_runtime_with_password(LoginPage::Projects, legacy, passwords.clone());
            let mut state = runtime.state.lock().await;
            runtime
                .restore_with(&mut state, false, async |base, username, password| {
                    assert_eq!(base.as_str(), "https://example.invalid/");
                    assert_eq!(username, "example-user");
                    assert_eq!(password, "fixture-password");
                    Ok(cookie_session("restored-cookie"))
                })
                .await
                .unwrap();
            assert!(state.status().connected);
            assert!(state.status().password_remembered);
            assert!(!state.status().remembered);
            runtime
                .restore_with(&mut state, false, async |_, _, _| {
                    panic!("restore is single use")
                })
                .await
                .unwrap();
            assert_eq!(passwords.counts(), (1, 0, 0));
        });
    }

    #[test]
    fn rejected_stored_password_is_removed_without_recovering_the_old_cookie() {
        tauri::async_runtime::block_on(async {
            let legacy = legacy_store("old-cookie");
            let passwords = password_store();
            let runtime =
                fake_runtime_with_password(LoginPage::Projects, legacy.clone(), passwords.clone());
            let mut state = runtime.state.lock().await;
            runtime
                .restore_with(&mut state, false, async |_, _, _| {
                    Err("Authentication: fixture".into())
                })
                .await
                .unwrap();
            assert!(!state.status().connected);
            assert!(!state.status().password_remembered);
            assert!(state
                .status()
                .message
                .unwrap()
                .starts_with("Authentication:"));
            assert_eq!(passwords.counts(), (1, 0, 1));
            assert!(passwords.value.lock().unwrap().is_none());
            assert_eq!(legacy.counts(), (0, 0, 1));
            assert!(legacy.value.lock().unwrap().is_none());
        });
    }

    #[test]
    fn transient_password_failure_keeps_record_and_stale_cookie_does_not_take_over() {
        tauri::async_runtime::block_on(async {
            let legacy = legacy_store("old-cookie");
            let passwords = password_store();
            let runtime =
                fake_runtime_with_password(LoginPage::Projects, legacy.clone(), passwords.clone());
            let mut state = runtime.state.lock().await;
            runtime
                .restore_with(&mut state, false, async |_, _, _| {
                    Err("Network: fixture".into())
                })
                .await
                .unwrap();
            assert!(!state.status().connected);
            assert_eq!(state.status().message.as_deref(), Some("Network: fixture"));
            runtime
                .restore_with(&mut state, false, async |_, _, _| {
                    panic!("transient failure must not loop")
                })
                .await
                .unwrap();
            assert_eq!(passwords.counts(), (1, 0, 0));
            assert!(passwords.value.lock().unwrap().is_some());
            assert_eq!(legacy.counts(), (0, 0, 0));
        });
    }

    #[test]
    fn successful_password_login_replaces_old_record_and_revocation_removes_it() {
        tauri::async_runtime::block_on(async {
            let legacy = legacy_store("old-cookie");
            let passwords = password_store();
            let runtime =
                fake_runtime_with_password(LoginPage::Projects, legacy.clone(), passwords.clone());
            let mut state = runtime.state.lock().await;
            state.begin_login();
            let mut new_account = cookie_session("new-cookie");
            new_account.username = "new-account".into();
            let status = runtime
                .finish_login(&mut state, new_account, Some("new-fixture-password".into()))
                .await;
            assert!(status.password_remembered);
            assert!(legacy.value.lock().unwrap().is_none());
            let saved = passwords.value.lock().unwrap().clone().unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&saved).unwrap(),
                serde_json::json!({
                    "base_url": "https://example.invalid/",
                    "username": "new-account",
                    "password": "new-fixture-password",
                })
            );
            let status = runtime
                .finish_login(&mut state, cookie_session("unremembered"), None)
                .await;
            assert!(!status.password_remembered);
            assert!(state.password.is_none());
            assert!(passwords.value.lock().unwrap().is_none());
            drop(state);
            assert!(!runtime.logout().await.unwrap().password_remembered);
            assert_eq!(passwords.counts(), (0, 1, 2));
        });
    }

    #[test]
    fn explicit_opt_out_revokes_previous_password_even_if_new_login_fails_validation() {
        tauri::async_runtime::block_on(async {
            let legacy = legacy_store("old-cookie");
            let passwords = password_store();
            let runtime =
                fake_runtime_with_password(LoginPage::Projects, legacy.clone(), passwords.clone());
            let error = runtime
                .login(
                    "http://example.invalid".into(),
                    "new-account".into(),
                    "fixture-password".into(),
                    false,
                )
                .await
                .unwrap_err();
            assert!(error.starts_with("InvalidInput:"));
            let status = runtime.status().await.unwrap();
            assert!(!status.connected);
            assert!(!status.password_remembered);
            assert_eq!(passwords.counts(), (0, 0, 1));
            assert!(passwords.value.lock().unwrap().is_none());
            assert!(legacy.value.lock().unwrap().is_none());
        });
    }

    #[test]
    fn password_write_failure_is_memory_only_and_reports_failed_old_record_cleanup() {
        tauri::async_runtime::block_on(async {
            for fail in [false, true] {
                let passwords = Arc::new(FakeCredentialStore {
                    fail,
                    fail_save: true,
                    value: std::sync::Mutex::new(Some("old-record".into())),
                    ..Default::default()
                });
                let runtime = fake_runtime_with_password(
                    LoginPage::Projects,
                    Arc::new(FakeCredentialStore::default()),
                    passwords.clone(),
                );
                let mut state = runtime.state.lock().await;
                state.begin_login();
                let status = runtime
                    .finish_login(
                        &mut state,
                        cookie_session("new-cookie"),
                        Some("fixture-password".into()),
                    )
                    .await;
                assert!(status.connected);
                assert!(!status.password_remembered);
                let warning = status.message.unwrap();
                assert!(warning.contains(PASSWORD_SAVE_WARNING));
                assert_eq!(warning.contains(PASSWORD_CLEAR_WARNING), fail);
                assert_eq!(passwords.value.lock().unwrap().is_some(), fail);
                assert!(
                    runtime
                        .reauthenticate_with(&mut state, SESSION_EXPIRED, async |_, _, password| {
                            assert_eq!(password, "fixture-password");
                            Ok(cookie_session("renewed"))
                        })
                        .await
                );
                assert!(!state.status().password_remembered);
                assert_eq!(passwords.counts(), (0, 1, 1));
            }
        });
    }

    #[test]
    fn legacy_cookie_is_read_only_and_isolated_until_manual_login_or_logout() {
        assert_eq!(LoginPage::Projects.legacy_key(), "scm");
        assert_eq!(LoginPage::Prodlog.legacy_key(), "scm-prodlog");
        assert_eq!(LoginPage::Projects.password_key(), "scm-password");
        assert_eq!(LoginPage::Prodlog.password_key(), "scm-prodlog-password");
        tauri::async_runtime::block_on(async {
            let project_store = legacy_store("old-project-cookie");
            let log_store = legacy_store("old-log-cookie");
            let project = fake_runtime(LoginPage::Projects, project_store.clone());
            let log = LogRuntime(fake_runtime(LoginPage::Prodlog, log_store.clone()));
            let mut state = project.state.lock().await;
            project.restore(&mut state).await.unwrap();
            assert!(state.status().remembered);
            assert!(!state.status().password_remembered);
            assert!(!project.reauthenticate(&mut state, SESSION_EXPIRED).await);
            assert!(!state.status().connected);
            assert_eq!(project_store.counts(), (1, 0, 0));
            assert!(project_store.value.lock().unwrap().is_some());
            state.begin_login();
            let status = project
                .finish_login(
                    &mut state,
                    cookie_session("new-cookie"),
                    Some("fixture-password".into()),
                )
                .await;
            assert!(status.password_remembered);
            assert!(!status.remembered);
            assert_eq!(project_store.counts(), (1, 0, 1));
            assert_eq!(log_store.counts(), (0, 0, 0));
            assert!(!log.logout().await.unwrap().password_remembered);
            assert_eq!(log_store.counts(), (0, 0, 1));
            assert!(state.status().password_remembered);
        });
    }

    #[test]
    fn auto_login_only_uses_current_password_on_expiry_and_revokes_old_binding() {
        tauri::async_runtime::block_on(async {
            let store = Arc::new(FakeCredentialStore::default());
            let runtime = fake_runtime(LoginPage::Projects, store.clone());
            let mut state = runtime.state.lock().await;
            state.begin_login();
            runtime
                .finish_login(
                    &mut state,
                    cookie_session("first-cookie"),
                    Some("fixture-password".into()),
                )
                .await;
            let previous = state.session.as_ref().unwrap().generation;
            drop(state);
            let binding = runtime.session_binding().await.unwrap();
            let mut state = runtime.state.lock().await;
            for error in [
                "Network: SCM 请求超时",
                "Network: SCM 返回 HTTP 403",
                "SessionExpired: unrelated",
            ] {
                assert!(
                    !runtime
                        .reauthenticate_with(&mut state, error, async |_, _, _| panic!(
                            "ordinary error must not reauthenticate"
                        ))
                        .await
                );
                assert_eq!(state.session.as_ref().unwrap().generation, previous);
            }
            assert!(
                runtime
                    .reauthenticate_with(
                        &mut state,
                        SESSION_EXPIRED,
                        async |base, username, password| {
                            assert_eq!(base.as_str(), "https://example.invalid/");
                            assert_eq!(username, "example-user");
                            assert_eq!(password, "fixture-password");
                            Ok(cookie_session("new-cookie"))
                        }
                    )
                    .await
            );
            assert_ne!(state.session.as_ref().unwrap().generation, previous);
            assert!(state.status().password_remembered);
            assert!(!state.status().remembered);
            drop(state);
            assert!(runtime.ensure_binding(&binding).await.is_err());
            assert_eq!(store.counts(), (0, 0, 1));
        });
    }

    #[test]
    fn old_work_is_not_replayed_after_reauthentication() {
        use http_body_util::Full;
        use hyper::{body::Bytes, server::conn::http1, service::service_fn, Response};
        use hyper_util::rt::TokioIo;
        use std::{
            convert::Infallible,
            sync::atomic::{AtomicUsize, Ordering::SeqCst},
        };

        tauri::async_runtime::block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
            let counts = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
            let requests = counts.clone();
            let server = tokio::spawn(async move {
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let requests = requests.clone();
                    let handler = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                        let requests = requests.clone();
                        async move {
                            let cookie = req
                                .headers()
                                .get("cookie")
                                .and_then(|header| header.to_str().ok());
                            let response = match req.uri().path() {
                                "/kpi/login" => Response::new(Full::new(Bytes::new())),
                                "/kpi/loginSmt" => {
                                    assert_eq!(req.method(), hyper::Method::POST);
                                    requests[0].fetch_add(1, SeqCst);
                                    Response::builder()
                                        .header("set-cookie", "PHPSESSID=new-cookie; Path=/")
                                        .body(Full::new(Bytes::new()))
                                        .unwrap()
                                }
                                "/kpi/project/list" if cookie == Some("PHPSESSID=new-cookie") => {
                                    Response::new(Full::new(Bytes::from_static(
                                        PROJECTS.as_bytes(),
                                    )))
                                }
                                "/kpi/prodlog/index" if cookie == Some("PHPSESSID=new-cookie") => {
                                    Response::new(Full::new(Bytes::from_static(
                                        b"<select id=git_pid><option value=1>Log</option></select>",
                                    )))
                                }
                                "/kpi/project/list" | "/kpi/prodlog/index" => Response::builder()
                                    .status(401)
                                    .header("set-cookie", "PHPSESSID=probe-cookie; Path=/")
                                    .body(Full::new(Bytes::new()))
                                    .unwrap(),
                                "/write-fixture" => {
                                    assert_eq!(req.method(), hyper::Method::POST);
                                    requests[1].fetch_add(1, SeqCst);
                                    Response::builder()
                                        .status(401)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap()
                                }
                                _ => panic!("unexpected fixture route"),
                            };
                            Ok::<_, Infallible>(response)
                        }
                    });
                    tokio::spawn(async move {
                        let _ = http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), handler)
                            .await;
                    });
                }
            });
            let store = Arc::new(FakeCredentialStore::default());
            let runtime = fake_runtime(LoginPage::Projects, store.clone());
            let runtime_base = base.clone();
            let session = new_session(LoginPage::Projects, base, "fixture-user".into()).unwrap();
            session
                .jar
                .add_cookie_str("PHPSESSID=old-cookie; Path=/", &session.base);
            let generation = session.generation;
            {
                let mut state = runtime.state.lock().await;
                state.begin_login();
                state.session = Some(session);
                state.password = Some(SessionPassword {
                    value: "fixture-password".into(),
                    persisted: true,
                });
            }

            assert_eq!(counts[0].load(SeqCst), 0);
            let binding = runtime.session_binding().await.unwrap();
            let write = runtime.with_session(async |session| {
                assert_eq!(session.cookie().as_deref(), Some("old-cookie"));
                let response = session
                    .client
                    .post(session.base.join("/write-fixture").unwrap())
                    .send()
                    .await
                    .map_err(network_error)?;
                response_html(response, true).await
            });
            let pending_bound_work = runtime.with_session(async |session| {
                if session.generation != generation {
                    return Err("fixture binding changed".into());
                }
                panic!("old operation cannot run under the new session");
            });
            let (write_result, pending_result): (_, Result<()>) =
                futures_util::future::join(write, pending_bound_work).await;
            assert_eq!(write_result.unwrap_err(), SESSION_RESTORED);
            assert_eq!(pending_result.unwrap_err(), "fixture binding changed");
            assert!(runtime.ensure_binding(&binding).await.is_err());
            assert!(runtime.status().await.unwrap().password_remembered);
            assert_eq!(counts[0].load(SeqCst), 1);
            assert_eq!(counts[1].load(SeqCst), 1);
            assert_eq!(store.counts(), (0, 0, 0));
            // 两个站点自动刷新各自的会话，且不重放之前的业务请求。
            for page in [LoginPage::Projects, LoginPage::Prodlog] {
                let runtime = fake_runtime(page, store.clone());
                for persisted in [false, true] {
                    let old =
                        new_session(page, runtime_base.clone(), "fixture-user".into()).unwrap();
                    old.jar
                        .add_cookie_str("PHPSESSID=old-cookie; Path=/", &old.base);
                    let generation = old.generation;
                    let mut state = runtime.state.lock().await;
                    state.begin_login();
                    state.session = Some(old);
                    state.password = Some(SessionPassword {
                        value: "fixture-password".into(),
                        persisted,
                    });
                    drop(state);

                    let attempts = counts[0].load(SeqCst);
                    assert_eq!(runtime.refresh_connection().await, Some(persisted));
                    assert_eq!(counts[0].load(SeqCst), attempts + usize::from(persisted));
                    let state = runtime.state.lock().await;
                    assert_eq!(
                        state.session.as_ref().unwrap().generation != generation,
                        persisted
                    );
                }
            }
            assert_eq!(counts[1].load(SeqCst), 1);
            server.abort();
        });
    }

    #[test]
    fn failed_auto_login_and_account_switch_clear_password_without_touching_legacy_store() {
        tauri::async_runtime::block_on(async {
            let store = legacy_store("legacy-cookie");
            let runtime = fake_runtime(LoginPage::Projects, store.clone());
            let mut state = runtime.state.lock().await;
            state.begin_login();
            state.session = Some(cookie_session("in-memory-cookie"));
            state.password = Some(SessionPassword {
                value: "fixture-password".into(),
                persisted: false,
            });
            assert!(
                !runtime
                    .reauthenticate_with(&mut state, SESSION_EXPIRED, async |_, _, _| Err(
                        "Authentication: fixture".into()
                    ))
                    .await
            );
            assert!(state.session.is_none());
            assert!(state.password.is_none());
            assert!(
                !runtime
                    .reauthenticate_with(&mut state, SESSION_EXPIRED, async |_, _, _| panic!(
                        "must not retry after failed login"
                    ))
                    .await
            );
            state.session = Some(cookie_session("other-cookie"));
            state.password = Some(SessionPassword {
                value: "old-password".into(),
                persisted: false,
            });
            drop(state);
            // 输入校验即失败，不发出 HTTP；验证手动换账号前就移除了旧密码和会话。
            assert!(runtime
                .login(
                    "http://example.invalid".into(),
                    "new-user".into(),
                    "new-password".into(),
                    true
                )
                .await
                .is_err());
            let status = runtime.status().await.unwrap();
            assert!(!status.connected);
            assert!(!status.password_remembered);
            assert!(runtime.state.lock().await.password.is_none());
            assert_eq!(store.counts(), (0, 0, 0));
        });
    }

    #[test]
    fn legacy_clear_failure_does_not_disable_memory_login_or_repeat_on_queries() {
        tauri::async_runtime::block_on(async {
            let store = Arc::new(FakeCredentialStore {
                fail: true,
                ..Default::default()
            });
            let runtime = fake_runtime(LoginPage::Projects, store.clone());
            let mut state = runtime.state.lock().await;
            state.begin_login();
            let status = runtime
                .finish_login(
                    &mut state,
                    cookie_session("new-cookie"),
                    Some("fixture-password".into()),
                )
                .await;
            assert!(status.connected);
            assert!(status.password_remembered);
            assert!(!status.remembered);
            assert!(status.message.unwrap().starts_with("Credential:"));
            runtime.restore(&mut state).await.unwrap();
            assert_eq!(store.counts(), (0, 0, 1));
            drop(state);
            let status = runtime.logout().await.unwrap();
            assert!(!status.password_remembered);
            assert!(runtime.state.lock().await.password.is_none());
            assert_eq!(store.counts(), (0, 0, 2));
        });
    }

    #[test]
    fn rejects_conflicting_module_mapping_and_preserves_full_branch() {
        let repos = parse_repositories(REPOS).unwrap();
        for (html, expected) in [
            (MODULES.replace("g_pid=7", "g_pid=8"), "页面模块「example-api」（g_pid=8）；仓库目录：该 ID 对应「未找到」，同名仓库 ID=7"),
            (MODULES.replace("example-api", "old-api"), "页面模块「old-api」（g_pid=7）；仓库目录：该 ID 对应「example-api」，同名仓库 ID=未找到"),
        ] {
            assert_eq!(parse_modules(&html, &repos).unwrap_err(), format!("Parse: SCM 模块名称与仓库 ID 映射不一致：{expected}"));
        }
        assert_eq!(
            parse_modules(
                &MODULES.replace("feature/example-12", "release/example/deep-token_12.3"),
                &repos
            )
            .unwrap()[0]
                .branch,
            "release/example/deep-token_12.3"
        );
        assert!(parse_modules("<div>unexpected</div>", &repos).is_err());
    }

    #[test]
    fn automatic_refresh_skips_legacy_cookie_and_respects_logout_for_both_sites() {
        tauri::async_runtime::block_on(async {
            for page in [LoginPage::Projects, LoginPage::Prodlog] {
                let legacy = legacy_store("legacy-cookie");
                let passwords = Arc::new(FakeCredentialStore::default());
                let runtime = fake_runtime_with_password(page, legacy.clone(), passwords.clone());
                let busy = runtime.state.lock().await;
                let refresh = runtime.refresh_connection();
                futures_util::pin_mut!(refresh);
                assert!(futures_util::poll!(refresh.as_mut()).is_pending());
                drop(busy);
                assert_eq!(refresh.await, Some(false));
                assert_eq!(legacy.counts(), (0, 0, 0));
                {
                    let mut state = runtime.state.lock().await;
                    assert!(!state.loaded);
                    runtime.restore(&mut state).await.unwrap();
                    assert!(state.status().remembered);
                }
                runtime.logout().await.unwrap();
                let password_reads = passwords.counts().0;
                assert_eq!(runtime.refresh_connection().await, Some(false));
                assert_eq!(passwords.counts().0, password_reads);
            }
        });
    }

    #[test]
    fn status_does_not_export_credentials() {
        let status = Status {
            connected: true,
            base_url: Some("https://example.invalid/".into()),
            username: Some("example-user".into()),
            remembered: false,
            password_remembered: true,
            message: None,
        };
        let json = serde_json::to_value(status).unwrap();
        assert_eq!(json["passwordRemembered"], true);
        assert!(json.get("cookie").is_none());
        assert!(json.get("password").is_none());
        assert!(json.get("baseUrl").is_some());
    }
}
