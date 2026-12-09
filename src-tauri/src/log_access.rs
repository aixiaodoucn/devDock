//! 在 MCP 协议层与 SCM 之间实施本机仓库映射授权，不向模型枚举整个工作台。
mod execution_summary;
mod preferences;
use crate::log_bridge::{LocalStore, Record, Store};
use crate::{config::Result, ensure_backend_window, log_mcp, scm, tasks};
pub(crate) use execution_summary::record_desktop_project;
use preferences::Preferences;
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path};
use tauri::{AppHandle, Manager, WebviewWindow};
use tokio::sync::Mutex;

#[derive(Default)]
pub struct Runtime(pub Mutex<Access>, std::sync::OnceLock<Result<()>>);

impl Runtime {
    pub(crate) fn enabled_snapshot(&self) -> Option<bool> {
        Some(self.0.try_lock().ok()?.server.is_some())
    }
}

#[derive(Default)]
pub struct Access {
    scan_all: bool,
    server: Option<log_mcp::LogMcpServer>,
    service_lease: Option<tokio::sync::watch::Sender<()>>,
    cleanup_pending: bool,
    exiting: bool,
}
impl Access {
    fn publish(&mut self, server: log_mcp::LogMcpServer, store: &impl Store) -> Result<()> {
        // 写入失败时不发布监听句柄；即使凭据系统部分写入，旧记录也无法通过探测。
        self.cleanup_pending = true;
        if let Err(err) = store.save(&Record::from_server(&server)) {
            drop(server);
            self.cleanup_pending = store.clear().is_err();
            return Err(err);
        }
        self.server = Some(server);
        Ok(())
    }
    async fn stop(&mut self, store: &impl Store) -> Result<()> {
        self.service_lease.take();
        if let Some(server) = self.server.take() {
            server.shutdown().await;
        }
        if self.cleanup_pending {
            store.clear()?;
            self.cleanup_pending = false;
        }
        Ok(())
    }
    pub(crate) async fn disable_and_forget(&mut self, app: &AppHandle) -> Result<()> {
        // 即使无法写入偏好，也先终止本次监听，不让旧账号继续访问。
        let saved = tasks::data_dir(app).and_then(|dir| Preferences::set_resume(&dir, false));
        let revoked = self.revoke().await;
        crate::jump::close_sessions(app);
        revoked?;
        saved
    }
    pub async fn revoke(&mut self) -> Result<()> {
        self.stop(&LocalStore).await
    }
}
// 关闭应用只清理运行时监听和令牌，不改写用户下次启动的偏好。
fn install_exit_hook(app: &AppHandle, runtime: &Runtime) -> Result<()> {
    runtime
        .1
        .get_or_init(|| {
            app.plugin(
                tauri::plugin::Builder::<_, ()>::new("log-mcp-lifecycle")
                    .on_event(|app, event| {
                        if matches!(event, tauri::RunEvent::Exit) {
                            let runtime = app.state::<Runtime>();
                            tauri::async_runtime::block_on(async {
                                let mut access = runtime.0.lock().await;
                                access.exiting = true;
                                if access.revoke().await.is_err() {
                                    eprintln!("退出时未能删除日志 MCP 专用凭据");
                                }
                            });
                        }
                    })
                    .build(),
            )
            .map_err(|_| "无法注册日志 MCP 退出清理".into())
        })
        .clone()
}

#[derive(Serialize)]
pub struct Status {
    enabled: bool,
    endpoint: String,
}

fn status(server: Option<&log_mcp::LogMcpServer>) -> Status {
    Status {
        enabled: server.is_some(),
        endpoint: server.map(|s| s.endpoint()).unwrap_or_default(),
    }
}

