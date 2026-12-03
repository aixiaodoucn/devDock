use crate::nvm;
use crate::{
    accessibility::{self, PermissionPrompt},
    build_history::{self, BuildRecord, Store},
    config::{self, Action, AppConfig, Project, Result, Settings},
    hbuilder_owner, manifest,
};
use serde::Serialize;
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime},
};
use tauri::{AppHandle, Emitter, Manager};
#[derive(Default)]
pub struct Runtime {
    pub tasks: Mutex<HashMap<String, Arc<Control>>>,
    pub busy: AtomicBool,
    pub shutting_down: AtomicBool,
    pub recovery_lock: Mutex<()>,
}
#[derive(Default)]
pub struct Control {
    cancel: AtomicBool,
    pid: Mutex<Option<u32>>,
    permission_prompt: Mutex<PermissionPrompt>,
    history_running: AtomicBool,
    #[cfg(windows)]
    job: Mutex<Option<Arc<crate::windows_job::Job>>>,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    task_id: String,
    project_id: String,
    kind: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}
#[derive(Clone)]
pub struct Task {
    pub app: AppHandle,
    pub id: String,
    pub project: String,
    pub control: Arc<Control>,
}
impl Task {
    pub fn emit(&self, kind: &str, message: &str, status: Option<&str>, path: Option<&Path>) {
        if kind == "artifact" && self.control.history_running.load(Ordering::SeqCst) {
            if let Some(path) = path {
                self.history_update(|store, dir| store.artifact(dir, &self.id, path));
            }
        }
        let _ = self.app.emit(
            "task-event",
            Event {
                task_id: self.id.clone(),
                project_id: self.project.clone(),
                kind: kind.into(),
                message: message.into(),
                status: status.map(str::to_owned),
                path: path.map(|p| p.to_string_lossy().into_owned()),
            },
        );
    }
    fn history_update(&self, update: impl FnOnce(&Store, &Path) -> Result<()>) -> bool {
        let result = data_dir(&self.app).and_then(|dir| update(&self.app.state::<Store>(), &dir));
        match result {
            Ok(()) => {
                let _ = self.app.emit("build-history-updated", &self.project);
                true
            }
            Err(error) => {
                // 不在历史摘要或全局通知中输出可能包含敏感值的底层异常。
                let message = if error.contains("损坏") || error.contains("记录无效") {
                    "构建历史文件损坏，已保留原文件；本次记录无法保存，请先备份并修复应用数据目录中的 build-history.json"
                } else {
                    "构建历史读写失败，本次记录可能不完整；请检查应用数据目录中的 build-history.json 和写入权限"
                };
                self.emit("notice", message, None, None);
                false
            }
        }
    }
    pub fn check(&self) -> Result<()> {
        if self.control.cancel.load(Ordering::SeqCst) {
            Err("任务已取消".into())
        } else {
            Ok(())
        }
    }
    pub fn command(&self, command: Command, timeout: u64) -> Result<()> {
        self.command_logs(command, timeout, |line| Some(line.to_owned()))
    }
    // 仅菜单调用转换结构化结果；Gradle 等普通任务仍逐行原样输出。
    fn command_logs(
        &self,
        mut command: Command,
        timeout: u64,
        output: impl Fn(&str) -> Option<String> + Send + 'static,
    ) -> Result<()> {
        self.check()?;
        let automation = accessibility::is_automation_command(&command);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(windows)]
        let (job, mut child) = crate::windows_job::Job::spawn(&mut command)?;
        #[cfg(windows)]
        let job = Arc::new(job);
        #[cfg(windows)]
        {
            *self.control.job.lock().unwrap() = Some(job.clone());
        }
        #[cfg(not(windows))]
        let mut child = command.spawn().map_err(|e| e.to_string())?;
        *self.control.pid.lock().unwrap() = Some(child.id());
        let out = child.stdout.take().unwrap();
        let err = child.stderr.take().unwrap();
        let t = self.clone();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(out)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if let Some(message) = output(&line) {
                    t.emit("log", &message, None, None)
                }
            }
        });
        let t = self.clone();
        let errors = std::thread::spawn(move || {
            let mut denial = None;
            for line in BufReader::new(err)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if automation && accessibility::is_denied(&line) {
                    let message = t.control.permission_prompt.lock().unwrap().denied();
                    if denial.is_none() {
                        t.emit("log", &message, None, None);
                        denial = Some(message);
                    }
                } else {
                    t.emit("log", &line, None, None)
                }
            }
            denial
        });
        let start = Instant::now();
        let result = loop {
            if self.check().is_err() || start.elapsed() > Duration::from_secs(timeout) {
                kill_managed(&self.control, child.id());
                let _ = child.kill();
                let _ = child.wait();
                break Err(if self.check().is_err() {
                    "任务已取消"
                } else {
                    "命令执行超时"
                }
                .into());
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    break if status.success() {
                        Ok(())
                    } else {
                        Err(format!("进程退出失败: {status}"))
                    }
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => {
                    kill_managed(&self.control, child.id());
                    let _ = child.wait();
                    break Err(e.to_string());
                }
            }
        };
        // 子进程可能继承输出管道，先终止残留进程再等待读取线程，避免阻塞。
        kill_managed(&self.control, child.id());
        *self.control.pid.lock().unwrap() = None;
        #[cfg(windows)]
        {
            self.control.job.lock().unwrap().take();
            // 等待继承输出管道的读取线程前，关闭最后一个 Job 句柄。
            drop(job);
        }
        let _ = reader.join();
        if let Ok(Some(denial)) = errors.join() {
            if self.check().is_ok() {
                return Err(denial);
            }
        }
        result
    }
}
fn kill_managed(control: &Control, pid: u32) {
    #[cfg(windows)]
    if let Some(job) = control.job.lock().unwrap().as_ref() {
        job.terminate();
    }
    #[cfg(not(windows))]
    let _ = control;
    kill_group(pid);
}
fn kill_group(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = pid;
}
pub fn mac_only() -> Result<()> {
    if cfg!(target_os = "macos") {
        Ok(())
    } else {
        Err("HBuilderX 自动化与 App 构建目前仅支持 macOS；Windows 可使用项目管理和终端执行".into())
    }
}
pub fn data_dir(app: &AppHandle) -> Result<PathBuf> {
    app.path().app_data_dir().map_err(|e| e.to_string())
}
pub fn config_path(app: &AppHandle) -> Result<PathBuf> {
    Ok(data_dir(app)?.join("config.json"))
}
pub fn load(app: &AppHandle) -> Result<AppConfig> {
    let p = config_path(app)?;
    if !p.exists() {
        return Ok(AppConfig::default());
    }
    config::parse(&fs::read_to_string(p).map_err(|e| e.to_string())?)
}
pub fn scripts(app: &AppHandle) -> Result<PathBuf> {
    let p = data_dir(app)?.join("scripts");
    for (name, text) in [
        ("build-app.sh", include_str!("../../scripts/build-app.sh")),
        ("build.sh", include_str!("../../scripts/build.sh")),
        (
            "hbuilderx.applescript",
            include_str!("../../scripts/hbuilderx.applescript"),
        ),
        (
            "terminal.applescript",
            include_str!("../../scripts/terminal.applescript"),
        ),
    ] {
        config::atomic_write(&p.join(name), text)?;
    }
    Ok(p)
}
pub fn recover(app: &AppHandle) -> Result<Vec<String>> {
    let runtime = app.state::<Runtime>();
    let _guard = runtime.recovery_lock.lock().unwrap();
    if runtime.busy.load(Ordering::SeqCst) {
        return Err("构建正在运行，不能执行恢复".into());
    }
    recover_inner(app)
}
pub fn recover_inner(app: &AppHandle) -> Result<Vec<String>> {
    let dir = data_dir(app)?.join("pending");
    let mut logs = vec![];
    if !dir.exists() {
        return Ok(logs);
    }
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let p = entry.map_err(|e| e.to_string())?.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let result = (|| {
            let r: manifest::Recovery =
                serde_json::from_str(&fs::read_to_string(&p).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            let msg = manifest::restore(&r)?;
            fs::remove_file(&p).map_err(|e| e.to_string())?;
            Ok::<_, String>(msg)
        })();
        logs.push(match result {
            Ok(msg) => msg,
            Err(e) => format!("恢复待处理 {}: {e}", p.display()),
        })
    }
    Ok(logs)
}
// 后台 Git 任务共享退出/更新等待和取消机制，不获取构建独占锁或 AX 权限。
pub(crate) fn run_backend(
    app: AppHandle,
    project_id: String,
    work: impl FnOnce(&Task) -> Result<&'static str> + Send + 'static,
) -> Result<String> {
    spawn(app, project_id, TaskKind::Other, work)
}

