//! 测试日志只走已配置的 Jump 资产，与 SCM 生产日志独立。
pub(crate) mod backup;
mod transport;

use crate::config::{atomic_write, atomic_write_private, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};
use tauri::{ipc::Channel, AppHandle, Manager, WebviewWindow};

const CONFIG_FILE: &str = "jump-logs.json";
const HISTORY_FILE: &str = "jump-log-history.json";
const PASSWORD_KEY: &str = "jump-log-password";
const DEFAULT_HISTORY_LIMIT: usize = 200;
const MAX_HISTORY_LIMIT: usize = 1000;
const LOCAL_FILE_LIMIT: u64 = 1024 * 1024;
const HISTORY_FILE_LIMIT: u64 = 8 * 1024 * 1024;
const LOG_ROOT: &str = "/data/logs";
pub(crate) const MCP_MAX_LINES: usize = 100;
pub(crate) const MCP_DEFAULT_LINES: usize = 20;
const DESKTOP_MAX_LINES: usize = 20;

fn default_restrict_log_root() -> bool {
    true
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Environment {
    name: String,
    asset: String,
    system_user: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Config {
    host: String,
    port: u16,
    username: String,
    legacy_rsa: bool,
    environments: Vec<Environment>,
    #[serde(default = "default_restrict_log_root")]
    restrict_log_root: bool,
    // 旧配置仍可读取，下一次保存不再写入服务名单。
    #[serde(default, rename = "services", skip_serializing)]
    _legacy_services: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 2222,
            username: String::new(),
            legacy_rsa: false,
            environments: vec![],
            restrict_log_root: default_restrict_log_root(),
            _legacy_services: vec![],
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Credential {
    host: String,
    port: u16,
    username: String,
    password: String,
}

impl Credential {
    fn for_config(config: &Config, password: String) -> Self {
        Self {
            host: config.host.clone(),
            port: config.port,
            username: config.username.clone(),
            password,
        }
    }

    fn matches(&self, config: &Config) -> bool {
        self.host == config.host && self.port == config.port && self.username == config.username
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    config: Config,
    password_remembered: bool,
}

#[derive(Serialize)]
pub(crate) struct AssetList {
    assets: Vec<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Info,
    Wf,
    Startup,
    File,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Query {
    environment: String,
    service: String,
    kind: Kind,
    hours: Vec<String>,
    keyword: String,
    file_path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct McpSearch {
    environment: String,
    service: String,
    keyword: String,
    #[serde(default = "default_log_kind")]
    kind: Kind,
    #[serde(default)]
    hours: Vec<String>,
    #[serde(default = "default_mcp_lines")]
    max_lines: usize,
}

fn default_log_kind() -> Kind {
    Kind::Info
}

fn default_mcp_lines() -> usize {
    MCP_DEFAULT_LINES
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueryResult {
    matched_lines: u64,
    duration_ms: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DesktopSearchResult {
    #[serde(flatten)]
    summary: QueryResult,
    lines: Vec<String>,
    truncated: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct JumpHistoryDetail {
    lines: Vec<String>,
    truncated: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Record {
    id: String,
    timestamp: u64,
    environment: String,
    service: String,
    kind: Kind,
    hours: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keyword: Option<String>,
    duration_ms: u64,
    status: RecordStatus,
    // 旧记录没有来源字段，不根据服务或文件名推断调用入口。
    #[serde(default)]
    source: RecordSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    matched_lines: Option<u64>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum RecordSource {
    Mcp,
    Manual,
    #[default]
    Unknown,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum RecordStatus {
    Success,
    Failed,
}

#[derive(Deserialize, Serialize)]
struct HistoryRecord {
    #[serde(flatten)]
    summary: Record,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<JumpHistoryDetail>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct History {
    limit: usize,
    records: Vec<HistoryRecord>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PersistedHistory {
    Current(History),
    Legacy(Vec<Record>),
}

impl Default for PersistedHistory {
    fn default() -> Self {
        Self::Legacy(Vec::new())
    }
}

#[derive(Default)]
pub(crate) struct Runtime {
    credential: Mutex<Option<Credential>>,
    connections: transport::SessionCache,
}

pub(crate) fn close_sessions(app: &AppHandle) {
    if let Some(runtime) = app.try_state::<Runtime>() {
        runtime.connections.clear();
    }
}

fn identifier(value: &str, max: usize, allow_dot: bool) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && !value.contains("..")
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || byte == b'-'
                || byte == b'_'
                || (allow_dot && byte == b'.')
        })
}

fn validate_password(password: &str) -> Result<()> {
    if password.is_empty() || password.len() > 1024 || password.chars().any(char::is_control) {
        return Err("请输入有效的 Jump 登录密码。".into());
    }
    Ok(())
}

fn validate_endpoint(config: &Config) -> Result<()> {
    if !identifier(&config.host, 253, true)
        || !identifier(&config.username, 64, true)
        || config.port == 0
    {
        return Err("请输入有效的 Jump 主机名、SSH 端口和用户名。".into());
    }
    Ok(())
}

fn validate_config(config: &Config) -> Result<()> {
    validate_endpoint(config)?;
    if config.environments.len() > 64 {
        return Err("最多可配置 64 个测试环境。".into());
    }
    let mut names = HashSet::new();
    for env in &config.environments {
        if !identifier(&env.name, 40, false)
            || !identifier(&env.asset, 128, true)
            || !identifier(&env.system_user, 64, false)
            || !names.insert(env.name.to_ascii_lowercase())
        {
            return Err("请检查测试环境名称、资产名和系统用户；环境名称不能重复。".into());
        }
    }
    Ok(())
}

fn valid_hour(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 13
        || bytes.iter().enumerate().any(|(index, byte)| {
            if matches!(index, 4 | 7 | 10) {
                *byte != b'-'
            } else {
                !byte.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let year = value[0..4].parse::<u32>().unwrap_or_default();
    let month = value[5..7].parse::<u32>().unwrap_or_default();
    let day = value[8..10].parse::<u32>().unwrap_or_default();
    let hour = value[11..13].parse::<u32>().unwrap_or(24);
    let max_day = match month {
        2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    };
    year > 0 && (1..=max_day).contains(&day) && hour < 24
}

fn valid_log_path(path: &str, restrict_log_root: bool) -> bool {
    let Some(relative) = path.strip_prefix('/') else {
        return false;
    };
    path.len() <= 512
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && relative
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
        && !matches!(relative.split('/').next(), Some("proc" | "sys" | "dev"))
        && (!restrict_log_root
            || path
                .strip_prefix(LOG_ROOT)
                .is_some_and(|rest| rest.starts_with('/')))
}

fn query_files(query: &Query, restrict_log_root: bool) -> Result<Vec<String>> {
    if query.keyword.trim().is_empty()
        || query.keyword.len() > 256
        || query.keyword.chars().any(char::is_control)
    {
        return Err("请输入有效的关键词（最多 256 字节，不允许控制字符）。".into());
    }
    if matches!(query.kind, Kind::File) {
        if !query.hours.is_empty() || !query.service.is_empty() {
            return Err("指定文件时不能同时指定服务或归档小时。".into());
        }
        let path = query
            .file_path
            .as_deref()
            .ok_or("请输入日志文件的绝对路径。")?;
        if !valid_log_path(path, false) {
            return Err("请输入有效的日志文件绝对路径，不允许路径跳转或系统伪文件。".into());
        }
        if !valid_log_path(path, restrict_log_root) {
            return Err("当前只允许查询 /data/logs 目录下的文件。".into());
        }
        return Ok(vec![path.to_owned()]);
    }
    if query.file_path.is_some() || !identifier(&query.service, 80, true) {
        return Err("请输入有效的服务目录名，不要填写路径。".into());
    }
    let base = match query.kind {
        Kind::Info => format!("{}.log.info", query.service),
        Kind::Wf => format!("{}.log.wf", query.service),
        Kind::Startup if query.hours.is_empty() => "startup_log".into(),
        Kind::Startup => return Err("启动日志不支持小时归档查询。".into()),
        Kind::File => unreachable!("已处理指定文件查询"),
    };
    let path = format!("{LOG_ROOT}/{}/{base}", query.service);
    if query.hours.is_empty() {
        return Ok(vec![path]);
    }
    let mut hours = HashSet::new();
    if query.hours.len() > 24
        || query
            .hours
            .iter()
            .any(|hour| !valid_hour(hour) || !hours.insert(hour))
    {
        return Err("请输入不重复的服务器小时（YYYY-MM-DD-HH），一次最多 24 个。".into());
    }
    Ok(query
        .hours
        .iter()
        .map(|hour| format!("{path}.{hour}"))
        .collect())
}

fn prepare_mcp_search(args: &Value) -> Result<(Query, Vec<String>, usize)> {
    let input = McpSearch::deserialize(args).map_err(|_| "Jump 查询参数无效。")?;
    if !identifier(&input.environment, 40, false)
        || matches!(input.kind, Kind::File)
        || !(1..=MCP_MAX_LINES).contains(&input.max_lines)
    {
        return Err("Jump MCP 必须指定测试环境和服务，并使用有效的返回行数。".into());
    }
    let query = Query {
        environment: input.environment,
        service: input.service,
        kind: input.kind,
        hours: input.hours,
        keyword: input.keyword,
        file_path: None,
    };
    let paths = query_files(&query, true)?;
    Ok((query, paths, input.max_lines))
}

pub(crate) fn valid_mcp_search(args: &Value) -> bool {
    prepare_mcp_search(args).is_ok()
}

fn read_file<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    read_bounded_file(path, LOCAL_FILE_LIMIT)
}

fn read_bounded_file<T: DeserializeOwned + Default>(path: &Path, byte_limit: u64) -> Result<T> {
    let message = "无法读取 Jump 本机数据，请检查文件后重试。";
    let metadata = match fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(_) => return Err(message.into()),
    };
    if !metadata.is_file() || metadata.len() > byte_limit {
        return Err(message.into());
    }
    let mut text = String::new();
    fs::File::open(path)
        .map_err(|_| message)?
        .take(byte_limit + 1)
        .read_to_string(&mut text)
        .map_err(|_| message)?;
    if text.len() as u64 > byte_limit {
        return Err(message.into());
    }
    serde_json::from_str(&text).map_err(|_| message.into())
}

fn write_file<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let message = "无法写入 Jump 本机数据。";
    let text = serde_json::to_string(value).map_err(|_| message)?;
    atomic_write(path, &text).map_err(|_| message.into())
}

fn read_history(path: &Path) -> Result<History> {
    let mut history = match read_bounded_file(path, HISTORY_FILE_LIMIT)? {
        PersistedHistory::Current(history) => history,
        PersistedHistory::Legacy(records) => History {
            limit: DEFAULT_HISTORY_LIMIT,
            records: records
                .into_iter()
                .map(|summary| HistoryRecord {
                    summary,
                    detail: None,
                })
                .collect(),
        },
    };
    if !(1..=MAX_HISTORY_LIMIT).contains(&history.limit) {
        return Err("已保存的 Jump 记录保留条数无效。".into());
    }
    history.records.truncate(history.limit);
    Ok(history)
}

fn write_history(path: &Path, mut history: History) -> Result<()> {
    let message = "无法写入 Jump 本机记录。";
    let mut text = serde_json::to_string(&history).map_err(|_| message)?;
    let limit = HISTORY_FILE_LIMIT as usize;
    if text.len() > limit {
        let mut size = text.len();
        // 按最终 JSON 字节数淘汰最旧原文，转义字符也计入预算。
        for record in history.records.iter_mut().rev() {
            if record.detail.is_some() {
                let with_detail = serde_json::to_string(&*record).map_err(|_| message)?.len();
                record.detail = None;
                let summary = serde_json::to_string(&*record).map_err(|_| message)?.len();
                size -= with_detail - summary;
                if size <= limit {
                    break;
                }
            }
        }
        text = serde_json::to_string(&history).map_err(|_| message)?;
    }
    if text.len() > limit {
        return Err(message.into());
    }
    atomic_write_private(path, &text).map_err(|_| message.into())
}

fn read_history_detail(path: &Path, id: &str) -> Result<Option<JumpHistoryDetail>> {
    Ok(read_history(path)?
        .records
        .into_iter()
        .find(|record| {
            record.summary.id == id && matches!(record.summary.status, RecordStatus::Success)
        })
        .and_then(|record| record.detail))
}

fn set_history_limit(path: &Path, limit: usize) -> Result<usize> {
    if !(1..=MAX_HISTORY_LIMIT).contains(&limit) {
        return Err(format!(
            "Jump 记录保留条数必须在 1 至 {MAX_HISTORY_LIMIT} 之间。"
        ));
    }
    let mut history = read_history(path)?;
    history.limit = limit;
    history.records.truncate(limit);
    // 限额与记录写入同一文件，避免上限和清理结果只保存其中一项。
    write_history(path, history)?;
    Ok(limit)
}

fn clear_history(path: &Path) -> Result<()> {
    // 先校验现有历史文件，再原子写回保留条数和空记录。
    let mut history = read_history(path)?;
    history.records.clear();
    write_history(path, history)
}

fn read_credential() -> Result<Option<Credential>> {
    let message = "无法读取 Jump 本机凭据，请重新保存密码。";
    crate::local_credentials::load(PASSWORD_KEY)
        .map_err(|_| message)?
        .map(|text| serde_json::from_str(&text).map_err(|_| message.into()))
        .transpose()
}

fn stored_password(
    config: &Config,
    session: Option<&Credential>,
    load: impl FnOnce() -> Result<Option<Credential>>,
) -> Result<Option<String>> {
    if let Some(session) = session.filter(|entry| entry.matches(config)) {
        return Ok(Some(session.password.clone()));
    }
    Ok(load()?
        .filter(|entry| entry.matches(config))
        .map(|entry| entry.password))
}

fn password_for(
    config: &Config,
    session: Option<&Credential>,
    input: Option<String>,
) -> Result<String> {
    let password = match input {
        Some(password) => password,
        None => {
            stored_password(config, session, read_credential)?.ok_or("请输入 Jump 登录密码。")?
        }
    };
    validate_password(&password)?;
    Ok(password)
}

async fn run<T: Send + 'static>(
    window: WebviewWindow,
    app: AppHandle,
    operation: impl FnOnce(&Path, &mut Option<Credential>, &transport::SessionCache) -> Result<T>
        + Send
        + 'static,
) -> Result<T> {
    crate::ensure_backend_window(&window)?;
    run_blocking(app, operation).await
}

async fn run_blocking<T: Send + 'static>(
    app: AppHandle,
    operation: impl FnOnce(&Path, &mut Option<Credential>, &transport::SessionCache) -> Result<T>
        + Send
        + 'static,
) -> Result<T> {
    let directory = app
        .path()
        .app_data_dir()
        .map_err(|_| "无法定位 Jump 本机数据目录。")?;
    tokio::task::spawn_blocking(move || {
        let runtime = app.state::<Runtime>();
        let mut session = runtime
            .credential
            .try_lock()
            .map_err(|_| "Jump 正在执行其他操作，请稍后重试。")?;
        operation(&directory, &mut session, &runtime.connections)
    })
    .await
    .map_err(|_| "Jump 后台任务失败。")?
}

#[tauri::command]
pub(crate) async fn jump_status(window: WebviewWindow, app: AppHandle) -> Result<Status> {
    run(window, app, |directory, _, _| {
        let config = read_file(&directory.join(CONFIG_FILE))?;
        let password_remembered = read_credential()?.is_some_and(|entry| entry.matches(&config));
        Ok(Status {
            config,
            password_remembered,
        })
    })
    .await
}

#[tauri::command]
pub(crate) async fn jump_save(
    window: WebviewWindow,
    app: AppHandle,
    config: Config,
    password: Option<String>,
    remember_password: bool,
) -> Result<Status> {
    run(window, app, move |directory, session, connections| {
        validate_config(&config)?;
        let path = directory.join(CONFIG_FILE);
        let _: Config = read_file(&path)?;
        let credential =
            Credential::for_config(&config, password_for(&config, session.as_ref(), password)?);
        // 即使持久化仅部分成功，旧会话也不得继续使用旧绑定或凭据。
        connections.clear();
        if !remember_password {
            crate::local_credentials::clear(PASSWORD_KEY)
                .map_err(|_| "无法删除已保存的 Jump 密码。")?;
        }
        write_file(&path, &config)?;
        if remember_password {
            let message = "配置已保存，但未能将密码保存到本机。";
            let text = serde_json::to_string(&credential).map_err(|_| message)?;
            if crate::local_credentials::save(PASSWORD_KEY, &text).is_err() {
                *session = Some(credential);
                return Err(message.into());
            }
        }
        *session = Some(credential);
        Ok(Status {
            config,
            password_remembered: remember_password,
        })
    })
    .await
}

#[tauri::command]
pub(crate) async fn jump_test(
    window: WebviewWindow,
    app: AppHandle,
    config: Config,
    password: Option<String>,
) -> Result<AssetList> {
    run(window, app, move |_, session, _| {
        // 导入资产时绑定可能尚未填完；保存和查询仍须通过完整配置校验。
        validate_endpoint(&config)?;
        let password = password_for(&config, session.as_ref(), password)?;
        let assets = transport::assets(
            &config.host,
            config.port,
            &config.username,
            &password,
            config.legacy_rsa,
        )?;
        Ok(AssetList { assets })
    })
    .await
}

#[cfg(test)]
fn recorded_count(
    path: &Path,
    query: Query,
    count: impl FnOnce() -> Result<u64>,
) -> Result<QueryResult> {
    recorded_query(path, query, RecordSource::Manual, || {
        count().map(|matched_lines| transport::LogSample {
            matched_lines,
            lines: Vec::new(),
            truncated: matched_lines > 0,
        })
    })
    .map(|(result, _)| result)
}

fn recorded_query(
    path: &Path,
    query: Query,
    source: RecordSource,
    search: impl FnOnce() -> Result<transport::LogSample>,
) -> Result<(QueryResult, transport::LogSample)> {
    let mut history = read_history(path)?;
    let timestamp = crate::build_history::now_ms();
    let start = Instant::now();
    let result = search();
    let duration_ms = start.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
    // 指定文件的记录只保留文件名，不保存绝对路径。
    let service = match query.file_path {
        Some(path) => path.rsplit('/').next().unwrap_or_default().to_owned(),
        None => query.service,
    };
    history.records.insert(
        0,
        HistoryRecord {
            summary: Record {
                id: uuid::Uuid::new_v4().to_string(),
                timestamp,
                environment: query.environment,
                service,
                kind: query.kind,
                hours: query.hours,
                keyword: Some(query.keyword),
                duration_ms,
                source,
                status: if result.is_ok() {
                    RecordStatus::Success
                } else {
                    RecordStatus::Failed
                },
                matched_lines: result.as_ref().ok().map(|sample| sample.matched_lines),
            },
            detail: result.as_ref().ok().map(|sample| JumpHistoryDetail {
                lines: sample.lines.clone(),
                truncated: sample.truncated,
            }),
        },
    );
    history.records.truncate(history.limit);
    write_history(path, history).map_err(|_| "Jump 查询已结束，但未能保存执行记录。")?;
    result.map(|sample| {
        (
            QueryResult {
                matched_lines: sample.matched_lines,
                duration_ms,
            },
            sample,
        )
    })
}

fn read_ready(
    directory: &Path,
    runtime: &Runtime,
    load: impl FnOnce() -> Result<Option<Credential>>,
) -> Result<bool> {
    let session = runtime
        .credential
        .try_lock()
        .map_err(|_| "Jump 正在执行其他操作，请稍后重试。")?;
    let config: Config = read_file(&directory.join(CONFIG_FILE))?;
    if validate_config(&config).is_err() || config.environments.is_empty() {
        return Ok(false);
    }
    Ok(stored_password(&config, session.as_ref(), load)?
        .is_some_and(|password| validate_password(&password).is_ok()))
}

fn readiness(app: &AppHandle) -> Result<bool> {
    if !cfg!(unix) {
        return Ok(false);
    }
    let directory = app
        .path()
        .app_data_dir()
        .map_err(|_| "无法定位 Jump 本机数据目录。")?;
    read_ready(&directory, &app.state::<Runtime>(), read_credential)
}

pub(crate) fn has_ready(app: &AppHandle) -> bool {
    readiness(app).unwrap_or(false)
}

pub(crate) async fn ready_snapshot(app: AppHandle) -> Option<bool> {
    // 本机文件和凭据在阻塞线程读取，托盘只接收就绪状态。
    tokio::task::spawn_blocking(move || readiness(&app))
        .await
        .ok()?
        .ok()
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub(crate) async fn mcp_search(app: AppHandle, args: Value) -> Result<Value> {
    let (query, paths, max_lines) = prepare_mcp_search(&args)?;
    let environment = query.environment.clone();
    let service = query.service.clone();
    let kind = query.kind;
    let cancelled = Arc::new(AtomicBool::new(false));
    // MCP 停用或超时丢弃请求时，通知阻塞的 SSH 会话尽快退出。
    let _cancel_on_drop = CancelOnDrop(cancelled.clone());
    let (result, sample) = run_blocking(app, move |directory, session, connections| {
        let config: Config = read_file(&directory.join(CONFIG_FILE))?;
        validate_config(&config)?;
        let env = config
            .environments
            .iter()
            .find(|env| env.name == query.environment)
            .ok_or("请先保存要查询的测试环境。")?;
        let password = password_for(&config, session.as_ref(), None)?;
        let keyword = query.keyword.clone();
        // MCP 不继承桌面端的目录解限。
        recorded_query(
            &directory.join(HISTORY_FILE),
            query,
            RecordSource::Mcp,
            || {
                transport::search(
                    connections,
                    &config.host,
                    config.port,
                    &config.username,
                    &password,
                    config.legacy_rsa,
                    &env.asset,
                    &env.system_user,
                    true,
                    &paths,
                    &keyword,
                    max_lines,
                    cancelled,
                    |_| {},
                )
            },
        )
    })
    .await?;
    Ok(json!({
        "testEnvironment": environment,
        "service": service,
        "kind": kind,
        "matchedLines": result.matched_lines,
        "lines": sample.lines,
        "truncated": sample.truncated,
        "durationMs": result.duration_ms,
    }))
}

#[tauri::command]
pub(crate) async fn jump_search(
    window: WebviewWindow,
    app: AppHandle,
    query: Query,
    on_command: Channel<String>,
) -> Result<DesktopSearchResult> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let _cancel_on_drop = CancelOnDrop(cancelled.clone());
    run(window, app, move |directory, session, connections| {
        let config: Config = read_file(&directory.join(CONFIG_FILE))?;
        validate_config(&config)?;
        let env = config
            .environments
            .iter()
            .find(|env| env.name == query.environment)
            .ok_or("请先保存要查询的测试环境。")?;
        let paths = query_files(&query, config.restrict_log_root)?;
        let password = password_for(&config, session.as_ref(), None)?;
        let keyword = query.keyword.clone();
        let (summary, sample) = recorded_query(
            &directory.join(HISTORY_FILE),
            query,
            RecordSource::Manual,
            || {
                transport::search(
                    connections,
                    &config.host,
                    config.port,
                    &config.username,
                    &password,
                    config.legacy_rsa,
                    &env.asset,
                    &env.system_user,
                    config.restrict_log_root,
                    &paths,
                    &keyword,
                    DESKTOP_MAX_LINES,
                    cancelled,
                    |command| {
                        // 实际命令只交给发起手动查询的窗口，不进入结果、历史或 MCP。
                        let _ = on_command.send(command.to_owned());
                    },
                )
            },
        )?;
        Ok(DesktopSearchResult {
            summary,
            lines: sample.lines,
            truncated: sample.truncated,
        })
    })
    .await
}

#[tauri::command]
pub(crate) async fn jump_history(window: WebviewWindow, app: AppHandle) -> Result<Vec<Record>> {
    run(window, app, |directory, _, _| {
        Ok(read_history(&directory.join(HISTORY_FILE))?
            .records
            .into_iter()
            .map(|record| record.summary)
            .collect())
    })
    .await
}

#[tauri::command]
pub(crate) async fn jump_history_detail(
    window: WebviewWindow,
    app: AppHandle,
    id: String,
) -> Result<Option<JumpHistoryDetail>> {
    run(window, app, move |directory, _, _| {
        read_history_detail(&directory.join(HISTORY_FILE), &id)
    })
    .await
}

#[tauri::command]
pub(crate) async fn jump_history_limit(window: WebviewWindow, app: AppHandle) -> Result<usize> {
    run(window, app, |directory, _, _| {
        read_history(&directory.join(HISTORY_FILE)).map(|history| history.limit)
    })
    .await
}

#[tauri::command]
pub(crate) async fn jump_set_history_limit(
    window: WebviewWindow,
    app: AppHandle,
    limit: usize,
) -> Result<usize> {
    run(window, app, move |directory, _, _| {
        set_history_limit(&directory.join(HISTORY_FILE), limit)
    })
    .await
}

#[tauri::command]
pub(crate) async fn jump_clear_history(window: WebviewWindow, app: AppHandle) -> Result<()> {
    run(window, app, |directory, _, _| {
        clear_history(&directory.join(HISTORY_FILE))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config {
            host: "jump.example.test".into(),
            port: 2222,
            username: "tester".into(),
            legacy_rsa: false,
            environments: vec![Environment {
                name: "test-a".into(),
                asset: "app-test-13".into(),
                system_user: "logreader".into(),
            }],
            restrict_log_root: true,
            _legacy_services: vec![],
        }
    }

    fn query() -> Query {
        Query {
            environment: "test-a".into(),
            service: "sample-service".into(),
            kind: Kind::Wf,
            hours: vec![],
            keyword: "QUERY_SECRET".into(),
            file_path: None,
        }
    }

    #[test]
    fn jump_validates_configuration_and_endpoint_binding() {
        let mut config = config();
        assert!(validate_config(&config).is_ok());
        let credential = Credential::for_config(&config, "PASSWORD_SECRET".into());
        config.environments.push(Environment {
            name: "TEST-A".into(),
            ..config.environments[0].clone()
        });
        assert!(validate_config(&config).is_err());
        config.environments.pop();
        config.host = "other.example.test".into();
        assert!(!credential.matches(&config));
        assert!(validate_password("bad\npassword").is_err());
    }

    #[test]
    fn jump_readiness_requires_a_saved_binding_and_a_usable_password() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = Runtime::default();
        let path = directory.path().join(CONFIG_FILE);
        let config = config();
        let read =
            |load: fn() -> Result<Option<Credential>>| read_ready(directory.path(), &runtime, load);
        let skip_password = || panic!("无需读取凭据");
        assert!(!read(skip_password).unwrap());

        let mut invalid = config.clone();
        invalid.environments.clear();
        write_file(&path, &invalid).unwrap();
        assert!(!read(skip_password).unwrap());
        invalid.environments.push(Environment::default());
        write_file(&path, &invalid).unwrap();
        assert!(!read(skip_password).unwrap());

        write_file(&path, &config).unwrap();
        assert!(!read(|| Ok(None)).unwrap());
        for (host, password, ready) in [
            (config.host.as_str(), "test-password", true),
            (config.host.as_str(), "", false),
            ("other.example.test", "test-password", false),
        ] {
            let mut credential = Credential::for_config(&config, password.into());
            credential.host = host.into();
            assert_eq!(
                read_ready(directory.path(), &runtime, || Ok(Some(credential))).unwrap(),
                ready
            );
        }
        *runtime.credential.lock().unwrap() =
            Some(Credential::for_config(&config, "session-password".into()));
        assert!(read(skip_password).unwrap());
    }

    #[test]
    fn jump_readiness_reports_busy_and_read_failures() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = Runtime::default();
        let path = directory.path().join(CONFIG_FILE);
        let skip_password = || panic!("无需读取凭据");
        let busy = runtime.credential.lock().unwrap();
        assert!(read_ready(directory.path(), &runtime, skip_password).is_err());
        drop(busy);

        fs::write(&path, "{").unwrap();
        assert!(read_ready(directory.path(), &runtime, skip_password).is_err());
        write_file(&path, &config()).unwrap();
        assert!(read_ready(directory.path(), &runtime, || Err("读取失败".into())).is_err());
    }

    #[test]
    fn jump_asset_import_checks_endpoint_without_requiring_completed_bindings() {
        let mut config = config();
        config.environments.push(Environment::default());
        assert!(validate_endpoint(&config).is_ok());
        assert!(validate_config(&config).is_err());
        config.host = "https://jump.example.test/luna/".into();
        assert!(validate_endpoint(&config).is_err());
    }

    #[test]
    fn jump_maps_only_selected_hour_files_and_validates_calendar() {
        let config = config();
        let mut query = query();
        assert_eq!(
            query_files(&query, config.restrict_log_root).unwrap(),
            ["/data/logs/sample-service/sample-service.log.wf"]
        );
        query.hours = vec!["2024-02-29-23".into(), "2024-03-01-00".into()];
        assert_eq!(
            query_files(&query, config.restrict_log_root).unwrap(),
            [
                "/data/logs/sample-service/sample-service.log.wf.2024-02-29-23",
                "/data/logs/sample-service/sample-service.log.wf.2024-03-01-00"
            ]
        );
        query.hours[1] = "2026-02-29-00".into();
        assert!(query_files(&query, config.restrict_log_root).is_err());
        query.hours[1] = query.hours[0].clone();
        assert!(query_files(&query, config.restrict_log_root).is_err());
        query.kind = Kind::Startup;
        assert!(query_files(&query, config.restrict_log_root).is_err());
        query.hours.clear();
        assert_eq!(
            query_files(&query, config.restrict_log_root).unwrap(),
            ["/data/logs/sample-service/startup_log"]
        );
        query.service = "../another-service".into();
        assert!(query_files(&query, config.restrict_log_root).is_err());
    }

    #[test]
    fn jump_migrates_old_service_lists_without_disabling_root_restriction() {
        let old = serde_json::json!({
            "host": "jump.example.test", "port": 2222, "username": "tester", "legacyRsa": false,
            "environments": [], "services": ["old-service"]
        });
        let mut loaded: Config = serde_json::from_value(old).unwrap();
        assert!(loaded.restrict_log_root);
        assert!(query_files(&query(), loaded.restrict_log_root).is_ok());
        loaded.restrict_log_root = false;
        let saved = serde_json::to_value(&loaded).unwrap();
        assert_eq!(saved["restrictLogRoot"], false);
        assert!(saved.get("services").is_none());
        assert!(
            !serde_json::from_value::<Config>(saved)
                .unwrap()
                .restrict_log_root
        );
    }

    #[test]
    fn jump_explicit_file_respects_scope_and_rejects_path_traversal() {
        let mut config = config();
        let mut query = query();
        query.kind = Kind::File;
        query.service.clear();
        query.file_path = Some("/data/logs/example/app.log".into());
        assert_eq!(
            query_files(&query, config.restrict_log_root).unwrap(),
            ["/data/logs/example/app.log"]
        );
        for path in [
            "/data/logs-other/app.log",
            "/data/logs/../other/app.log",
            "/var/log/app.log",
        ] {
            query.file_path = Some(path.into());
            assert!(query_files(&query, config.restrict_log_root).is_err());
        }
        config.restrict_log_root = false;
        assert_eq!(
            query_files(&query, config.restrict_log_root).unwrap(),
            ["/var/log/app.log"]
        );
        for path in [
            "app.log",
            "/var/../app.log",
            "/var//app.log",
            "/proc/self/environ",
            "/var/log/app.log\n",
        ] {
            query.file_path = Some(path.into());
            assert!(query_files(&query, config.restrict_log_root).is_err());
        }
        query.file_path = Some("/var/log/app.log".into());
        query.hours = vec!["2024-02-29-23".into()];
        assert!(query_files(&query, config.restrict_log_root).is_err());
    }

    #[test]
    fn jump_records_explicit_files_by_basename_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        let mut query = query();
        query.kind = Kind::File;
        query.service.clear();
        query.file_path = Some("/var/log/PRIVATE_DIR/example.log".into());
        assert!(recorded_count(&path, query, || Ok(2)).is_ok());
        let data = fs::read_to_string(path).unwrap();
        assert!(data.contains("example.log"));
        assert!(data.contains("QUERY_SECRET"));
        assert!(!data.contains("/var/log/PRIVATE_DIR"));
    }

    #[test]
    fn jump_history_keeps_old_rows_without_guessing_their_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        let rows = json!([{
            "id": "old-record", "timestamp": 1, "environment": "test-a",
            "service": "sample-service", "kind": "info", "hours": [],
            "durationMs": 1, "status": "success", "matchedLines": 0
        }]);
        for (old, limit) in [
            (rows.clone(), DEFAULT_HISTORY_LIMIT),
            (json!({"limit": 5, "records": rows}), 5),
        ] {
            write_file(&path, &old).unwrap();
            assert!(recorded_count(&path, query(), || Ok(2)).is_ok());
            let data: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(data["limit"], limit);
            assert_eq!(data["records"][0]["source"], "manual");
            assert_eq!(data["records"][1]["id"], "old-record");
            assert_eq!(data["records"][1]["source"], "unknown");
            assert!(data["records"][1].get("keyword").is_none());
            assert!(read_history_detail(&path, "old-record").unwrap().is_none());
        }
    }

    #[test]
    fn jump_records_failure_keyword_without_storing_the_error_or_a_detail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        assert_eq!(
            recorded_count(&path, query(), || Ok(0))
                .unwrap()
                .matched_lines,
            0
        );
        assert_eq!(
            recorded_count(&path, query(), || Err("TERMINAL_SECRET".into()))
                .err()
                .as_deref(),
            Some("TERMINAL_SECRET")
        );
        let data = fs::read_to_string(&path).unwrap();
        assert!(!data.contains("TERMINAL_SECRET"));
        let rows = read_history(&path).unwrap().records;
        assert_eq!(rows.len(), 2);
        assert!(matches!(rows[0].summary.status, RecordStatus::Failed));
        assert_eq!(rows[0].summary.keyword.as_deref(), Some("QUERY_SECRET"));
        assert!(rows[0].detail.is_none());
        assert!(read_history_detail(&path, &rows[0].summary.id)
            .unwrap()
            .is_none());
        assert_eq!(rows[1].summary.matched_lines, Some(0));
        let empty = read_history_detail(&path, &rows[1].summary.id)
            .unwrap()
            .unwrap();
        assert!(empty.lines.is_empty());
        assert!(!empty.truncated);
    }

    #[test]
    fn jump_mcp_search_limits_requests_to_service_logs_and_capped_rows() {
        let args = json!({"environment":"test-a", "service":"sample-service", "keyword":"ERROR"});
        let (_, paths, limit) = prepare_mcp_search(&args).unwrap();
        assert_eq!(limit, MCP_DEFAULT_LINES);
        assert_eq!(paths, ["/data/logs/sample-service/sample-service.log.info"]);
        for (field, value) in [
            ("environment", json!("../test-a")),
            ("service", json!("/var/log/sample-service")),
            ("kind", json!("file")),
            ("filePath", json!("/var/log/sample-service.log")),
            ("host", json!("other.example.test")),
            ("command", json!("fixture")),
            ("maxLines", json!(0)),
            ("maxLines", json!(MCP_MAX_LINES + 1)),
            ("maxLines", Value::Null),
            ("hours", json!(["2025-02-29-13"])),
            ("keyword", json!("\nERROR")),
        ] {
            let mut invalid = args.clone();
            invalid[field] = value;
            assert!(!valid_mcp_search(&invalid), "unexpectedly accepted {field}");
        }
    }

    #[test]
    fn jump_manual_and_mcp_samples_match_history_detail_and_stay_out_of_summaries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        for (source, expected_source) in
            [(RecordSource::Manual, "manual"), (RecordSource::Mcp, "mcp")]
        {
            let (summary, sample) =
                recorded_query(&path, query(), source, || Ok(log_sample(7))).unwrap();
            let response = serde_json::to_value(DesktopSearchResult {
                summary,
                lines: sample.lines,
                truncated: sample.truncated,
            })
            .unwrap();
            assert_eq!(response["matchedLines"], 7);
            assert_eq!(response["lines"], json!(["PRIVATE_SAMPLE_7"]));
            assert_eq!(response["truncated"], true);
            let row = read_history(&path).unwrap().records.remove(0).summary;
            let detail =
                serde_json::to_value(read_history_detail(&path, &row.id).unwrap()).unwrap();
            assert_eq!(
                detail,
                json!({"lines": response["lines"], "truncated": response["truncated"]})
            );
            let serialized = serde_json::to_value(row).unwrap();
            assert_eq!(serialized["source"], expected_source);
            assert_eq!(serialized["keyword"], "QUERY_SECRET");
            assert!(serialized.get("detail").is_none());
            assert!(serialized.get("lines").is_none());
        }
    }

    fn log_sample(matched_lines: u64) -> transport::LogSample {
        transport::LogSample {
            matched_lines,
            lines: vec![format!("PRIVATE_SAMPLE_{matched_lines}")],
            truncated: matched_lines > 1,
        }
    }

    #[test]
    fn jump_history_limit_persists_and_trims_oldest_across_sources() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        assert_eq!(read_history(&path).unwrap().limit, DEFAULT_HISTORY_LIMIT);
        assert!(!path.exists());
        recorded_count(&path, query(), || Ok(1)).unwrap();
        recorded_query(&path, query(), RecordSource::Mcp, || Ok(log_sample(2))).unwrap();
        recorded_count(&path, query(), || Ok(3)).unwrap();
        let trimmed_id = read_history(&path).unwrap().records.remove(2).summary.id;
        let before = fs::read_to_string(&path).unwrap();
        assert!(set_history_limit(&path, 0).is_err());
        assert!(set_history_limit(&path, MAX_HISTORY_LIMIT + 1).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        assert_eq!(set_history_limit(&path, 2).unwrap(), 2);
        let history = read_history(&path).unwrap();
        assert_eq!(history.limit, 2);
        let hits = |history: &History| {
            history
                .records
                .iter()
                .map(|row| row.summary.matched_lines)
                .collect::<Vec<_>>()
        };
        assert_eq!(hits(&history), [Some(3), Some(2)]);
        assert!(matches!(
            history.records[1].summary.source,
            RecordSource::Mcp
        ));
        let mcp_id = &history.records[1].summary.id;
        assert!(read_history_detail(&path, &trimmed_id).unwrap().is_none());
        assert!(read_history_detail(&path, mcp_id).unwrap().is_some());

        recorded_query(&path, query(), RecordSource::Mcp, || Ok(log_sample(4))).unwrap();
        assert_eq!(hits(&read_history(&path).unwrap()), [Some(4), Some(3)]);
        assert!(!fs::read_to_string(&path)
            .unwrap()
            .contains("PRIVATE_SAMPLE_2"));
        assert!(read_history_detail(&path, mcp_id).unwrap().is_none());
        assert_eq!(set_history_limit(&path, 3).unwrap(), 3);
        assert_eq!(hits(&read_history(&path).unwrap()), [Some(4), Some(3)]);
    }

    #[test]
    fn jump_history_budget_evicts_oldest_detail_without_changing_summaries_or_query_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        // 单次原文 32 KiB，制表符经过 JSON 转义后占用两倍空间。
        let lines = vec!["\t".repeat(2048); 16];
        let sample = || transport::LogSample {
            matched_lines: 100,
            lines: lines.clone(),
            truncated: true,
        };
        recorded_query(&path, query(), RecordSource::Manual, || Ok(sample())).unwrap();
        let mut history = read_history(&path).unwrap();
        let row_text = serde_json::to_string(&history.records[0]).unwrap();
        for index in 1..127 {
            let mut row: HistoryRecord = serde_json::from_str(&row_text).unwrap();
            row.summary.id = format!("{index:036}");
            history.records.push(row);
        }
        let oldest_id = history.records[126].summary.id.clone();
        let newer_id = history.records[125].summary.id.clone();
        write_history(&path, history).unwrap();
        assert!(read_history_detail(&path, &oldest_id).unwrap().is_some());

        let (result, returned) =
            recorded_query(&path, query(), RecordSource::Mcp, || Ok(sample())).unwrap();
        assert_eq!(result.matched_lines, 100);
        assert_eq!(returned, sample());
        assert!(fs::metadata(&path).unwrap().len() <= HISTORY_FILE_LIMIT);
        let rows = read_history(&path).unwrap().records;
        assert_eq!(rows.len(), 128);
        assert_eq!(rows[127].summary.id, oldest_id);
        assert_eq!(rows[127].summary.matched_lines, Some(100));
        assert!(read_history_detail(&path, &oldest_id).unwrap().is_none());
        assert!(read_history_detail(&path, &newer_id).unwrap().is_some());
        assert_eq!(
            read_history_detail(&path, &rows[0].summary.id)
                .unwrap()
                .unwrap()
                .lines,
            lines
        );
    }

    #[cfg(unix)]
    #[test]
    fn jump_history_is_private_on_creation_and_replaces_public_legacy_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        recorded_query(&path, query(), RecordSource::Manual, || Ok(log_sample(1))).unwrap();
        assert_eq!(mode(), 0o600);

        write_file(&path, &json!({"limit": 3, "records": []})).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        recorded_query(&path, query(), RecordSource::Mcp, || Ok(log_sample(2))).unwrap();
        assert_eq!(mode(), 0o600);
    }

    #[test]
    fn jump_clear_history_removes_all_sources_and_preserves_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        set_history_limit(&path, 3).unwrap();
        for source in [
            RecordSource::Mcp,
            RecordSource::Manual,
            RecordSource::Unknown,
        ] {
            recorded_query(&path, query(), source, || Ok(log_sample(1))).unwrap();
        }
        let rows = read_history(&path).unwrap().records;
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| row.detail.is_some()));

        clear_history(&path).unwrap();

        for row in rows {
            assert!(read_history_detail(&path, &row.summary.id)
                .unwrap()
                .is_none());
        }
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved, json!({"limit": 3, "records": []}));
    }

    #[test]
    fn jump_clear_history_accepts_legacy_records_and_keeps_default_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        write_file(
            &path,
            &json!([{
                "id": "old-record", "timestamp": 1, "environment": "test-a",
                "service": "sample-service", "kind": "info", "hours": [],
                "durationMs": 1, "status": "success", "matchedLines": 0
            }]),
        )
        .unwrap();

        clear_history(&path).unwrap();
        clear_history(&path).unwrap();

        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({"limit": DEFAULT_HISTORY_LIMIT, "records": []})
        );
    }

    #[test]
    fn jump_clear_history_preserves_corrupt_or_invalid_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        for data in ["{", r#"{"limit":0,"records":[]}"#] {
            fs::write(&path, data).unwrap();

            assert!(clear_history(&path).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), data);
        }
    }

    #[test]
    fn jump_keeps_corrupt_history_and_does_not_open_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE);
        fs::write(&path, "{").unwrap();
        let result = recorded_count(&path, query(), || panic!("损坏记录时不应打开 SSH 会话"));
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "{");
    }
}