fn resolve_ids<'a>(
    catalog: &'a [(String, String)],
    names: &BTreeSet<&str>,
    selected: Option<&str>,
) -> Result<Vec<&'a str>> {
    // 先按每个本地名称判断是否已有精确项，再过滤调用者选择的 ID，避免手选绕过优先级。
    let exact: BTreeSet<_> = catalog
        .iter()
        .map(|(_, name)| name.as_str())
        .filter(|name| names.contains(name))
        .collect();
    let ids: BTreeSet<_> = catalog
        .iter()
        .filter_map(|(id, name)| {
            let matches = exact.contains(name.as_str())
                || name.rsplit_once('/').is_some_and(|(prefix, leaf)| {
                    !leaf.is_empty()
                        && prefix
                            .split('/')
                            .all(|part| !part.is_empty() && part != "." && part != "..")
                        && names.contains(leaf)
                        && !exact.contains(leaf)
                });
            (matches
                && !name.is_empty()
                && !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_digit())
                && selected.is_none_or(|value| value == id))
            .then_some(id.as_str())
        })
        .collect();
    if ids.is_empty() {
        return Err("日志站点没有对应的模块映射".into());
    }
    Ok(ids.into_iter().collect())
}

fn authorized_log_module<'a>(
    catalog: &'a [(String, String)],
    names: &BTreeSet<&str>,
    module: &str,
) -> Result<Option<&'a str>> {
    resolve_ids(catalog, names, Some(module))
        .map_err(|_| "模块不在当前已保存的后端仓库映射内".to_owned())?;
    // 日志站点目录已校验 ID 唯一；保留完整模块名，包括命名空间。
    Ok(catalog
        .iter()
        .find(|(id, _)| id == module)
        .map(|(_, name)| name.as_str()))
}

fn field<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| "工具参数不完整".into())
}

async fn project_call(
    runtime: &scm::Runtime,
    tool: &str,
    args: Value,
    audit: &mut scm::project_create::edit::ProjectAudit,
) -> Result<Value> {
    if tool == "scm_project_modules" {
        let id = field(&args, "projectId")?;
        // MCP 仅输出关联清单，不向客户端传递仓库地址或编辑表单。
        let modules: Vec<_> = runtime
            .project_modules(id.to_owned())
            .await?
            .into_iter()
            .map(|m| json!({"moduleName":m.module_name,"gitId":m.git_id,"branch":m.branch}))
            .collect();
        return Ok(json!({"projectId":id,"modules":modules}));
    }
    if tool == "scm_project_options" {
        return match args.get("projectId") {
            Some(id) => serde_json::to_value(
                runtime
                    .edit_options(id.as_str().ok_or("项目 ID 无效")?.into())
                    .await?,
            ),
            None => serde_json::to_value(runtime.create_options().await?),
        }
        .map_err(|_| "无法编码项目选项".into());
    }
    if tool == "scm_remove_project_module" {
        let project_id = field(&args, "projectId")?.to_owned();
        let module_id = field(&args, "moduleId")?.to_owned();
        runtime
            .remove_module_audited(
                project_id.clone(),
                module_id.clone(),
                field(&args, "revision")?.into(),
                audit,
            )
            .await?;
        return Ok(json!({"projectId":project_id,"moduleId":module_id}));
    }
    match tool {
        "scm_create_project" => {
            let input =
                serde_json::from_value(args["input"].clone()).map_err(|_| "项目参数无效")?;
            Ok(json!({"projectId": runtime.create_audited(input, None, audit).await?}))
        }
        "scm_update_project" => {
            let patch = serde_json::from_value(args).map_err(|_| "InvalidInput: 项目参数无效")?;
            runtime.patch_project_audited(patch, audit).await
        }
        _ => Err("未知项目工具".into()),
    }
}

async fn while_service_active(
    mut lease: tokio::sync::watch::Receiver<()>,
    task: impl std::future::Future<Output = Result<Value>>,
) -> Result<Value> {
    // 每个监听实例拥有独立生命周期；停用后旧请求不能继续使用本次服务的授权。
    use std::{
        future::{poll_fn, Future},
        pin::pin,
        task::Poll,
    };
    let mut stopped = pin!(lease.changed());
    let mut task = pin!(task);
    poll_fn(|cx| {
        if stopped.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err("MCP 服务已停用；已提交的写入请先核对结果".into()));
        }
        task.as_mut().poll(cx)
    })
    .await
}