enum TaskKind {
    Build(String),
    Menu,
    Other,
}

impl TaskKind {
    fn notification(&self, status: &str, cancelled: bool) -> Option<(bool, String, &'static str)> {
        let Self::Build(name) = self else { return None };
        if cancelled {
            return None;
        }
        let (successful, body) = match status {
            "success" => (true, "构建产物已生成。"),
            "error" => (false, "构建失败，请在构建记录中查看详情。"),
            _ => return None,
        };
        Some((successful, format!("本地构建 · {name}"), body))
    }
}

fn spawn(
    app: AppHandle,
    project: String,
    kind: TaskKind,
    work: impl FnOnce(&Task) -> Result<&'static str> + Send + 'static,
) -> Result<String> {
    let exclusive = matches!(kind, TaskKind::Build(_) | TaskKind::Menu);
    if exclusive || !cfg!(any(target_os = "macos", windows)) {
        mac_only()?;
    }
    if exclusive {
        PermissionPrompt::default().ensure()?;
    }
    let runtime = app.state::<Runtime>();
    let _guard = runtime.recovery_lock.lock().unwrap();
    if runtime.shutting_down.load(Ordering::SeqCst) {
        return Err("应用正在退出并恢复 AppID，不能启动新任务".into());
    }
    if exclusive && runtime.busy.swap(true, Ordering::SeqCst) {
        return Err("HBuilderX 正忙，请等待当前任务完成".into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let task = Task {
        app: app.clone(),
        id: id.clone(),
        project,
        control: Arc::new(Control::default()),
    };
    runtime
        .tasks
        .lock()
        .unwrap()
        .insert(id.clone(), task.control.clone());
    std::thread::spawn(move || {
        task.emit("status", "任务开始", Some("running"), None);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&task)))
            .unwrap_or_else(|_| Err("后台任务异常；AppID 恢复记录已保留，请执行恢复".into()));
        let (status, message) = match result {
            Ok(s) => (s, "任务结束".to_string()),
            Err(e) => (
                if task.control.cancel.load(Ordering::SeqCst) {
                    "cancelled"
                } else {
                    "error"
                },
                e,
            ),
        };
        if task.control.cancel.load(Ordering::SeqCst) {
            task.emit("log", "已停止本应用管理的进程；HBuilderX 内部发行或已交给终端的命令无法保证撤回，请在对应应用确认", None, None);
        }
        // 历史必须先落盘再退表，退出等待任务表清空时才能保证收尾已完成。
        if task.control.history_running.load(Ordering::SeqCst) {
            task.history_update(|store, dir| store.finish(dir, &task.id, status));
        }
        let runtime = task.app.state::<Runtime>();
        if exclusive {
            runtime.busy.store(false, Ordering::SeqCst)
        }
        runtime.tasks.lock().unwrap().remove(&task.id);
        task.emit("status", &message, Some(status), None);
        if let Some((successful, title, body)) =
            kind.notification(status, task.control.cancel.load(Ordering::SeqCst))
        {
            crate::task_notification::send(&task.app, successful, &title, body);
        }
    });
    Ok(id)
}
pub fn cancel(app: &AppHandle, id: &str) -> Result<()> {
    let runtime = app.state::<Runtime>();
    let tasks = runtime.tasks.lock().unwrap();
    let control = tasks
        .get(id)
        .ok_or("任务不存在或已经结束；终端中已触发的命令需在终端自行停止")?;
    control.cancel.store(true, Ordering::SeqCst);
    if let Some(pid) = *control.pid.lock().unwrap() {
        kill_managed(control, pid)
    }
    Ok(())
}
pub fn cancel_all(app: &AppHandle) {
    for c in app.state::<Runtime>().tasks.lock().unwrap().values() {
        c.cancel.store(true, Ordering::SeqCst);
        if let Some(pid) = *c.pid.lock().unwrap() {
            kill_managed(c, pid)
        }
    }
}
fn fallback<'a>(value: &'a str, other: &'a str) -> &'a str {
    if value.is_empty() {
        other
    } else {
        value
    }
}
fn hbuilder(settings: &Settings) -> Result<String> {
    let p = if settings.hbuilderx_path.is_empty() {
        "/Applications/HBuilderX.app"
    } else {
        &settings.hbuilderx_path
    };
    if !Path::new(p).is_absolute() || !Path::new(p).is_dir() {
        return Err("请配置 HBuilderX.app 绝对路径".into());
    }
    Ok(p.into())
}
fn app_vue(project: &Project) -> Result<PathBuf> {
    let root = Path::new(&project.path);
    [root.join("App.vue"), root.join("src/App.vue")]
        .into_iter()
        .find(|p| p.is_file())
        .ok_or("项目中找不到 App.vue".into())
}
fn menu_command(
    scripts: &Path,
    project: &Project,
    settings: &Settings,
    mode: &str,
) -> Result<Command> {
    let mut c = Command::new("/bin/bash");
    c.arg(scripts.join("build-app.sh"))
        .arg(mode)
        .arg(hbuilder(settings)?)
        .arg(&project.path)
        .arg(app_vue(project)?);
    Ok(c)
}
pub fn action(
    app: AppHandle,
    project: Project,
    action: Action,
    settings: Settings,
) -> Result<String> {
    action_with_title(app, project, action, settings, None)
}

