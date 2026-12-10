mod accessibility;
mod ai;
mod app_identity;
mod backend_git;
mod backup;
mod build_history;
mod config;
mod environment;
mod git;
mod global_shortcut;
mod hbuilder_owner;
mod jump;
mod local_credentials;
mod log_access;
pub mod log_bridge;
mod log_mcp;
mod manifest;
mod mcp_clients;
mod mysql_direct;
mod nvm;
mod paths;
#[path = "log_access/project_git.rs"]
mod project_git;
mod scm;
mod scm_deploy;
mod scm_deploy_history;
mod scm_execution_history;
mod sqlpad;
mod system_tools;
mod task_notification;
mod tasks;
mod terminal_launch;
mod tray;
mod tray_geometry;
#[cfg(target_os = "macos")]
mod tray_panel;
mod uniapp_scripts;
mod updater;
#[cfg(windows)]
mod windows_job;
#[cfg(any(windows, test))]
mod windows_terminal;
use config::{Action, AppConfig, Project, Result, Settings};
use serde::Serialize;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
use std::{
    collections::HashMap,
    fs,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
};
use tauri::{AppHandle, Emitter, Manager};
#[derive(Default)]
struct StartupLogs(Mutex<Vec<String>>);
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Tool {
    name: String,
    path: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Tools {
    hbuilderx_path: String,
    terminals: Vec<Tool>,
    jdks: Vec<Tool>,
}
#[tauri::command]
fn load_config(app: AppHandle) -> Result<AppConfig> {
    tasks::load(&app)
}
#[derive(Default)]
struct ShortcutPreference {
    saved: String,
    active: String,
}

impl ShortcutPreference {
    fn persist(
        &mut self,
        requested: &str,
        mut bind: impl FnMut(&str) -> Result<()>,
        write: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        // 若启动时默认键已被占用，保存无关项目设置仍应成功。
        if requested == self.saved {
            return write();
        }
        bind(requested)?;
        if let Err(error) = write() {
            if let Err(rollback) = bind(&self.active) {
                self.active = requested.into();
                return Err(format!("{error}；恢复原快捷键失败：{rollback}"));
            }
            return Err(error);
        }
        self.saved = requested.into();
        self.active = requested.into();
        Ok(())
    }
}

#[tauri::command]
fn set_shortcut_recording(window: tauri::WebviewWindow, recording: bool) -> Result<()> {
    ensure_backend_window(&window)?;
    global_shortcut::set_recording(recording);
    Ok(())
}

#[tauri::command]
async fn save_config(app: AppHandle, config: AppConfig) -> Result<()> {
    let text = config::serialize(&config)?;
    let path = tasks::config_path(&app)?;
    app.state::<Mutex<ShortcutPreference>>()
        .lock()
        .map_err(|_| "快捷键设置不可用")?
        .persist(
            &config.settings.global_shortcut,
            |binding| global_shortcut::rebind(&app, binding),
            || config::atomic_write(&path, &text),
        )?;
    // 文件已保存，通知失败不能将成功写入误报为保存失败。
    let _ = app.emit("config-updated", ());
    Ok(())
}
#[tauri::command]
fn read_manifest(project: Project) -> Result<manifest::ManifestInfo> {
    manifest::info(
        &fs::read_to_string(config::manifest_path(&project)?).map_err(|e| e.to_string())?,
    )
}
#[derive(Serialize)]
struct PackageScript {
    name: String,
    command: String,
}
fn package_scripts(root: &Path) -> Result<Vec<PackageScript>> {
    let text = fs::read_to_string(root.join("package.json"))
        .map_err(|e| format!("无法读取 package.json: {e}"))?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let Some(scripts) = value.get("scripts") else {
        return Ok(vec![]);
    };
    let scripts = scripts
        .as_object()
        .ok_or("package.json scripts 必须为对象")?;
    let manager = if root.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if root.join("yarn.lock").is_file() {
        "yarn"
    } else {
        "npm"
    };
    let mut result = vec![];
    for (name, source) in scripts {
        if !source.is_string() || name.is_empty() || name.contains('\0') {
            return Err("package.json scripts 名称或命令无效".into());
        }
        // 脚本名作为 shell 数据安全引用，发现脚本时绝不执行内容。
        let quoted = if cfg!(windows) {
            format!("'{}'", name.replace('\'', "''"))
        } else {
            format!("'{}'", name.replace('\'', "'\\''"))
        };
        // Windows 使用工具官方 .cmd 入口，不依赖 PowerShell 脚本执行策略。
        let manager = if cfg!(windows) {
            format!("{manager}.cmd")
        } else {
            manager.to_owned()
        };
        result.push(PackageScript {
            name: name.clone(),
            command: format!("{manager} run {quoted}"),
        });
    }
    Ok(result)
}
#[tauri::command]
fn read_package_scripts(project: Project) -> Result<Vec<PackageScript>> {
    package_scripts(Path::new(&project.path))
}
#[tauri::command]
fn read_uniapp_scripts(project: Project) -> Result<Vec<uniapp_scripts::UniappScript>> {
    uniapp_scripts::read(Path::new(&project.path))
}
#[tauri::command]
async fn read_git_branch(path: String) -> Result<String> {
    tauri::async_runtime::spawn_blocking(move || git::read_branch(Path::new(&path)))
        .await
        .map_err(|e| e.to_string())?
}
fn ensure_backend_window(window: &tauri::WebviewWindow) -> Result<()> {
    if window.label() != "main" {
        return Err("请在 DevDock 主窗口操作后端项目和 SCM".into());
    }
    Ok(())
}
#[tauri::command]
async fn scan_backend_children(parent_path: String) -> Result<Vec<backend_git::Candidate>> {
    tauri::async_runtime::spawn_blocking(move || backend_git::scan(parent_path))
        .await
        .map_err(|_| "扫描子项目任务异常".to_owned())?
}
#[tauri::command]
async fn backend_repository_statuses(
    repositories: Vec<backend_git::Repository>,
) -> Result<Vec<backend_git::RepositoryStatus>> {
    tauri::async_runtime::spawn_blocking(move || backend_git::statuses(repositories))
        .await
        .map_err(|_| "读取子仓库状态任务异常".to_owned())
}
#[tauri::command]
async fn backend_repository_remote_urls(
    repositories: Vec<backend_git::Repository>,
) -> Result<HashMap<String, String>> {
    tauri::async_runtime::spawn_blocking(move || backend_git::repository_remote_urls(repositories))
        .await
        .map_err(|_| "读取子仓库远端地址任务异常".to_owned())
}
#[tauri::command]
async fn prepare_backend_git(
    app: AppHandle,
    window: tauri::WebviewWindow,
    project_id: String,
    repositories: Vec<backend_git::Repository>,
    operation: String,
    push: bool,
    keep_test_pom: Option<bool>,
) -> Result<backend_git::Plan> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        backend_git::prepare(
            &app,
            project_id,
            repositories,
            operation,
            push,
            keep_test_pom.unwrap_or(false),
        )
    })
    .await
    .map_err(|_| "Git 预检任务异常".to_owned())?
}
#[tauri::command]
async fn prepare_remaining_backend_git(
    app: AppHandle,
    window: tauri::WebviewWindow,
    plan_id: String,
) -> Result<backend_git::Plan> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || backend_git::prepare_remaining(&app, plan_id))
        .await
        .map_err(|_| "Git 续跑预检任务异常".to_owned())?
}
#[tauri::command]
async fn execute_backend_git(
    app: AppHandle,
    window: tauri::WebviewWindow,
    plan_id: String,
) -> Result<String> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || backend_git::execute(app, plan_id))
        .await
        .map_err(|_| "Git 执行启动异常".to_owned())?
}
#[tauri::command]
fn backend_git_state(app: AppHandle, plan_id: String) -> Result<backend_git::OperationState> {
    backend_git::state(&app, plan_id)
}
#[tauri::command]
async fn backend_git_operations(
    app: AppHandle,
    project_id: String,
) -> Result<Vec<backend_git::OperationState>> {
    tauri::async_runtime::spawn_blocking(move || backend_git::list_operations(&app, project_id))
        .await
        .map_err(|_| "读取 Git 操作记录异常".to_owned())?
}
#[tauri::command]
async fn clear_backend_git_operations(
    app: AppHandle,
    window: tauri::WebviewWindow,
    project_id: String,
    selected_plan_id: Option<String>,
) -> Result<Vec<String>> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        backend_git::clear_operations(&app, project_id, selected_plan_id)
    })
    .await
    .map_err(|_| "清除 Git 操作记录异常".to_owned())?
}
#[tauri::command]
async fn open_backend_worktree_in_idea(
    app: AppHandle,
    window: tauri::WebviewWindow,
    plan_id: String,
    repo_id: String,
) -> Result<()> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        backend_git::open_worktree_in_idea(&app, plan_id, repo_id)
    })
    .await
    .map_err(|_| "在 IntelliJ IDEA 中打开工作区任务异常".to_owned())?
}
#[tauri::command]
async fn open_backend_worktree_in_webstorm(
    app: AppHandle,
    window: tauri::WebviewWindow,
    plan_id: String,
    repo_id: String,
) -> Result<()> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        backend_git::open_worktree_in_webstorm(&app, plan_id, repo_id)
    })
    .await
    .map_err(|_| "在 WebStorm 中打开工作区任务异常".to_owned())?
}
#[tauri::command]
async fn complete_backend_git(
    app: AppHandle,
    window: tauri::WebviewWindow,
    plan_id: String,
    repo_id: String,
) -> Result<()> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || backend_git::complete(&app, plan_id, repo_id))
        .await
        .map_err(|_| "完成合并处理任务异常".to_owned())?
}
#[tauri::command]
async fn abort_backend_git(
    app: AppHandle,
    window: tauri::WebviewWindow,
    plan_id: String,
    repo_id: String,
) -> Result<()> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || backend_git::abort(&app, plan_id, repo_id))
        .await
        .map_err(|_| "中止合并任务异常".to_owned())?
}
#[tauri::command]
async fn resolve_backend_pom_conflict(
    app: AppHandle,
    window: tauri::WebviewWindow,
    plan_id: String,
    repo_id: String,
    side: backend_git::PomSide,
) -> Result<()> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        backend_git::resolve_pom(&app, plan_id, repo_id, side)
    })
    .await
    .map_err(|_| "处理 POM 冲突任务异常".to_owned())?
}
#[tauri::command]
async fn resolve_backend_pom_blocks(
    app: AppHandle,
    window: tauri::WebviewWindow,
    plan_id: String,
    repo_id: String,
    choices: Vec<backend_git::PomBlockChoice>,
) -> Result<()> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        backend_git::resolve_pom_blocks(&app, plan_id, repo_id, choices)
    })
    .await
    .map_err(|_| "处理 POM 冲突块任务异常".to_owned())?
}
#[tauri::command]
async fn scm_status(app: AppHandle, window: tauri::WebviewWindow) -> Result<scm::Status> {
    ensure_backend_window(&window)?;
    scm::status(&app).await
}
#[tauri::command]
async fn scm_login(
    app: AppHandle,
    window: tauri::WebviewWindow,
    base_url: String,
    username: String,
    password: String,
    remember: bool,
) -> Result<scm::Status> {
    ensure_backend_window(&window)?;
    // 后端 SCM 不持有日志身份；日志账号的更换由 log_scm_login 单独撤销授权。
    scm::login(&app, base_url, username, password, remember).await
}
#[tauri::command]
async fn scm_logout(app: AppHandle, window: tauri::WebviewWindow) -> Result<scm::Status> {
    ensure_backend_window(&window)?;
    scm::logout(&app).await
}
#[tauri::command]
async fn log_scm_status(app: AppHandle, window: tauri::WebviewWindow) -> Result<scm::Status> {
    ensure_backend_window(&window)?;
    app.state::<scm::LogRuntime>().status().await
}
#[tauri::command]
async fn log_scm_login(
    app: AppHandle,
    window: tauri::WebviewWindow,
    base_url: String,
    username: String,
    password: String,
    remember: bool,
) -> Result<scm::Status> {
    ensure_backend_window(&window)?;
    // 先停止使用旧日志身份的服务，整个切换期间不允许另一请求重新启用。
    let runtime = app.state::<log_access::Runtime>();
    let mut access = runtime.0.lock().await;
    access.disable_and_forget(&app).await?;
    app.state::<scm::LogRuntime>()
        .login(base_url, username, password, remember)
        .await
}
#[tauri::command]
async fn log_scm_logout(app: AppHandle, window: tauri::WebviewWindow) -> Result<scm::Status> {
    ensure_backend_window(&window)?;
    let runtime = app.state::<log_access::Runtime>();
    let mut access = runtime.0.lock().await;
    let revoked = access.disable_and_forget(&app).await;
    // 即使系统未能清理已失效的桥记录，仍应尽力清理日志 SCM 凭据。
    let result = app.state::<scm::LogRuntime>().logout().await;
    revoked?;
    result
}
#[tauri::command]
async fn scm_projects(
    app: AppHandle,
    window: tauri::WebviewWindow,
    project_name: Option<String>,
) -> Result<Vec<scm::ScmProject>> {
    ensure_backend_window(&window)?;
    scm::projects(&app, project_name.as_deref()).await
}
#[tauri::command]
async fn scm_create_project_options(
    app: AppHandle,
    window: tauri::WebviewWindow,
) -> Result<scm::project_create::CreateOptions> {
    ensure_backend_window(&window)?;
    app.state::<scm::Runtime>().create_options().await
}
#[tauri::command]
async fn scm_create_project(
    app: AppHandle,
    window: tauri::WebviewWindow,
    input: scm::project_create::CreateInput,
    authors: Option<Vec<String>>,
) -> Result<String> {
    ensure_backend_window(&window)?;
    let module_count = input.module_count();
    let mut audit = Default::default();
    let result = app
        .state::<scm::Runtime>()
        .create_audited(input, authors, &mut audit)
        .await;
    log_access::record_desktop_project(
        &app,
        "create",
        result.as_deref().ok(),
        None,
        Some(module_count),
        audit,
        &result,
    );
    result
}
#[tauri::command]
async fn scm_edit_project_options(
    app: AppHandle,
    window: tauri::WebviewWindow,
    project_id: String,
) -> Result<scm::project_create::edit::EditOptions> {
    ensure_backend_window(&window)?;
    app.state::<scm::Runtime>().edit_options(project_id).await
}
#[tauri::command]
async fn scm_update_project(
    app: AppHandle,
    window: tauri::WebviewWindow,
    project_id: String,
    input: scm::project_create::CreateInput,
    authors: Vec<String>,
    revision: String,
) -> Result<()> {
    ensure_backend_window(&window)?;
    let module_count = input.module_count();
    let mut audit = Default::default();
    let result = app
        .state::<scm::Runtime>()
        .update_audited(project_id.clone(), input, authors, revision, &mut audit)
        .await;
    log_access::record_desktop_project(
        &app,
        "update",
        Some(&project_id),
        None,
        Some(module_count),
        audit,
        &result,
    );
    result
}
#[tauri::command]
async fn scm_remove_project_module(
    app: AppHandle,
    window: tauri::WebviewWindow,
    project_id: String,
    module_id: String,
    revision: String,
) -> Result<String> {
    ensure_backend_window(&window)?;
    let mut audit = Default::default();
    let result = app
        .state::<scm::Runtime>()
        .remove_module_audited(project_id.clone(), module_id.clone(), revision, &mut audit)
        .await;
    log_access::record_desktop_project(
        &app,
        "removeModule",
        Some(&project_id),
        Some(&module_id),
        None,
        audit,
        &result,
    );
    result
}
#[tauri::command]
async fn scm_project_modules(
    app: AppHandle,
    window: tauri::WebviewWindow,
    project_id: String,
    module_filter: Option<Vec<scm::ModuleFilter>>,
) -> Result<Vec<scm::ScmModule>> {
    ensure_backend_window(&window)?;
    app.state::<scm::Runtime>()
        .scoped_project_modules(project_id, module_filter)
        .await
}
#[tauri::command]
async fn scm_deploy_modules(
    app: AppHandle,
    window: tauri::WebviewWindow,
    project_id: String,
) -> Result<Vec<scm::deployment::DeployModule>> {
    ensure_backend_window(&window)?;
    scm::deployment::discover(&app.state::<scm::Runtime>(), &project_id).await
}
#[tauri::command]
async fn scm_deploy_prepare(
    app: AppHandle,
    window: tauri::WebviewWindow,
    project_id: String,
    batches: Vec<Vec<scm_deploy::Selection>>,
) -> Result<scm_deploy::Prepared> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || scm_deploy::prepare(&app, project_id, batches))
        .await
        .map_err(|_| "部署预检异常")?
}
#[tauri::command]
fn scm_deploy_execute(
    app: AppHandle,
    window: tauri::WebviewWindow,
    plan_id: String,
) -> Result<String> {
    ensure_backend_window(&window)?;
    scm_deploy::execute(&app, plan_id)
}
#[tauri::command]
fn scm_deploy_status(
    app: AppHandle,
    window: tauri::WebviewWindow,
    task_id: String,
) -> Result<scm_deploy::Status> {
    ensure_backend_window(&window)?;
    scm_deploy::status(&app, task_id)
}
#[tauri::command]
fn scm_deploy_refresh_logs(
    app: AppHandle,
    window: tauri::WebviewWindow,
    task_id: String,
) -> Result<()> {
    ensure_backend_window(&window)?;
    scm_deploy::refresh_logs(&app, &task_id)
}
#[tauri::command]
fn scm_deploy_history(
    window: tauri::WebviewWindow,
    history: tauri::State<'_, Arc<scm_deploy_history::Store>>,
) -> Result<Vec<scm_deploy_history::Record>> {
    ensure_backend_window(&window)?;
    history.list()
}
#[tauri::command]
fn scm_deploy_cancel(
    app: AppHandle,
    window: tauri::WebviewWindow,
    task_id: String,
) -> Result<scm_deploy::Status> {
    ensure_backend_window(&window)?;
    scm_deploy::cancel(&app, &task_id)
}
#[tauri::command]
fn scm_deploy_latest(
    app: AppHandle,
    window: tauri::WebviewWindow,
    project_id: String,
) -> Result<Option<String>> {
    ensure_backend_window(&window)?;
    Ok(scm_deploy::latest(&app, &project_id))
}
#[tauri::command]
fn scm_deploy_confirm(
    app: AppHandle,
    window: tauri::WebviewWindow,
    task_id: String,
    module_name: String,
    success: bool,
) -> Result<()> {
    ensure_backend_window(&window)?;
    scm_deploy::confirm(&app, &task_id, &module_name, success)
}
#[tauri::command]
fn scm_deploy_retry(
    app: AppHandle,
    window: tauri::WebviewWindow,
    task_id: String,
    module_name: String,
) -> Result<()> {
    ensure_backend_window(&window)?;
    scm_deploy::retry(&app, &task_id, &module_name)
}
#[tauri::command]
async fn scm_export_task_log(
    app: AppHandle,
    window: tauri::WebviewWindow,
    task_id: String,
    module_name: String,
    stage: String,
) -> Result<scm_deploy::Export> {
    ensure_backend_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        scm_deploy::export_log(&app, task_id, module_name, stage)
    })
    .await
    .map_err(|_| "导出日志任务异常")?
}
#[tauri::command]
fn scm_deploy_open_log(
    app: AppHandle,
    window: tauri::WebviewWindow,
    task_id: String,
    module_name: String,
    stage: String,
) -> Result<()> {
    ensure_backend_window(&window)?;
    scm_deploy::open_log(&app, task_id, module_name, stage)
}
#[tauri::command]
async fn check_environment(
    project: Project,
    settings: Settings,
) -> Result<environment::EnvironmentReport> {
    tauri::async_runtime::spawn_blocking(move || environment::check(&project, &settings))
        .await
        .map_err(|error| format!("环境体检任务异常：{error}"))?
}
#[tauri::command]
fn request_accessibility_permission(window: tauri::WebviewWindow) -> Result<bool> {
    if window.label() != "main" {
        return Err("请在 DevDock 主窗口请求辅助功能授权".into());
    }
    accessibility::request_authorization()
}
#[tauri::command]
async fn get_build_history_settings(app: AppHandle) -> Result<build_history::HistorySettings> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<build_history::Store>()
            .settings(&tasks::data_dir(&app)?)
    })
    .await
    .map_err(|error| format!("读取历史保留设置任务异常：{error}"))?
}
#[tauri::command]
async fn save_build_history_settings(
    app: AppHandle,
    retention_limit: u32,
) -> Result<build_history::SettingsUpdate> {
    tauri::async_runtime::spawn_blocking(move || {
        let result = app
            .state::<build_history::Store>()
            .set_retention_limit(&tasks::data_dir(&app)?, retention_limit)?;
        // 空项目标识表示保留策略影响所有项目，通知当前历史页重新加载。
        let _ = app.emit("build-history-updated", "");
        Ok(result)
    })
    .await
    .map_err(|error| format!("保存历史保留设置任务异常：{error}"))?
}
#[tauri::command]
async fn list_build_history(
    app: AppHandle,
    project_id: String,
) -> Result<Vec<build_history::BuildRecord>> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<build_history::Store>()
            .list(&tasks::data_dir(&app)?, Some(&project_id))
    })
    .await
    .map_err(|error| format!("读取构建历史任务异常：{error}"))?
}
#[tauri::command]
async fn delete_build_history(app: AppHandle, project_id: String, id: String) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let directory = tasks::data_dir(&app)?;
        let store = app.state::<build_history::Store>();
        if !store
            .list(&directory, Some(&project_id))?
            .iter()
            .any(|record| record.id == id)
        {
            return Err("当前项目中没有该构建记录".into());
        }
        // 仅移除元数据；实际构建产物始终保留。
        store.delete(&directory, &id)?;
        let _ = app.emit("build-history-updated", &project_id);
        Ok(())
    })
    .await
    .map_err(|error| format!("移除构建记录任务异常：{error}"))?
}
#[tauri::command]
fn read_backup(path: String) -> Result<backup::Document> {
    backup::Document::read(Path::new(&path))
}
#[tauri::command]
async fn write_backup(
    app: AppHandle,
    window: tauri::WebviewWindow,
    path: String,
    config: AppConfig,
) -> Result<()> {
    ensure_backend_window(&window)?;
    let connections = backup::Connections::collect(&app).await?;
    backup::Document::write(Path::new(&path), config, Some(connections))
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum BackupMode {
    Merge,
    Replace,
}

#[tauri::command]
async fn apply_backup(
    app: AppHandle,
    window: tauri::WebviewWindow,
    config: AppConfig,
    connections: Option<backup::Connections>,
    mode: BackupMode,
) -> Result<()> {
    ensure_backend_window(&window)?;
    let config = config.validate()?;
    if let Some(connections) = connections {
        connections
            .restore(&app, matches!(mode, BackupMode::Replace))
            .await?;
        return save_config(app, config)
            .await
            .map_err(|e| format!("连接部分已处理，但工作台配置保存失败：{e}"));
    }
    save_config(app, config).await
}
fn path_open_command(path: &Path) -> Result<Command> {
    let resolved = fs::canonicalize(path)
        .map_err(|e| format!("路径不存在或无法访问（{}）: {e}", path.display()))?;
    // 产物文件只在文件管理器中选中，目录正常打开，不启动产物的关联应用。
    system_tools::open_command(&resolved, resolved.is_file(), std::env::consts::OS)
}
#[tauri::command]
async fn open_path(path: String) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut command = path_open_command(Path::new(&path))?;
        #[cfg(windows)]
        {
            // Explorer 可能复用已有进程，启动成功后无需等待其退出码。
            command
                .spawn()
                .map_err(|e| format!("无法打开资源管理器: {e}"))?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let output = command.output().map_err(|e| e.to_string())?;
            if output.status.success() {
                Ok(())
            } else {
                Err(format!(
                    "打开目录或定位文件失败: {} {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ))
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
fn detect_node_versions(
    manager: Option<String>,
    dir: Option<String>,
) -> Result<Vec<nvm::NodeVersion>> {
    nvm::detect_versions(manager.as_deref(), dir.as_deref())
}
#[tauri::command]
fn detect_tools() -> Result<Tools> {
    #[cfg(windows)]
    {
        Ok(system_tools::windows_tools())
    }
    #[cfg(target_os = "macos")]
    {
        detect_macos_tools()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err("当前系统暂不支持自动检测开发工具".into())
    }
}
#[cfg(target_os = "macos")]
fn detect_macos_tools() -> Result<Tools> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut terminals = vec![];
    let system_terminal = "/System/Applications/Utilities/Terminal.app";
    if Path::new(system_terminal).is_dir() {
        terminals.push(Tool {
            name: "Terminal".into(),
            path: system_terminal.into(),
        });
    }
    // 系统与用户安装目录使用同一份支持列表，名称与实际 .app 包名分开。
    for directory in [
        PathBuf::from("/Applications"),
        Path::new(&home).join("Applications"),
    ] {
        for (name, bundle) in [
            ("Ghostty", "Ghostty.app"),
            ("iTerm2", "iTerm.app"),
            ("iTerm2", "iTerm2.app"),
            ("WezTerm", "WezTerm.app"),
            ("Kitty", "kitty.app"),
            ("Alacritty", "Alacritty.app"),
            ("Warp", "Warp.app"),
            ("Tabby", "Tabby.app"),
            ("cmux", "cmux.app"),
        ] {
            let path = directory.join(bundle);
            if path.is_dir() {
                terminals.push(Tool {
                    name: name.into(),
                    path: path.to_string_lossy().into(),
                });
            }
        }
    }
    let mut jdks = vec![];
    for dir in [
        PathBuf::from("/Library/Java/JavaVirtualMachines"),
        Path::new(&home).join("Library/Java/JavaVirtualMachines"),
    ] {
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path().join("Contents/Home");
                if p.join("bin/java").exists() {
                    jdks.push(Tool {
                        name: e.file_name().to_string_lossy().into(),
                        path: p.to_string_lossy().into(),
                    })
                }
            }
        }
    }
    let hbuilderx_path = [
        PathBuf::from("/Applications/HBuilderX.app"),
        Path::new(&home).join("Applications/HBuilderX.app"),
    ]
    .into_iter()
    .find(|p| p.exists())
    .map(|p| p.to_string_lossy().into())
    .unwrap_or_default();
    Ok(Tools {
        hbuilderx_path,
        terminals,
        jdks,
    })
}
#[tauri::command]
fn start_build(
    app: AppHandle,
    project: Project,
    mode: String,
    version_name: String,
    version_code: String,
) -> Result<String> {
    tasks::build(app, project, mode, version_name, version_code)
}
#[tauri::command]
fn run_action(
    app: AppHandle,
    project: Project,
    action: Action,
    settings: Settings,
) -> Result<String> {
    // 不把环境变量和激活前缀写进标题；过滤控制字符，避免干扰终端标题序列。
    let title = format!("{} · {}", project.name, action.command.trim())
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    tasks::action_with_title(app, project, action, settings, Some(title))
}
#[tauri::command]
fn open_project_terminal(
    app: AppHandle,
    project: Project,
    tool_id: Option<String>,
) -> Result<String> {
    // 从持久化配置选择工具；未选择工具时仅打开项目终端。
    let settings = tasks::load(&app)?.settings;
    let (project, action) = ai::prepare_action(&project, &settings, tool_id.as_deref())?;
    tasks::action(app, project, action, settings)
}
#[tauri::command]
fn open_project_command(app: AppHandle, project: Project) -> Result<String> {
    // 仅使用快照中的 ID，偏好和项目路径均以当前持久化配置为准。
    let config = tasks::load(&app)?;
    let (project, action) = ai::prepare_saved_action(&config, &project.id)?;
    tasks::action(app, project, action, config.settings)
}
#[tauri::command]
fn cancel_task(app: AppHandle, task_id: String) -> Result<()> {
    tasks::cancel(&app, &task_id)
}
#[tauri::command]
fn recover_pending(app: AppHandle) -> Result<Vec<String>> {
    let mut logs = tasks::recover(&app)?;
    logs.splice(0..0, app.state::<StartupLogs>().0.lock().unwrap().drain(..));
    Ok(logs)
}
#[tauri::command]
async fn list_menus(app: AppHandle, hbuilderx_path: String) -> Result<Vec<Vec<String>>> {
    tasks::mac_only()?;
    if !hbuilderx_path.is_empty() && !Path::new(&hbuilderx_path).is_dir() {
        return Err("HBuilderX 路径不存在".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut permission_prompt = accessibility::PermissionPrompt::default();
        permission_prompt.ensure()?;
        let runtime = app.state::<tasks::Runtime>();
        if runtime.busy.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err("HBuilderX 正忙".into());
        }
        let result = (|| {
            let script = tasks::scripts(&app)?.join("hbuilderx.applescript");
            let mut child = Command::new("/usr/bin/osascript")
                .arg(script)
                .arg("list")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            // 并发读取输出管道，避免菜单树过大时填满缓冲区而阻塞。
            let stdout = child.stdout.take().unwrap();
            let stderr = child.stderr.take().unwrap();
            let reader = std::thread::spawn(move || {
                use std::io::Read;
                let mut s = String::new();
                let _ = std::io::BufReader::new(stdout).read_to_string(&mut s);
                s
            });
            let errors = std::thread::spawn(move || {
                use std::io::Read;
                let mut s = String::new();
                let _ = std::io::BufReader::new(stderr).read_to_string(&mut s);
                s
            });
            let start = std::time::Instant::now();
            let status = loop {
                if start.elapsed().as_secs() > 20 {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    let _ = errors.join();
                    return Err("读取菜单超时，请检查辅助功能权限".into());
                }
                if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                    break s;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            };
            let out = reader.join().map_err(|_| "读取菜单失败")?;
            let err = errors.join().map_err(|_| "读取菜单错误失败")?;
            if !status.success() {
                if accessibility::is_denied(&err) {
                    return Err(permission_prompt.denied());
                }
                return Err(err);
            }
            Ok(out
                .lines()
                .filter(|s| !s.is_empty())
                .map(|line| line.split('\u{1f}').map(str::to_owned).collect())
                .collect())
        })();
        runtime
            .busy
            .store(false, std::sync::atomic::Ordering::SeqCst);
        result
    })
    .await
    .map_err(|e| e.to_string())?
}
#[cfg(test)]
mod package_tests {
    use super::*;
    #[test]
    fn global_shortcut_preserves_binding_and_file_on_failure() {
        let mut pref = ShortcutPreference {
            saved: "Control+B".into(),
            active: "Control+B".into(),
        };
        let err = pref.persist(
            "Control+D",
            |_| Err("已占用".into()),
            || panic!("注册失败时不能写盘"),
        );
        assert!(err.is_err());
        let mut calls = Vec::new();
        assert!(pref
            .persist(
                "Control+D",
                |key| {
                    calls.push(key.to_string());
                    Ok(())
                },
                || Err("写盘失败".into())
            )
            .is_err());
        assert_eq!(calls, ["Control+D", "Control+B"]);
        assert_eq!(pref.saved, "Control+B");
        pref.persist("", |_| Ok(()), || Ok(())).unwrap();
        assert!(pref.saved.is_empty() && pref.active.is_empty());
    }
    #[test]
    fn global_shortcut_unavailable_at_startup_does_not_block_project_saves() {
        let mut pref = ShortcutPreference {
            saved: global_shortcut::DEFAULT_SHORTCUT.into(),
            active: String::new(),
        };
        pref.persist(
            global_shortcut::DEFAULT_SHORTCUT,
            |_| panic!("不重复抢占"),
            || Ok(()),
        )
        .unwrap();
    }
    // 使用同一读写实现覆盖无连接段的旧版备份，不依赖桌面运行时。
    fn write_backup(path: String, config: AppConfig) -> Result<()> {
        backup::Document::write(Path::new(&path), config, None)
    }
    fn read_backup(path: String) -> Result<AppConfig> {
        super::read_backup(path).map(backup::Document::into_config)
    }
    #[test]
    fn ai_tools_are_exported_and_imported_with_commands_and_enabled_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("ai-backup.json")
            .to_str()
            .unwrap()
            .to_owned();
        let mut config = AppConfig::default();
        config.settings.ai_tools = vec![
            config::AiTool {
                id: "custom".into(),
                name: "自定义助手".into(),
                command: "custom-ai --profile 'local work'".into(),
                enabled: true,
            },
            config::AiTool {
                id: "disabled".into(),
                name: "停用助手".into(),
                command: "other-ai".into(),
                enabled: false,
            },
        ];
        write_backup(path.clone(), config.clone()).unwrap();
        let exported: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            exported["settings"]["aiTools"],
            serde_json::to_value(&config.settings.ai_tools).unwrap()
        );
        let restored = read_backup(path).unwrap();
        assert_eq!(
            serde_json::to_value(restored).unwrap(),
            serde_json::to_value(config).unwrap()
        );
    }
    #[test]
    fn legacy_backup_roundtrip_merges_platforms_and_preserves_every_action() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.json").to_str().unwrap().to_owned();
        let legacy = serde_json::json!({"schemaVersion":1,"projects":[{
            "id":"uni","name":"旧项目","type":"uniapp","path":"/tmp/backup-platform",
            "platforms":["weixin","dingtalk"],"manifestPath":"","androidAppId":"","iosAppId":"",
            "androidProjectPath":"","androidModule":"","jdkPath":"","gradleTask":"","outputDir":"",
            "syncMainVersion":false,"terminal":"Terminal","commands":[
                {"id":"wx","name":"微信原名","platform":"weixin","kind":"menu","menuPath":["运行","微信/开发"],"command":"kept"},
                {"id":"ding","name":"钉钉原名","platform":"dingtalk","kind":"menu","menuPath":["发行","自定义发行","钉钉生产"],"command":""}
            ]}],"settings":{"hbuilderxPath":"","terminal":"Terminal","jdkPath":""}});
        fs::write(&path, legacy.to_string()).unwrap();
        let imported = read_backup(path.clone()).unwrap();
        assert_eq!(imported.projects[0].platforms, ["miniapp"]);
        // 直接传入旧对象，覆盖绕过 parse 的保存/导出调用。
        write_backup(
            path.clone(),
            serde_json::from_value(legacy.clone()).unwrap(),
        )
        .unwrap();
        let exported: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(exported["schemaVersion"], 1);
        assert_eq!(
            exported["projects"][0]["platforms"],
            serde_json::json!(["miniapp"])
        );
        let mut expected = legacy["projects"][0]["commands"].clone();
        for action in expected.as_array_mut().unwrap() {
            action["platform"] = "miniapp".into();
            action["envVars"] = "".into();
        }
        assert_eq!(exported["projects"][0]["commands"], expected);
        assert_eq!(
            serde_json::to_value(read_backup(path.clone()).unwrap()).unwrap(),
            exported
        );
        let before = fs::read(&path).unwrap();
        let mut invalid = imported;
        invalid.projects[0].platforms = vec!["miniapp".into(), "miniapp".into()];
        assert!(write_backup(path.clone(), invalid).is_err());
        assert_eq!(fs::read(path).unwrap(), before);
    }

    #[test]
    fn node_backup_import_defaults_and_selection_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("node-backup.json")
            .to_str()
            .unwrap()
            .to_owned();
        let legacy = serde_json::json!({"schemaVersion":1,"projects":[{"id":"node","name":"Node","type":"nodejs","path":"/tmp/node-project","platforms":["pc"],"manifestPath":"","androidAppId":"","iosAppId":"","androidProjectPath":"","androidModule":"","jdkPath":"","gradleTask":"","outputDir":"","syncMainVersion":false,"terminal":"Terminal","commands":[]}],"settings":{"hbuilderxPath":"","terminal":"Terminal","jdkPath":""}});
        fs::write(&path, legacy.to_string()).unwrap();
        let mut config = read_backup(path.clone()).unwrap();
        assert!(config.projects[0].node_version.is_empty());
        assert!(config.projects[0].nvm_dir.is_empty());
        assert!(config.settings.default_ai_tool_id.is_empty());
        assert!(config.projects[0].ai_tool_id.is_empty());
        // 备份保留已删除或停用工具的引用，不强制其存在。
        config.settings.default_ai_tool_id = "removed-global".into();
        config.projects[0].ai_tool_id = "removed-project".into();
        config.projects[0].node_version = "v22.10.0".into();
        config.projects[0].nvm_dir = "/portable backup/nvm's data".into();
        write_backup(path.clone(), config).unwrap();
        let imported = read_backup(path.clone()).unwrap();
        assert_eq!(imported.settings.default_ai_tool_id, "removed-global");
        assert_eq!(imported.projects[0].ai_tool_id, "removed-project");
        assert_eq!(imported.projects[0].node_version, "v22.10.0");
        assert_eq!(imported.projects[0].nvm_dir, "/portable backup/nvm's data");
        let original = fs::read_to_string(&path).unwrap();
        let mut invalid = imported;
        invalid.projects[0].node_version = "default".into();
        assert!(write_backup(path.clone(), invalid).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        let mut fnm = read_backup(path.clone()).unwrap();
        fnm.projects[0].node_manager = "fnm".into();
        fnm.projects[0].fnm_dir = "/portable backup/fnm's data".into();
        fnm.projects[0].nvm_dir.clear();
        write_backup(path.clone(), fnm).unwrap();
        let mut restored = read_backup(path.clone()).unwrap();
        assert_eq!(restored.projects[0].node_manager, "fnm");
        assert_eq!(restored.projects[0].fnm_dir, "/portable backup/fnm's data");
        assert_eq!(restored.projects[0].node_version, "v22.10.0");
        assert!(restored.projects[0].nvm_dir.is_empty());
        restored.settings.node_manager = "fnm".into();
        restored.settings.fnm_dir = restored.projects[0].fnm_dir.clone();
        restored.projects[0].node_manager = "inherit".into();
        restored.projects[0].fnm_dir.clear();
        write_backup(path.clone(), restored).unwrap();
        let shared = read_backup(path).unwrap();
        assert_eq!(shared.settings.node_manager, "fnm");
        assert_eq!(shared.settings.fnm_dir, "/portable backup/fnm's data");
        assert_eq!(shared.projects[0].node_manager, "inherit");
        assert!(shared.projects[0].fnm_dir.is_empty());
    }
    #[test]
    fn theme_backup_roundtrip_and_legacy_import() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.json").to_str().unwrap().to_owned();
        let legacy = r#"{"schemaVersion":1,"projects":[],"settings":{"hbuilderxPath":"","terminal":"Terminal","jdkPath":""}}"#;
        fs::write(&path, legacy).unwrap();
        let mut config = read_backup(path.clone()).unwrap();
        assert_eq!(config.settings.theme, "lavender");
        assert!(config.settings.open_output_after_build);
        for (theme, enabled) in [
            ("lavender", true),
            ("blue", false),
            ("cyan", true),
            ("rose", false),
            ("amber", true),
            ("slate", false),
        ] {
            config.settings.theme = theme.into();
            config.settings.open_output_after_build = enabled;
            write_backup(path.clone(), config.clone()).unwrap();
            assert_eq!(read_backup(path.clone()).unwrap().settings.theme, theme);
            let value: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(value["settings"]["theme"], theme);
            assert_eq!(value["settings"]["openOutputAfterBuild"], enabled);
            assert_eq!(
                read_backup(path.clone())
                    .unwrap()
                    .settings
                    .open_output_after_build,
                enabled
            );
            assert_eq!(value["schemaVersion"], 1);
        }
        let original = fs::read_to_string(&path).unwrap();
        config.settings.theme = "dark".into();
        assert!(write_backup(path.clone(), config.clone())
            .unwrap_err()
            .contains("theme"));
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        fs::write(&path, serde_json::to_string(&config).unwrap()).unwrap();
        assert!(read_backup(path).unwrap_err().contains("theme"));
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn artifacts_are_revealed_in_finder_instead_of_launched() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["3.8.8.wgt", "3.8.8-ios.wgt", "门店 App.apk"] {
            let path = dir.path().join(name);
            fs::write(&path, "test artifact").unwrap();
            let command = path_open_command(&path).unwrap();
            let args: Vec<_> = command.get_args().collect();
            assert_eq!(command.get_program(), "/usr/bin/open");
            assert_eq!(
                args,
                vec![
                    std::ffi::OsStr::new("-R"),
                    fs::canonicalize(&path).unwrap().as_os_str()
                ]
            );
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn project_directories_are_opened_normally() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("项目目录 with spaces");
        fs::create_dir(&path).unwrap();
        let command = path_open_command(&path).unwrap();
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![fs::canonicalize(path).unwrap().as_os_str()]
        );
    }
    #[test]
    fn missing_path_is_rejected_before_launching_finder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(path_open_command(&dir.path().join("missing.wgt")).is_err());
    }
    #[test]
    fn scripts_are_suggestions_and_script_names_are_quoted() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"vite build","odd' name":"echo authorized"}}"#,
        )
        .unwrap();
        fs::write(dir.path().join("pnpm-lock.yaml"), "lockfileVersion: 9").unwrap();
        let scripts = package_scripts(dir.path()).unwrap();
        if cfg!(windows) {
            assert_eq!(scripts[0].command, "pnpm.cmd run 'build'");
            assert_eq!(scripts[1].command, "pnpm.cmd run 'odd'' name'");
        } else {
            assert_eq!(scripts[0].command, "pnpm run 'build'");
            assert_eq!(scripts[1].command, "pnpm run 'odd'\\'' name'");
        }
        fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":false}}"#,
        )
        .unwrap();
        assert!(package_scripts(dir.path()).is_err());
    }
}
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut context = tauri::generate_context!();
    app_identity::configure(context.config_mut(), cfg!(debug_assertions));
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updater::UpdateState::default())
        .manage(build_history::Store::default())
        .manage(backend_git::Runtime::default())
        .manage(scm::Runtime::default())
        .manage(scm_deploy::Runtime::default())
        .manage(scm::LogRuntime::default())
        .manage(jump::Runtime::default())
        .manage(sqlpad::Runtime::default())
        .manage(sqlpad::history::History::default())
        .manage(mysql_direct::history::MysqlHistory::default())
        .manage(log_access::Runtime::default())
        .manage(tray::SessionRefresh::default())
        .manage(tasks::Runtime::default())
        .manage(StartupLogs::default())
        .setup(|app| {
            // 崩溃时系统自动释放锁，防止另一个应用实例误恢复正在构建的 AppID。
            let dir = app.path().app_data_dir()?;
            fs::create_dir_all(&dir)?;
            let lock = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(dir.join("instance.lock"))?;
            lock.try_lock()
                .map_err(|e| std::io::Error::other(format!("DevDock 已在运行: {e}")))?;
            // 两个发行渠道仅使用各自目录，不读取、迁移或锁定旧包名的数据。
            app.manage(lock);
            let mut logs =
                tasks::recover(app.handle()).unwrap_or_else(|e| vec![format!("启动恢复失败: {e}")]);
            // 历史恢复使用同一实例锁保护；历史损坏保留原文件，不阻止项目工作台启动。
            let history = app.state::<build_history::Store>();
            match history.load(&dir).and_then(|_| history.recover(&dir)) {
                Ok(count) if count > 0 => {
                    logs.push(format!("已将 {count} 条未结束的构建记录标记为中断"))
                }
                Err(error) => logs.push(format!("构建历史恢复失败：{error}")),
                _ => {}
            }
            let deploy_history = Arc::new(scm_deploy_history::Store::new(&dir));
            match deploy_history.recover() {
                Ok(count) if count > 0 => {
                    logs.push(format!("已将 {count} 条未结束的 SCM 部署记录标记为中断"));
                }
                Err(error) => logs.push(format!("SCM 部署历史恢复失败：{error}")),
                _ => {}
            }
            app.manage(deploy_history);
            app.manage(scm_execution_history::Store::new(&dir));
            let saved = tasks::load(app.handle())
                .map(|c| c.settings.global_shortcut)
                .unwrap_or_default();
            let active = match global_shortcut::setup(app.handle(), &saved) {
                Ok(()) => saved.clone(),
                Err(error) => {
                    logs.push(format!("全局快捷键未启用：{error}。可在设置中修改或清空。"));
                    String::new()
                }
            };
            app.manage(Mutex::new(ShortcutPreference { saved, active }));
            *app.state::<StartupLogs>().0.lock().unwrap() = logs;
            // tray 初始化失败明确终止启动，避免主窗口隐藏后应用失联。
            tray::init(app.handle())?;
            // 在取得本机实例锁后异步恢复，登录站点不可用不会阻塞窗口启动。
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let sessions = tray::refresh_sessions(&handle, false).await;
                if log_access::restore_on_startup(handle.clone(), sessions)
                    .await
                    .is_err()
                {
                    handle
                        .state::<StartupLogs>()
                        .0
                        .lock()
                        .unwrap()
                        .push("本机 MCP 未能恢复，请检查会话后手动启用。".into());
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            updater::check_update,
            updater::download_update,
            updater::install_update,
            scan_backend_children,
            backend_repository_statuses,
            backend_repository_remote_urls,
            prepare_backend_git,
            prepare_remaining_backend_git,
            execute_backend_git,
            backend_git_state,
            backend_git_operations,
            clear_backend_git_operations,
            open_backend_worktree_in_idea,
            open_backend_worktree_in_webstorm,
            abort_backend_git,
            complete_backend_git,
            resolve_backend_pom_conflict,
            resolve_backend_pom_blocks,
            mcp_clients::mcp_client_status,
            mcp_clients::mcp_client_connect,
            mcp_clients::mcp_client_disconnect,
            mcp_clients::mcp_client_template,
            log_access::mcp_tool_catalog,
            log_access::log_mcp_status,
            log_access::log_mcp_scan_scope,
            log_access::log_mcp_set_scan_scope,
            log_access::log_mcp_match_limit,
            log_access::log_mcp_set_match_limit,
            log_access::log_mcp_enable,
            log_access::log_mcp_disable,
            log_access::log_mcp_token,
            scm_execution_history::scm_execution_history,
            scm_execution_history::scm_execution_detail,
            scm_execution_history::scm_history_limit,
            scm_execution_history::scm_set_history_limit,
            scm_execution_history::scm_delete_execution,
            scm_execution_history::scm_clear_history,
            sqlpad::history::sqlpad_execution_history,
            sqlpad::history::sqlpad_execution_detail,
            sqlpad::history::sqlpad_history_limit,
            sqlpad::history::sqlpad_set_history_limit,
            sqlpad::history::sqlpad_delete_execution,
            sqlpad::history::sqlpad_clear_history,
            sqlpad::history::sqlpad_rerun_execution,
            jump::jump_status,
            jump::jump_save,
            jump::jump_test,
            jump::jump_search,
            jump::jump_history,
            jump::jump_history_detail,
            jump::jump_history_limit,
            jump::jump_set_history_limit,
            jump::jump_clear_history,
            mysql_direct::mysql_direct_status,
            mysql_direct::mysql_direct_save,
            mysql_direct::mysql_direct_remove,
            mysql_direct::mysql_direct_test,
            mysql_direct::history::mysql_execution_history,
            mysql_direct::history::mysql_execution_detail,
            mysql_direct::history::mysql_history_limit,
            mysql_direct::history::mysql_set_history_limit,
            mysql_direct::history::mysql_delete_execution,
            mysql_direct::history::mysql_clear_history,
            sqlpad::sqlpad_status,
            sqlpad::sqlpad_login,
            sqlpad::sqlpad_select_connection,
            sqlpad::sqlpad_set_connections,
            sqlpad::sqlpad_set_default_connection,
            sqlpad::sqlpad_logout,
            log_scm_status,
            log_scm_login,
            log_scm_logout,
            scm_status,
            scm_login,
            scm_logout,
            scm_projects,
            scm_create_project_options,
            scm_create_project,
            scm_edit_project_options,
            scm_update_project,
            scm_remove_project_module,
            scm_project_modules,
            scm_deploy_modules,
            scm_deploy_prepare,
            scm_deploy_execute,
            scm_deploy_status,
            scm_deploy_refresh_logs,
            scm_deploy_history,
            scm_deploy_cancel,
            scm_deploy_confirm,
            scm_deploy_retry,
            scm_deploy_latest,
            scm_deploy_open_log,
            scm_export_task_log,
            check_environment,
            request_accessibility_permission,
            get_build_history_settings,
            save_build_history_settings,
            list_build_history,
            delete_build_history,
            load_config,
            save_config,
            set_shortcut_recording,
            read_manifest,
            read_package_scripts,
            read_uniapp_scripts,
            read_git_branch,
            detect_tools,
            detect_node_versions,
            read_backup,
            write_backup,
            apply_backup,
            open_path,
            start_build,
            run_action,
            open_project_terminal,
            open_project_command,
            cancel_task,
            list_menus,
            recover_pending,
            tray::quick_panel_statuses,
            log_access::quick_panel_set_mcp_enabled,
            tray::show_main_window,
            tray::hide_quick_panel
        ])
        .build(context)
        .expect("无法初始化 DevDock");
    app.run(|handle, event| match event {
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => {
            // 点击程序坞图标时恢复被关闭隐藏的主窗口，不依赖快捷弹框的可见状态。
            if !handle
                .state::<tasks::Runtime>()
                .shutting_down
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                if let Err(error) = tray::show_main_window(handle.clone(), None) {
                    eprintln!("无法重新打开 DevDock 主窗口: {error}");
                }
            }
        }
        tauri::RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::CloseRequested { api, .. },
            ..
        } => match label.as_str() {
            tray::QUICK_PANEL => {
                api.prevent_close();
                let _ = tray::hide_quick_panel(handle.clone());
            }
            "main" => {
                // 保留窗口直到退出清理完成，避免恢复期间界面已被销毁。
                api.prevent_close();
                if handle.tray_by_id(tray::TRAY_ID).is_some() {
                    if let Some(main) = handle.get_webview_window("main") {
                        let _ = main.hide();
                    }
                } else {
                    handle.exit(0);
                }
            }
            _ => {}
        },
        tauri::RunEvent::ExitRequested { api, code, .. } => {
            let runtime = handle.state::<tasks::Runtime>();
            // 与任务注册使用同一把锁，避免检查为空后又注册新任务。
            let guard = runtime.recovery_lock.lock().unwrap();
            let already_shutting_down = runtime
                .shutting_down
                .swap(true, std::sync::atomic::Ordering::SeqCst);
            let active = !runtime.tasks.lock().unwrap().is_empty();
            drop(guard);
            if active {
                api.prevent_exit();
                if !already_shutting_down {
                    tasks::cancel_all(handle);
                    let app = handle.clone();
                    let exit_code = code.unwrap_or(0);
                    std::thread::spawn(move || {
                        // 工作线程在恢复 AppID 后才移出任务表；等待清空，不能提前终止恢复。
                        while !app
                            .state::<tasks::Runtime>()
                            .tasks
                            .lock()
                            .unwrap()
                            .is_empty()
                        {
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                        // 再次进入 ExitRequested 时任务已为空，可直接退出，不再创建等待线程。
                        app.exit(exit_code);
                    });
                }
            }
        }
        tauri::RunEvent::Exit => {
            #[cfg(target_os = "macos")]
            tray_panel::shutdown();
            jump::close_sessions(handle);
            tasks::cancel_all(handle);
        }
        _ => {}
    });
}