async fn deploy_call(app: &AppHandle, tool: &str, args: Value) -> Result<Value> {
    use crate::scm_deploy;
    let encode = |error: serde_json::Error| format!("无法编码部署结果：{error}");
    match tool {
        "scm_deploy_prepare" => {
            let id = field(&args, "projectId")?.to_owned();
            let batches =
                serde_json::from_value(args["batches"].clone()).map_err(|_| "部署批次参数无效")?;
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                serde_json::to_value(scm_deploy::prepare(&app, id, batches)?).map_err(encode)
            })
            .await
            .map_err(|_| "部署预检未完成")?
        }
        "scm_deploy_execute" => {
            let id = field(&args, "planId")?.to_owned();
            let runtime = app.state::<scm::Runtime>();
            let session = runtime.session_binding().await?;
            runtime.ensure_binding(&session).await?;
            // 开发版与正式版共用冻结计划的执行校验，不再弹出桌面审批。
            Ok(json!({"taskId":scm_deploy::execute(app, id)?}))
        }
        "scm_deploy_status" => {
            serde_json::to_value(scm_deploy::status(app, field(&args, "taskId")?.into())?)
                .map_err(encode)
        }
        "scm_export_task_log" => {
            let id = field(&args, "taskId")?.to_owned();
            let name = field(&args, "moduleName")?.to_owned();
            let stage = field(&args, "stage")?.to_owned();
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                serde_json::to_value(scm_deploy::export_log(&app, id, name, stage)?).map_err(encode)
            })
            .await
            .map_err(|_| "导出日志未完成")?
        }
        _ => Err("未知部署操作".into()),
    }
}

async fn dispatch(
    app: AppHandle,
    lease: tokio::sync::watch::Receiver<()>,
    tool: &str,
    args: Value,
) -> Result<Value> {
    if matches!(
        tool,
        "scm_deploy_prepare" | "scm_deploy_execute" | "scm_deploy_status" | "scm_export_task_log"
    ) {
        return while_service_active(lease, deploy_call(&app, tool, args)).await;
    }
    if matches!(
        tool,
        "scm_project_options"
            | "scm_project_modules"
            | "scm_create_project"
            | "scm_update_project"
            | "scm_remove_project_module"
    ) {
        let mut history = execution_summary::Pending::new(
            (
                execution_summary::project_request(tool, &args),
                Default::default(),
            ),
            |(summary, audit)| {
                if let Some(mut summary) = summary {
                    execution_summary::attach_project_audit(&mut summary, audit);
                    crate::scm_execution_history::record(&app, "project", summary);
                }
            },
        );
        let (summary, audit) = &mut history.summary;
        let result = while_service_active(
            lease,
            project_call(&app.state::<scm::Runtime>(), tool, args, audit),
        )
        .await;
        if let Some(summary) = summary {
            execution_summary::project_result(summary, &result);
        }
        return result;
    }
    if matches!(
        tool,
        "backend_git_prepare"
            | "backend_git_execute"
            | "backend_git_state"
            | "backend_git_pom_conflicts"
            | "backend_git_resolve_pom"
    ) {
        return while_service_active(lease, crate::project_git::dispatch(&app, tool, &args)).await;
    }
    if log_mcp::is_mysql(tool) {
        return while_service_active(lease, crate::mysql_direct::call(&app, tool, &args)).await;
    }
    if tool == "search_test_logs" {
        return while_service_active(lease, crate::jump::mcp_search(app, args)).await;
    }
    if tool == "prod_db_list_connections" {
        return while_service_active(lease, async {
            let db = app.state::<crate::sqlpad::Runtime>();
            db.restore_ready().await?;
            db.list_allowed_connections().await
        })
        .await;
    }
    if matches!(tool, "prod_db_describe_table" | "prod_db_query_readonly") {
        return while_service_active(lease, async {
            let db = app.state::<crate::sqlpad::Runtime>();
            // MCP 可仅凭 MySQL 配置启动，SQLPad 会话在首次查询时恢复。
            db.restore_ready().await?;
            let prepared = db.prepare(tool, &args).await?;
            crate::sqlpad::history::execute_recorded(&app, tool, prepared, None).await
        })
        .await;
    }
    // 日志默认可返回原文；停用服务或切换日志账号时，在途查询也必须失效。
    let mut history = execution_summary::Pending::new(
        (
            execution_summary::log_request(tool, &args),
            scm::prodlog::LogTargetAudit::default(),
        ),
        |(summary, audit)| {
            if let Some(mut summary) = summary {
                execution_summary::attach_log_targets(&mut summary, audit);
                crate::scm_execution_history::record(&app, "log", summary);
            }
        },
    );
    let (summary, audit) = &mut history.summary;
    let result = while_service_active(lease, async {
        let scan_all = tool == "scan_prod_logs" && app.state::<Runtime>().0.lock().await.scan_all;
        if scan_all && args["targetId"].is_null() {
            if let Some(summary) = summary.as_mut() {
                summary["scope"] = json!("all");
            }
        }
        dispatch_logs(
            &app,
            tool,
            &args,
            scan_all,
            summary.as_mut(),
            audit,
        )
        .await
    })
    .await;
    if let Some(summary) = summary {
        execution_summary::log_result(summary, &result);
    }
    result
}