// 仅项目自己的终端命令传标题；打开 AI 或仅打开目录时保持终端默认标题。
pub fn action_with_title(
    app: AppHandle,
    project: Project,
    action: Action,
    settings: Settings,
    title: Option<String>,
) -> Result<String> {
    if !Path::new(&project.path).is_dir() {
        return Err("项目目录不存在".into());
    }
    if !["menu", "shell"].contains(&action.kind.as_str()) {
        return Err("未知动作类型".into());
    }
    let exclusive = action.kind == "menu";
    if exclusive
        && (action.menu_path.len() < 2 || !["运行", "发行"].contains(&action.menu_path[0].as_str()))
    {
        return Err("菜单路径必须从运行/发行开始".into());
    }
    let kind = if exclusive {
        TaskKind::Menu
    } else {
        TaskKind::Other
    };
    spawn(app, project.id.clone(), kind, move |task| {
        // Windows 终端交接不加载 macOS 自动化脚本。
        let scripts = if action.kind == "menu" || cfg!(target_os = "macos") {
            scripts(&task.app)?
        } else {
            PathBuf::new()
        };
        if action.kind == "menu" {
            let bundle = PathBuf::from(hbuilder(&settings)?);
            let projects = load(&task.app)?.projects;
            if action.menu_path.first().is_some_and(|s| s == "运行")
                && action
                    .menu_path
                    .last()
                    .is_some_and(|s| s.starts_with("停止"))
            {
                // 停止必须先读真实菜单与实时 owner；不能从 B 项目的按钮误停 A。
                let state = Arc::new(Mutex::new(None));
                let captured = state.clone();
                let mut inspect = Command::new("/usr/bin/osascript");
                inspect
                    .arg(scripts.join("hbuilderx.applescript"))
                    .arg("inspect-running")
                    .arg(&project.path)
                    .arg(Path::new(&project.path).file_name().unwrap_or_default())
                    .args(&action.menu_path);
                task.command_logs(inspect, 15, move |line| {
                    *captured.lock().unwrap() = Some(line.to_owned());
                    None
                })?;
                let state = state
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or("未读取到 HBuilderX 运行状态，未执行停止")?;
                if state == "idle" {
                    task.emit("notice", "当前命令未运行，无需停止", None, None);
                    return Ok("triggered");
                }
                let label = state
                    .strip_prefix(hbuilder_owner::RUNNING_MARKER)
                    .ok_or("无法确认运行菜单，未执行停止")?;
                let owner = hbuilder_owner::discover(&bundle, label);
                hbuilder_owner::allow_stop(
                    owner.as_ref().map(|o| o.path.as_path()),
                    &project,
                    &projects,
                )?;
            }
            let mut c = menu_command(&scripts, &project, &settings, "menu")?;
            c.args(&action.menu_path);
            let menu_task = task.clone();
            task.command_logs(c, 45, move |line| {
                if let Some(label) = line.strip_prefix(hbuilder_owner::RUNNING_MARKER) {
                    let owner = hbuilder_owner::discover(&bundle, label);
                    let mut message = hbuilder_owner::running_message(
                        owner.as_ref().map(|o| o.path.as_path()),
                        &project,
                        &projects,
                    );
                    if let Some(owner) = owner.filter(|o| o.command != label) {
                        message.push_str(&format!("；实际运行命令「{}」", owner.command));
                    }
                    menu_task.emit("notice", &message, None, None);
                    None
                } else {
                    Some(line.to_owned())
                }
            })?;
        } else {
            // 主窗、托盘及通用终端动作共用临时 Node 快照，不改变保存的项目。
            let project = nvm::resolve_project(&project, &settings)?;
            let terminal = fallback(&project.terminal, &settings.terminal);
            #[cfg(windows)]
            {
                task.check()?;
                crate::windows_terminal::launch(
                    &project,
                    &action,
                    terminal,
                    title.as_deref(),
                    &data_dir(&task.app)?,
                )?;
                if let Err(error) = crate::tray::hide_quick_panel(task.app.clone()) {
                    task.emit(
                        "log",
                        &format!("终端已触发，快捷窗口收起失败: {error}"),
                        None,
                        None,
                    );
                }
            }
            #[cfg(not(windows))]
            {
                let terminal = if terminal.is_empty() {
                    "Terminal"
                } else {
                    terminal
                };
                if terminal != "Terminal" && !Path::new(terminal).is_absolute() {
                    return Err("终端必须使用绝对路径".into());
                }
                if !crate::terminal_launch::is_supported_macos(terminal) {
                    return Err("此终端尚未适配，请在设置中选择支持的终端并保留应用原包名".into());
                }
                // 仅 Node shell 动作有明确选择时激活；交给终端前再次验证安装文件。
                let command = nvm::command_for(&project, &action)?;
                // 交接前先收起快捷面板，让原生终端窗口显示在前台。
                crate::tray::hide_quick_panel(task.app.clone())?;
                let terminal_title = title.clone().unwrap_or_default();
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_default();
                let native = crate::terminal_launch::prepare(
                    terminal,
                    &project.path,
                    &command,
                    &terminal_title,
                    &home,
                )?;
                let c = if let Some(native) = native {
                    native
                } else {
                    let mut c = Command::new("/usr/bin/osascript");
                    c.arg(scripts.join("terminal.applescript"))
                        .arg(terminal)
                        .arg(&project.path)
                        .arg(command)
                        .arg(terminal_title);
                    if terminal.ends_with("/Ghostty.app") && project.project_type == "nodejs" && !project.node_version.is_empty() {
                        c.arg("keep-node-session");
                    }
                    c
                };
                task.command(c, 30).map_err(|error| {
                    if terminal.ends_with("/cmux.app") {
                        format!("cmux 交接失败：{error}。请先启动 cmux，并在 cmux 中允许外部程序访问控制接口；未自动重试。")
                    } else {
                        error
                    }
                })?;
            }
            task.emit(
                "log",
                if terminal.ends_with("/Tabby.app")
                    || terminal.replace('\\', "/").to_ascii_lowercase().ends_with("/tabby.exe")
                {
                    "已请求启动 Tabby，尚未确认命令执行；请检查 Tabby 是否打开并确认 Run，取消确认不会运行命令"
                } else {
                    "命令已交给终端，应用不能确认其退出状态或取消终端进程"
                },
                None,
                None,
            );
        }
        Ok("triggered")
    })
}
fn files(root: &Path, extension: &str) -> Vec<PathBuf> {
    let mut out = vec![];
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            if p.is_dir() {
                out.extend(files(&p, extension))
            } else if extension.is_empty()
                || p.extension().and_then(|s| s.to_str()) == Some(extension)
            {
                out.push(p)
            }
        }
    }
    out
}
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}
fn snapshot(root: &Path, ext: &str) -> HashMap<PathBuf, (SystemTime, u64)> {
    files(root, ext)
        .into_iter()
        .filter_map(|p| stamp(&p).map(|s| (p, s)))
        .collect()
}
fn wait_fresh(
    task: &Task,
    root: &Path,
    ext: &str,
    before: &HashMap<PathBuf, (SystemTime, u64)>,
    started: SystemTime,
    timeout: u64,
) -> Result<Vec<PathBuf>> {
    let deadline = Instant::now();
    let mut prior = HashMap::new();
    let mut stable = 0;
    loop {
        task.check()?;
        let now = snapshot(root, ext);
        let fresh: Vec<_> = now
            .iter()
            .filter(|(p, s)| s.1 > 0 && s.0 >= started && before.get(*p) != Some(*s))
            .map(|(p, _)| p.clone())
            .collect();
        if !fresh.is_empty() && now == prior {
            stable += 1
        } else {
            stable = 0
        }
        if stable >= 3 {
            return Ok(fresh);
        }
        prior = now;
        if deadline.elapsed() > Duration::from_secs(timeout) {
            return Err("等待新产物超时；未将旧文件当作构建成功".into());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}
pub fn build(
    app: AppHandle,
    project: Project,
    mode: String,
    name: String,
    code: String,
) -> Result<String> {
    mac_only()?;
    manifest::validate_version(&name, &code)?;
    if project.project_type != "uniapp"
        || !["apk", "wgt-android", "wgt-ios"].contains(&mode.as_str())
    {
        return Err("项目类型或构建模式无效".into());
    }
    let appid = if mode == "wgt-ios" {
        &project.ios_app_id
    } else {
        &project.android_app_id
    };
    if !regex::Regex::new(r"^[A-Za-z0-9_-]+$")
        .unwrap()
        .is_match(appid)
    {
        return Err("请配置有效的平台 AppID".into());
    }
    let path = config::manifest_path(&project)?;
    let settings = load(&app)?.settings;
    hbuilder(&settings)?;
    app_vue(&project)?;
    let kind = TaskKind::Build(fallback(&project.name, &project.id).to_owned());
    spawn(app, project.id.clone(), kind, move |task| {
        let record = BuildRecord {
            id: task.id.clone(),
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            project_path: project.path.clone(),
            mode: mode.clone(),
            version_name: name.clone(),
            version_code: code.clone(),
            branch: crate::git::read_branch(Path::new(&project.path)).ok(),
            started_at: build_history::now_ms(),
            finished_at: None,
            duration_ms: None,
            status: "running".into(),
            summary: String::new(),
            artifacts: vec![],
        };
        let saved = task.history_update(|store, dir| store.start(dir, record));
        task.control.history_running.store(saved, Ordering::SeqCst);
        build_inner(task, &project, &settings, &mode, &name, &code, &path)
    })
}
fn build_inner(
    task: &Task,
    p: &Project,
    settings: &Settings,
    mode: &str,
    name: &str,
    code: &str,
    path: &Path,
) -> Result<&'static str> {
    let scripts = scripts(&task.app)?;
    let pending = data_dir(&task.app)?.join("pending");
    // 未解决的恢复记录会阻止再次修改源码，包括上次崩溃遗留的用户改动冲突。
    let logs = recover_inner(&task.app)?;
    for log in logs {
        task.emit("log", &log, None, None)
    }
    if pending.exists()
        && fs::read_dir(&pending)
            .map_err(|e| e.to_string())?
            .next()
            .is_some()
    {
        return Err("尚有未解决的 AppID 恢复记录，请处理后重试".into());
    }
    let appid = if mode == "wgt-ios" {
        &p.ios_app_id
    } else {
        &p.android_app_id
    };
    let original = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let original_id = manifest::info(&original)?.appid;
    let mut updated = manifest::replace(&original, "versionName", &name.into())?;
    let old_code = manifest::field(&original, "versionCode")?;
    updated = manifest::replace(
        &updated,
        "versionCode",
        &if old_code.is_string() {
            code.into()
        } else {
            serde_json::json!(code.parse::<u32>().map_err(|e| e.to_string())?)
        },
    )?;
    updated = manifest::replace(&updated, "appid", &appid.clone().into())?;
    let record = manifest::Recovery {
        path: path.to_string_lossy().into(),
        original: original_id,
        temporary: appid.clone(),
        line_ending: manifest::line_ending(&original).into(),
    };
    let journal = pending.join(format!("{}.json", task.id));
    config::atomic_write(
        &journal,
        &serde_json::to_string(&record).map_err(|e| e.to_string())?,
    )?;
    let result = restore_after_build(
        || {
            task.check()?;
            config::atomic_write(path, &updated)?;
            if p.sync_main_version {
                sync_main(path.parent().unwrap().join("main.js"), name)?
            }
            task.emit(
                "log",
                "版本已写入源码；仅 AppID 会在任务结束后恢复",
                None,
                None,
            );
            let root = Path::new(&p.path);
            if mode == "apk" {
                let output = build_output_dir(root, &p.output_dir, mode);
                let android = Path::new(&p.android_project_path);
                let jdk = resolve_jdk(fallback(&p.jdk_path, &settings.jdk_path))?;
                if !android.is_absolute() || !android.join("gradlew").is_file() {
                    return Err("请配置 Android 项目、Gradle wrapper 和 JDK".into());
                }
                if !regex::Regex::new(r"^[A-Za-z0-9_-]+$")
                    .unwrap()
                    .is_match(&p.android_module)
                {
                    return Err("Android module 应为单一模块目录名".into());
                }
                sync_gradle(android.join(&p.android_module), name, code)?;
                let resources = root.join("unpackage/resources").join(appid);
                let before = snapshot(&resources, "");
                let started = SystemTime::now();
                task.command(menu_command(&scripts, p, settings, mode)?, 45)?;
                let fresh_resources = wait_fresh(task, &resources, "", &before, started, 300)?;
                let generated_manifest = resources.join("www/manifest.json");
                if !fresh_resources.contains(&generated_manifest) {
                    return Err("本地资源 manifest.json 未更新，拒绝复制旧资源".into());
                }
                let generated: serde_json::Value = serde_json::from_str(
                    &fs::read_to_string(&generated_manifest).map_err(|e| e.to_string())?,
                )
                .map_err(|e| format!("生成资源 manifest 无效: {e}"))?;
                if generated["id"].as_str() != Some(appid)
                    || generated["version"]["name"].as_str() != Some(name)
                {
                    return Err("生成资源的 AppID/版本与目标不一致".into());
                }
                let apk_dir = android.join(&p.android_module).join("build/outputs/apk");
                let before = snapshot(&apk_dir, "apk");
                let started = SystemTime::now();
                let gradle_task = if p.gradle_task.is_empty() {
                    "assembleRelease"
                } else {
                    &p.gradle_task
                };
                let mut c = Command::new("/bin/bash");
                c.arg(scripts.join("build.sh"))
                    .arg(&resources)
                    .arg(android)
                    .arg(&p.android_module)
                    .arg(jdk)
                    .arg(gradle_task)
                    .arg(appid);
                task.command(c, 900)?;
                let fresh = wait_fresh(task, &apk_dir, "apk", &before, started, 15)?;
                for artifact in fresh {
                    publish_apk(task, &artifact, &output)?
                }
            } else {
                let release = build_output_dir(root, &p.output_dir, mode);
                let source = release.join(format!("{appid}.wgt"));
                let before = snapshot(&release, "wgt");
                let started = SystemTime::now();
                task.command(menu_command(&scripts, p, settings, mode)?, 60)?;
                let fresh = wait_fresh(task, &release, "wgt", &before, started, 300)?;
                if !fresh.contains(&source) {
                    return Err("新 WGT 与当前 AppID 不一致".into());
                }
                verify_archive(task, &source)?;
                task.check()?;
                let target = finalize_wgt(&source, name, mode == "wgt-ios")?;
                task.emit("artifact", "已生成 WGT 产物", None, Some(&target));
            }
            task.check()?;
            Ok("success")
        },
        || {
            // 失败、取消或 panic 都必须恢复 AppID；冲突及恢复失败仍保留恢复记录。
            match manifest::restore(&record) {
                Ok(log) => {
                    task.emit("log", &log, None, None);
                    fs::remove_file(journal).map_err(|e| e.to_string())
                }
                Err(e) => {
                    task.emit("log", &e, None, None);
                    Err(e)
                }
            }
        },
    );
    // 恢复完成后再次检查取消；打开目录失败只警告，不改变成功的构建结果。
    let result = result.and_then(|status| task.check().map(|_| status));
    finish_build(
        result,
        settings.open_output_after_build,
        || {
            let output = build_output_dir(Path::new(&p.path), &p.output_dir, mode);
            let status = Command::new("/usr/bin/open")
                .arg(&output)
                .status()
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err(format!("{}: {status}", output.display()));
            }
            Ok(())
        },
        |warning| task.emit("log", warning, None, None),
    )
}
fn build_output_dir(root: &Path, configured: &str, mode: &str) -> PathBuf {
    if mode != "apk" || configured.is_empty() {
        root.join("unpackage/release")
    } else {
        // join 对绝对路径直接使用该路径，相对路径则以项目目录为基准。
        root.join(configured)
    }
}
fn restore_after_build(
    work: impl FnOnce() -> Result<&'static str>,
    restore: impl FnOnce() -> Result<()>,
) -> Result<&'static str> {
    // catch 放在恢复之前，避免外层任务捕获 panic 后直接跳过 AppID 收尾。
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err("构建任务异常，请在任务面板查看详情".into()));
    restore().map_err(|e| format!("AppID 恢复未完成: {e}; 构建结果: {result:?}"))?;
    result
}
fn finish_build(
    result: Result<&'static str>,
    open_enabled: bool,
    open: impl FnOnce() -> Result<()>,
    warn: impl FnOnce(&str),
) -> Result<&'static str> {
    let status = result?;
    if open_enabled {
        if let Err(error) = open() {
            warn(&format!("警告：构建已完成，但打开输出目录失败: {error}"));
        }
    }
    Ok(status)
}
fn verify_archive(task: &Task, source: &Path) -> Result<()> {
    task.check()?;
    let mut verify = Command::new("/usr/bin/unzip");
    verify.arg("-t").arg(source);
    task.command(verify, 60)
}
fn finalize_wgt(source: &Path, version: &str, ios: bool) -> Result<PathBuf> {
    let release = source.parent().ok_or("WGT 文件缺少输出目录")?;
    let suffix = if ios { "-ios" } else { "" };
    let target = release.join(format!("{version}{suffix}.wgt"));
    // 产物校验完成后在同目录重命名；macOS 原子替换同版本包，不影响其他版本或平台。
    fs::rename(source, &target).map_err(|e| format!("WGT 重命名失败: {e}"))?;
    Ok(target)
}
fn copy_apk(source: &Path, output: &Path) -> Result<PathBuf> {
    let filename = source.file_name().ok_or("APK 缺少文件名")?;
    let original = fs::canonicalize(source).map_err(|e| e.to_string())?;
    fs::create_dir_all(output).map_err(|e| e.to_string())?;
    let target = output.join(filename);
    // 用户可直接选择原生输出目录，此时不复制，避免源文件被自身覆盖。
    if fs::canonicalize(&target).ok().as_ref() == Some(&original) {
        return Ok(target);
    }
    // 保留 Gradle 原始名称，同名包复制完成后再原子替换，不暴露未复制完的文件。
    let temporary = output.join(format!(".dev-dock-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        fs::copy(source, &temporary).map_err(|e| e.to_string())?;
        fs::rename(&temporary, &target).map_err(|e| e.to_string())?;
        Ok(target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
fn publish_apk(task: &Task, source: &Path, output: &Path) -> Result<()> {
    verify_archive(task, source)?;
    let target = copy_apk(source, output)?;
    task.emit("artifact", "已生成 APK 产物", None, Some(&target));
    Ok(())
}
fn resolve_jdk(configured: &str) -> Result<PathBuf> {
    // 显式配置优先，其次继承系统 JAVA_HOME；图形应用未继承环境时查询系统 JDK。
    let candidate = if !configured.is_empty() {
        PathBuf::from(configured)
    } else if let Some(home) = std::env::var_os("JAVA_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(home)
    } else {
        let output = Command::new("/usr/libexec/java_home")
            .output()
            .map_err(|e| format!("无法查询系统 JDK: {e}"))?;
        if !output.status.success() {
            return Err("系统未找到 JDK，请设置 JAVA_HOME 或在设置中选择 JDK".into());
        }
        PathBuf::from(
            String::from_utf8(output.stdout)
                .map_err(|e| e.to_string())?
                .trim(),
        )
    };
    if !candidate.is_absolute() || !candidate.join("bin/java").is_file() {
        return Err(format!(
            "JDK 路径无效: {}，请检查配置或 JAVA_HOME",
            candidate.display()
        ));
    }
    Ok(candidate)
}
fn sync_gradle(module: PathBuf, name: &str, code: &str) -> Result<()> {
    let path = [module.join("build.gradle"), module.join("build.gradle.kts")]
        .into_iter()
        .find(|p| p.is_file())
        .ok_or("模块缺少 build.gradle / build.gradle.kts")?;
    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    config::atomic_write(&path, &patch_gradle(&text, name, code)?)
}
fn patch_gradle(text: &str, name: &str, code: &str) -> Result<String> {
    // 仅修改唯一明确的版本字面量，表达式配置需要用户手动整理。
    let version_name = regex::Regex::new(
        r#"(?m)^(\s*versionName\s*(?:=\s*)?)["'][^"'\r\n]*["']([ \t]*(?://[^\r\n]*)?)$"#,
    )
    .unwrap();
    let version_code =
        regex::Regex::new(r"(?m)^(\s*versionCode\s*(?:=\s*)?)[0-9]+([ \t]*(?://[^\r\n]*)?)$")
            .unwrap();
    if version_name.find_iter(text).count() != 1 || version_code.find_iter(text).count() != 1 {
        return Err("Gradle 版本字段需为唯一的字面量 versionName/versionCode；表达式或多 flavor 配置需手动整理".into());
    }
    let updated = version_name.replace(text, |c: &regex::Captures| {
        format!("{}{}{}", &c[1], serde_json::to_string(name).unwrap(), &c[2])
    });
    Ok(version_code
        .replace(&updated, |c: &regex::Captures| {
            format!("{}{}{}", &c[1], code, &c[2])
        })
        .into_owned())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_completed_builds_notify() {
        let build = TaskKind::Build("示例项目".into());
        assert!(build.notification("success", false).unwrap().1.contains("示例项目"));
        assert!(build.notification("success", false).unwrap().0);
        assert!(!build.notification("error", false).unwrap().0);
        for status in ["running", "triggered", "cancelled"] {
            assert!(build.notification(status, false).is_none());
        }
        for status in ["success", "error"] {
            assert!(build.notification(status, true).is_none());
            assert!(TaskKind::Menu.notification(status, false).is_none());
            assert!(TaskKind::Other.notification(status, false).is_none());
        }
    }
    #[test]
    fn appid_restore_runs_after_success_failure_cancel_and_panic() {
        for outcome in ["success", "error", "cancelled", "panic"] {
            let restored = std::cell::Cell::new(false);
            let result = restore_after_build(
                || match outcome {
                    "success" => Ok("success"),
                    "panic" => panic!("模拟构建 panic"),
                    _ => Err(outcome.into()),
                },
                || {
                    restored.set(true);
                    Ok(())
                },
            );
            assert!(restored.get(), "{outcome} 必须先恢复再返回");
            assert_eq!(result.is_ok(), outcome == "success");
        }
        assert!(restore_after_build(|| Ok("success"), || Err("恢复冲突".into())).is_err());
    }
    #[test]
    fn menu_paths_and_names_remain_literal_argv_without_shell_source() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("项目 ' ;$(touch NEVER)");
        let bundle = dir.path().join("HX ' ;$(touch NEVER).app");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&bundle).unwrap();
        fs::write(root.join("App.vue"), "").unwrap();
        let project: Project = serde_json::from_value(serde_json::json!({
            "id":"p","name":"project","type":"uniapp","path":root,"platforms":["dingtalk"],
            "manifestPath":"","androidAppId":"","iosAppId":"","androidProjectPath":"",
            "androidModule":"","jdkPath":"","gradleTask":"","outputDir":"",
            "syncMainVersion":false,"terminal":"","commands":[]
        }))
        .unwrap();
        let settings = Settings {
            hbuilderx_path: bundle.to_string_lossy().into(),
            ..Settings::default()
        };
        let scripts = dir.path().join("scripts ' ;$(touch NEVER)");
        for label in ["钉钉 ' ;$(touch NEVER)", "停止钉钉 ' ;$(touch NEVER)"] {
            let mut command = menu_command(&scripts, &project, &settings, "menu").unwrap();
            command.args(["运行", label]);
            assert_eq!(command.get_program(), "/bin/bash");
            let args: Vec<_> = command.get_args().map(|a| a.to_owned()).collect();
            assert_eq!(
                args,
                vec![
                    scripts.join("build-app.sh").into_os_string(),
                    "menu".into(),
                    bundle.clone().into_os_string(),
                    root.clone().into_os_string(),
                    root.join("App.vue").into_os_string(),
                    "运行".into(),
                    label.into()
                ]
            );
        }
        assert!(!dir.path().join("NEVER").exists());
    }
    #[test]
    fn apk_archive_keeps_gradle_filename_and_replaces_same_name_safely() {
        let dir = tempfile::tempdir().unwrap();
        let source_dir = dir.path().join("native apk");
        let output = dir.path().join("uniapp/release");
        fs::create_dir_all(&source_dir).unwrap();
        for filename in ["hyx-3.8.8-202611091037.apk", "other-app-arm64-release.apk"] {
            let source = source_dir.join(filename);
            fs::write(&source, "first package").unwrap();
            let target = copy_apk(&source, &output).unwrap();
            assert_eq!(target, output.join(filename));
            fs::write(&source, "new package contents").unwrap();
            assert_eq!(copy_apk(&source, &output).unwrap(), target);
            assert_eq!(fs::read_to_string(&target).unwrap(), "new package contents");
            assert_eq!(fs::read_to_string(&source).unwrap(), "new package contents");
        }
        assert_eq!(fs::read_dir(output).unwrap().count(), 2);
    }
    #[test]
    fn apk_archive_can_be_the_native_output_directory() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("hyx-3.8.8-202611091037.apk");
        fs::write(&source, "keep original package").unwrap();
        assert_eq!(copy_apk(&source, dir.path()).unwrap(), source);
        assert_eq!(fs::read_to_string(source).unwrap(), "keep original package");
    }
    #[test]
    fn output_directory_matches_published_artifacts() {
        let root = Path::new("/tmp/project");
        for mode in ["wgt-android", "wgt-ios", "apk"] {
            assert_eq!(
                build_output_dir(root, "", mode),
                root.join("unpackage/release")
            );
        }
        assert_eq!(
            build_output_dir(root, "dist/apk", "apk"),
            root.join("dist/apk")
        );
        assert_eq!(
            build_output_dir(root, "/tmp/output", "apk"),
            PathBuf::from("/tmp/output")
        );
        assert_eq!(
            build_output_dir(root, "/tmp/output", "wgt-ios"),
            root.join("unpackage/release")
        );
    }
    #[test]
    fn completed_build_only_opens_enabled_success_and_open_failure_is_warning() {
        for message in ["构建失败", "已取消", "AppID 恢复未完成"] {
            let result = finish_build(
                Err(message.into()),
                true,
                || panic!("不应打开目录"),
                |_| panic!("不应警告"),
            );
            assert_eq!(result.unwrap_err(), message);
        }
        assert_eq!(
            finish_build(
                Ok("success"),
                false,
                || panic!("不应打开目录"),
                |_| panic!("不应警告")
            )
            .unwrap(),
            "success"
        );
        let mut opened = false;
        assert_eq!(
            finish_build(
                Ok("success"),
                true,
                || {
                    opened = true;
                    Ok(())
                },
                |_| panic!("不应警告")
            )
            .unwrap(),
            "success"
        );
        assert!(opened);
        let mut warning = String::new();
        assert_eq!(
            finish_build(
                Ok("success"),
                true,
                || Err("访达不可用".into()),
                |message| warning = message.into()
            )
            .unwrap(),
            "success"
        );
        assert!(warning.contains("访达不可用"));
    }
    #[test]
    fn wgt_versions_are_placed_directly_in_release() {
        let dir = tempfile::tempdir().unwrap();
        let release = dir.path().join("unpackage/release");
        fs::create_dir_all(&release).unwrap();
        let source = release.join("__UNI__TEST.wgt");
        fs::write(&source, "android package").unwrap();
        let android = finalize_wgt(&source, "3.8.8", false).unwrap();
        assert_eq!(android, release.join("3.8.8.wgt"));
        assert!(!source.exists());
        fs::write(&source, "ios package").unwrap();
        let ios = finalize_wgt(&source, "3.8.8", true).unwrap();
        assert_eq!(ios, release.join("3.8.8-ios.wgt"));
        assert_eq!(fs::read_to_string(android).unwrap(), "android package");
        assert_eq!(fs::read_to_string(ios).unwrap(), "ios package");
        assert!(!release.join("dev-dock").exists());
    }
    #[test]
    fn wgt_same_version_replaces_only_matching_platform() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("__UNI__TEST.wgt");
        fs::write(dir.path().join("3.8.8.wgt"), "previous android").unwrap();
        fs::write(dir.path().join("3.8.8-ios.wgt"), "keep ios").unwrap();
        fs::write(dir.path().join("3.8.7.wgt"), "keep previous version").unwrap();
        fs::write(&source, "new android").unwrap();
        let output = finalize_wgt(&source, "3.8.8", false).unwrap();
        assert_eq!(fs::read_to_string(output).unwrap(), "new android");
        assert_eq!(
            fs::read_to_string(dir.path().join("3.8.8-ios.wgt")).unwrap(),
            "keep ios"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("3.8.7.wgt")).unwrap(),
            "keep previous version"
        );
    }
    #[test]
    fn native_versions_preserve_comments() {
        let original = "android {\n defaultConfig {\n  versionName = \"1.0.0\" // name\n  versionCode = 10 // code\n }\n}";
        let updated = patch_gradle(original, "2.0.0", "20").unwrap();
        assert!(updated.contains("versionName = \"2.0.0\" // name"));
        assert!(updated.contains("versionCode = 20 // code"));
        assert!(patch_gradle("versionName project.version\nversionCode 1", "2.0.0", "20").is_err());
    }
    #[test]
    fn artifact_snapshot_ignores_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("old.wgt");
        fs::write(&file, "old").unwrap();
        let old = snapshot(dir.path(), "wgt");
        assert_eq!(old, snapshot(dir.path(), "wgt"));
        fs::write(&file, "new archive bytes").unwrap();
        assert_ne!(old, snapshot(dir.path(), "wgt"));
    }
}
fn sync_main(path: PathBuf, version: &str) -> Result<()> {
    let text = fs::read_to_string(&path).map_err(|e| format!("main.js: {e}"))?;
    let re = regex::Regex::new(
        r#"(?s)(function\s+appVersion\s*\(\s*\)\s*\{\s*return\s*)["'][^"']*["']"#,
    )
    .unwrap();
    if re.find_iter(&text).count() != 1 {
        return Err(
            "main.js 需包含唯一 function appVersion() { return '版本' }，未修改不明确的函数".into(),
        );
    }
    let changed = re.replace(&text, |caps: &regex::Captures| {
        format!("{}{}", &caps[1], serde_json::to_string(version).unwrap())
    });
    config::atomic_write(&path, &changed)
}