async fn dispatch_logs(
    app: &AppHandle,
    tool: &str,
    args: &Value,
    scan_all: bool,
    summary: Option<&mut Value>,
    audit: &mut scm::prodlog::LogTargetAudit,
) -> Result<Value> {
    let cfg = tasks::load(app).map_err(|_| "无法读取工作台映射".to_owned())?;
    let repos = cfg
        .projects
        .iter()
        .filter(|p| p.project_type == "backend")
        .flat_map(|p| p.sub_projects.iter());
    // MCP 专用会话；禁止回退到后端工作台 Cookie 或直接复用其他站点数字 ID。
    let scm = app.state::<scm::LogRuntime>();
    match tool {
        "resolve_log_target" => {
            let path = Path::new(field(args, "repositoryPath")?);
            if !path.is_absolute() {
                return Err("请提供工作台中已配置的仓库绝对路径".into());
            }
            let names: BTreeSet<_> = repos
                .filter(|r| Path::new(&r.path) == path)
                .map(|r| r.scm_module_name.trim())
                .filter(|s| !s.is_empty())
                .collect();
            if names.is_empty() {
                return Err(
                    "未找到已保存的仓库与 SCM 模块映射，请在 Dev Dock 后端工作台配置".into(),
                );
            }
            let catalog = scm.log_modules().await?;
            let ids = resolve_ids(
                &catalog,
                &names,
                args.get("moduleId").and_then(Value::as_str),
            )?;
            if ids.len() > 1 {
                let candidates: Vec<_> = catalog
                    .iter()
                    .filter(|(id, _)| ids.binary_search(&id.as_str()).is_ok())
                    .map(|(id, name)| json!({"moduleId":id,"moduleName":name}))
                    .collect();
                return Ok(
                    json!({"status":"ambiguous", "moduleIds": ids, "candidates":candidates, "message":"匹配到多个日志模块，请根据完整模块名选择 moduleId 再定位"}),
                );
            }
            serde_json::to_value(scm.resolve_prodlog(ids[0].to_owned()).await?)
                .map_err(|_| "无法编码查询目标".into())
        }
        "search_prod_logs" | "scan_prod_logs" => {
            let module = field(args, "moduleId")?;
            // 直接调用 search 也必须重新检查当前映射；删除配置后不能继续查询。
            let names = repos
                .map(|r| r.scm_module_name.trim())
                .filter(|s| !s.is_empty())
                .collect();
            let catalog = scm.log_modules().await?;
            let name = authorized_log_module(&catalog, &names, module)?;
            if let (Some(summary), Some(name)) = (summary, name) {
                summary["moduleName"] = json!(name);
            }
            if tool == "scan_prod_logs" {
                let targets = scan_targets(scan_all, args)?;
                let result = scm
                    .scan_prodlog(
                        module.into(),
                        targets,
                        field(args, "logId")?.into(),
                        field(args, "keyword")?.into(),
                        args.get("maxLines").and_then(Value::as_u64).unwrap_or(0) as usize,
                        args.get("archiveHour")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        true,
                        audit,
                    )
                    .await?;
                return serde_json::to_value(result).map_err(|_| "无法编码查询结果".into());
            }
            let result = scm
                .search_prodlog(
                    module.into(),
                    field(args, "targetId")?.into(),
                    field(args, "logId")?.into(),
                    field(args, "keyword")?.into(),
                    args.get("maxLines").and_then(Value::as_u64).unwrap_or(20) as usize,
                    args.get("archiveHour")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    true,
                    audit,
                )
                .await?;
            serde_json::to_value(result).map_err(|_| "无法编码查询结果".into())
        }
        _ => Err("未知日志工具".into()),
    }
}

fn scan_targets(all_allowed: bool, args: &Value) -> Result<scm::prodlog::ScanTargets> {
    use scm::prodlog::ScanTargets;
    if args.get("allTargets").and_then(Value::as_bool) == Some(true) && !all_allowed {
        return Err("Scope: 当前设置只允许单实例查询".into());
    }
    Ok(match args.get("targetId").and_then(Value::as_str) {
        Some(target) => ScanTargets::One(target.into()),
        None if all_allowed => ScanTargets::All,
        None => ScanTargets::First,
    })
}

#[tauri::command]
pub(crate) fn mcp_tool_catalog(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<Vec<log_mcp::CatalogEntry>> {
    ensure_backend_window(&window)?;
    Ok(log_mcp::tool_catalog(
        Preferences::load(&tasks::data_dir(&app)?)?.match_limit,
    ))
}

#[tauri::command]
pub fn log_mcp_match_limit(app: AppHandle, window: WebviewWindow) -> Result<usize> {
    ensure_backend_window(&window)?;
    Ok(Preferences::load(&tasks::data_dir(&app)?)?.match_limit)
}

#[tauri::command]
pub async fn log_mcp_set_match_limit(
    app: AppHandle,
    window: WebviewWindow,
    limit: usize,
) -> Result<usize> {
    ensure_backend_window(&window)?;
    let runtime = app.state::<Runtime>();
    let access = runtime.0.lock().await;
    let dir = tasks::data_dir(&app)?;
    let mut prefs = Preferences::load(&dir)?;
    prefs.match_limit = limit;
    prefs.save(&dir)?;
    // 持久化成功后才更新运行中的服务；已开始的查询沿用请求开始时的上限。
    if let Some(server) = &access.server {
        server.set_match_limit(limit);
    }
    Ok(limit)
}

#[tauri::command]
pub async fn log_mcp_scan_scope(app: AppHandle, window: WebviewWindow) -> Result<&'static str> {
    ensure_backend_window(&window)?;
    let all = Preferences::load(&tasks::data_dir(&app)?)?.scan_all;
    Ok(if all { "all" } else { "first" })
}

#[tauri::command]
pub async fn log_mcp_set_scan_scope(
    app: AppHandle,
    window: WebviewWindow,
    scope: String,
) -> Result<String> {
    ensure_backend_window(&window)?;
    let all = match scope.as_str() {
        "first" => false,
        "all" => true,
        _ => return Err("无效的实例范围".into()),
    };
    let runtime = app.state::<Runtime>();
    let mut access = runtime.0.lock().await;
    let dir = tasks::data_dir(&app)?;
    let mut prefs = Preferences::load(&dir)?;
    prefs.scan_all = all;
    prefs.save(&dir)?;
    access.scan_all = all;
    Ok(scope)
}

#[tauri::command]
pub async fn log_mcp_status(app: AppHandle, window: WebviewWindow) -> Result<Status> {
    ensure_backend_window(&window)?;
    let runtime = app.state::<Runtime>();
    let guard = runtime.0.lock().await;
    Ok(status(guard.server.as_ref()))
}

pub(crate) async fn restore_on_startup(
    app: AppHandle,
    sessions: crate::tray::SessionStatuses,
) -> Result<()> {
    let runtime = app.state::<Runtime>();
    let mut guard = runtime.0.lock().await;
    // 与手动停用、切换账号共用锁，避免延迟到达的恢复重新打开已停用的服务。
    if guard.exiting
        || guard.server.is_some()
        || !Preferences::load(&tasks::data_dir(&app)?)?.resume_service
    {
        return Ok(());
    }
    enable_locked(&app, &mut guard, Some(sessions))
        .await
        .map(|_| ())
}

#[tauri::command]
pub async fn log_mcp_enable(app: AppHandle, window: WebviewWindow) -> Result<Status> {
    ensure_backend_window(&window)?;
    set_mcp_enabled(&app, true).await
}

#[tauri::command]
pub(crate) async fn quick_panel_set_mcp_enabled(
    app: AppHandle,
    window: WebviewWindow,
    enabled: bool,
) -> Result<bool> {
    quick_panel_mcp_result(window.label(), set_mcp_enabled(&app, enabled)).await
}

async fn quick_panel_mcp_result(
    label: &str,
    change: impl std::future::Future<Output = Result<Status>>,
) -> Result<bool> {
    // 先校验调用窗口，再执行启停；快捷面板只接收运行状态。
    if label != crate::tray::QUICK_PANEL {
        return Err("请在托盘快捷面板切换 MCP 服务".into());
    }
    change
        .await
        .map(|status| status.enabled)
        .map_err(|_| "切换 MCP 服务失败，请在主窗口检查连接状态".to_owned())
}

async fn set_mcp_enabled(app: &AppHandle, enabled: bool) -> Result<Status> {
    let runtime = app.state::<Runtime>();
    let mut guard = runtime.0.lock().await;
    if enabled {
        return enable_locked(app, &mut guard, None).await;
    }
    // 用户显式停用也清理上一次异常退出留下的记录。
    guard.cleanup_pending = true;
    guard.disable_and_forget(app).await?;
    Ok(status(None))
}

// 已启用直连时跳过其他来源，避免其会话或网络状态阻塞启动。
async fn require_mcp_source(
    mysql_enabled: bool,
    other_ready: impl std::future::Future<Output = bool>,
) -> Result<()> {
    if mysql_enabled || other_ready.await {
        Ok(())
    } else {
        Err("请先配置可用的 Jump 登录和测试环境绑定、为 MySQL 直连保存可用密码并启用连接、登录项目或日志 SCM，或登录 SQLPad 并选定只读连接".into())
    }
}

async fn enable_locked(
    app: &AppHandle,
    guard: &mut Access,
    startup_sessions: Option<crate::tray::SessionStatuses>,
) -> Result<Status> {
    if guard.exiting {
        return Err("工作台正在退出".into());
    }
    if guard.server.is_none() {
        let runtime = app.state::<Runtime>();
        install_exit_hook(app, &runtime)?;
        require_mcp_source(crate::mysql_direct::has_enabled(app), async {
            // Jump 就绪时可以单独启用，不需要探测生产工具的登录状态。
            if crate::jump::has_ready(app) {
                return true;
            }
            let db = app.state::<crate::sqlpad::Runtime>();
            if let Some(sessions) = &startup_sessions {
                // 启动只使用已验证且仍存在的会话，避免再次请求或触发旧 Cookie 恢复。
                return (sessions.sqlpad == Some(true) && db.ready().await)
                    || (sessions.log_scm == Some(true)
                        && app.state::<scm::LogRuntime>().has_live_session().await)
                    || (sessions.project_scm == Some(true)
                        && app.state::<scm::Runtime>().has_live_session().await);
            }
            let sql_ready = db.ready().await;
            let log_ready = if sql_ready && !app.state::<scm::LogRuntime>().has_live_session().await
            {
                false
            } else {
                app.state::<scm::LogRuntime>()
                    .status()
                    .await
                    .is_ok_and(|s| s.connected)
            };
            log_ready
                || sql_ready
                || app
                    .state::<scm::Runtime>()
                    .status()
                    .await
                    .is_ok_and(|s| s.connected)
        })
        .await?;
        let prefs = Preferences::load(&tasks::data_dir(&app)?)?;
        let handle = app.clone();
        let (service, lease) = tokio::sync::watch::channel(());
        let server = log_mcp::start_log_mcp(true, 0, move |name, args| {
            dispatch(handle.clone(), lease.clone(), name, args)
        })
        .await
        .ok()
        .flatten()
        .ok_or_else(|| "无法启动本机日志 MCP 服务".to_owned())?;
        server.set_match_limit(prefs.match_limit);
        guard.publish(server, &LocalStore)?;
        guard.service_lease = Some(service);
        guard.scan_all = prefs.scan_all;
        if startup_sessions.is_none() && !prefs.resume_service {
            if let Err(error) = Preferences::set_resume(&tasks::data_dir(app)?, true) {
                guard.revoke().await?;
                return Err(error);
            }
        }
    }
    Ok(status(guard.server.as_ref()))
}

#[tauri::command]
pub async fn log_mcp_token(app: AppHandle, window: WebviewWindow) -> Result<String> {
    ensure_backend_window(&window)?;
    let runtime = app.state::<Runtime>();
    let guard = runtime.0.lock().await;
    guard
        .server
        .as_ref()
        .map(|s| s.bearer_token().to_owned())
        .ok_or_else(|| "日志 MCP 未启用".into())
}

#[tauri::command]
pub async fn log_mcp_disable(app: AppHandle, window: WebviewWindow) -> Result<Status> {
    ensure_backend_window(&window)?;
    set_mcp_enabled(&app, false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_alone_can_start_mcp_without_probing_other_sources() {
        tauri::async_runtime::block_on(async {
            assert!(
                require_mcp_source(true, async { panic!("不应探测其他来源") })
                    .await
                    .is_ok()
            );
            assert!(require_mcp_source(false, async { true }).await.is_ok());
            assert!(require_mcp_source(false, async { false }).await.is_err());
        });
    }

    #[test]
    fn log_history_uses_the_authorized_catalog_name() {
        let catalog = vec![
            ("7".into(), "team/service".into()),
            ("9".into(), "other".into()),
        ];
        let names = BTreeSet::from(["service"]);
        assert_eq!(
            authorized_log_module(&catalog, &names, "7").unwrap(),
            Some("team/service")
        );
        assert!(authorized_log_module(&catalog, &names, "9").is_err());
    }

    #[test]
    fn quick_panel_mcp_rejects_other_windows_before_changing_state() {
        tauri::async_runtime::block_on(async {
            for label in ["main", "quick-panel-other", ""] {
                assert!(quick_panel_mcp_result(label, async {
                    panic!("非法窗口不能启停 MCP")
                })
                .await
                .is_err());
            }
        });
    }

    #[test]
    fn quick_panel_mcp_returns_only_enabled_and_redacts_service_errors() {
        tauri::async_runtime::block_on(async {
            for enabled in [true, false] {
                let change = async {
                    Ok(Status {
                        enabled,
                        endpoint: "private endpoint".into(),
                    })
                };
                assert_eq!(
                    quick_panel_mcp_result("quick-panel", change).await,
                    Ok(enabled)
                );
            }
            let error =
                quick_panel_mcp_result("quick-panel", async { Err("private details".into()) })
                    .await
                    .unwrap_err();
            assert!(!error.contains("private details"));
        });
    }

    #[test]
    fn old_service_cannot_dispatch_even_after_restart() {
        tauri::async_runtime::block_on(async {
            let (old, lease) = tokio::sync::watch::channel(());
            drop(old);
            let (_active, new_lease) = tokio::sync::watch::channel(());
            assert!(
                while_service_active(lease, async { panic!("停用服务不能执行") })
                    .await
                    .is_err()
            );
            assert!(while_service_active(new_lease, async { Ok(Value::Null) })
                .await
                .is_ok());
        });
    }

    #[test]
    fn stopping_service_cancels_in_flight_request() {
        tauri::async_runtime::block_on(async {
            let (service, lease) = tokio::sync::watch::channel(());
            let (entered, waiting) = tokio::sync::oneshot::channel();
            let (finish, pending) = tokio::sync::oneshot::channel::<()>();
            let call = tokio::spawn(while_service_active(lease, async move {
                entered.send(()).unwrap();
                pending.await.unwrap();
                Ok(Value::Null)
            }));
            waiting.await.unwrap();
            drop(service);
            assert!(call.await.unwrap().is_err());
            assert!(finish.send(()).is_err());
        });
    }

    #[test]
    fn cleanup_failure_stops_service_and_allows_retry() {
        use std::cell::Cell;
        struct MockStore {
            fail_clear: Cell<bool>,
            stored: Cell<bool>,
        }
        impl Store for MockStore {
            fn load(&self) -> Result<Record> {
                Err("not used".into())
            }
            fn save(&self, _: &Record) -> Result<()> {
                self.stored.set(true);
                Ok(())
            }
            fn clear(&self) -> Result<()> {
                if self.fail_clear.get() {
                    return Err("locked".into());
                }
                self.stored.set(false);
                Ok(())
            }
        }
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let store = MockStore {
                    fail_clear: Cell::new(true),
                    stored: Cell::new(false),
                };
                let mut access = Access::default();
                let server = log_mcp::start_log_mcp(true, 0, |_, _| async { Ok(Value::Null) })
                    .await
                    .unwrap()
                    .unwrap();
                let port = server.port();
                access.publish(server, &store).unwrap();
                assert!(access.stop(&store).await.is_err());
                assert!(access.server.is_none() && access.cleanup_pending && store.stored.get());
                assert!(
                    tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
                        .await
                        .is_err()
                );
                store.fail_clear.set(false);
                access.stop(&store).await.unwrap();
                assert!(!store.stored.get() && !access.cleanup_pending);
            });
    }

    #[test]
    fn scan_scope_respects_local_choice_and_client_cannot_expand_it() {
        use scm::prodlog::ScanTargets;
        assert!(matches!(
            scan_targets(false, &json!({})),
            Ok(ScanTargets::First)
        ));
        assert!(scan_targets(false, &json!({"allTargets":true})).is_err());
        assert!(matches!(
            scan_targets(Preferences::default().scan_all, &json!({})),
            Ok(ScanTargets::All)
        ));
        assert!(
            matches!(scan_targets(true, &json!({"targetId":"t1"})), Ok(ScanTargets::One(id)) if id == "t1")
        );
    }

    #[test]
    fn namespace_matching_never_overrides_an_exact_mapping() {
        let mut catalog = vec![
            ("1".into(), "alpha/sample".into()),
            ("2".into(), "beta/nested/sample".into()),
            ("3".into(), "alpha/sample-extra".into()),
        ];
        let names = BTreeSet::from(["sample"]);
        assert_eq!(resolve_ids(&catalog[..1], &names, None).unwrap(), ["1"]);
        assert_eq!(resolve_ids(&catalog, &names, None).unwrap(), ["1", "2"]);
        assert_eq!(resolve_ids(&catalog, &names, Some("2")).unwrap(), ["2"]);
        assert!(resolve_ids(&catalog, &BTreeSet::from(["alpha/sample"]), Some("2")).is_err());
        catalog.push(("4".into(), "sample".into()));
        assert_eq!(resolve_ids(&catalog, &names, None).unwrap(), ["4"]);
        assert!(resolve_ids(&catalog, &names, Some("1")).is_err());
        assert_eq!(
            resolve_ids(&catalog, &BTreeSet::from(["sample", "alpha/sample"]), None).unwrap(),
            ["1", "4"]
        );
    }

    #[test]
    fn resolution_requires_exact_configured_repository_and_disambiguates() {
        let catalog = vec![
            ("7".into(), "other".into()),
            ("12".into(), "example".into()),
            ("27".into(), "example".into()),
        ];
        let names = BTreeSet::from(["example"]);
        assert_eq!(
            resolve_ids(&catalog, &names, None).unwrap(),
            vec!["12", "27"]
        );
        assert_eq!(
            resolve_ids(&catalog, &names, Some("27")).unwrap(),
            vec!["27"]
        );
        // 相同数字在日志站点属于另一个模块，不能因后端 SCM 中曾配置此数字而授权。
        assert!(resolve_ids(&catalog, &names, Some("7")).is_err());
        assert!(resolve_ids(&catalog, &BTreeSet::from(["exam"]), None).is_err());
    }
}
