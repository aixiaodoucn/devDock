//! 测试 SCM 部署队列。计划只读，确认后按批次执行；不因超时重新提交远端操作。
use crate::scm::{
    self,
    deployment::{self, DeployModule, Stage},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};
use uuid::Uuid;

type Result<T> = std::result::Result<T, String>;
const MAX_MODULES: usize = 32;
const MAX_PARALLEL: usize = 4;
const MAX_LOG: usize = 128 * 1024;
const PLAN_TTL: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Selection {
    pub module_name: String,
    pub action: String,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepared {
    pub plan_id: String,
    pub project_id: String,
    pub batches: Vec<Vec<Planned>>,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Planned {
    #[serde(flatten)]
    module: DeployModule,
    action: String,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub module_name: String,
    pub action: String,
    pub stage: String,
    pub status: String,
    pub message: String,
    pub log_url: String,
    pub start_failed: bool,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub status: String,
    pub items: Vec<Item>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Export {
    pub file_path: String,
}
#[derive(Default)]
pub struct Runtime(Mutex<Store>);
#[derive(Default)]
struct Store {
    plans: HashMap<String, (Instant, Prepared)>,
    tasks: HashMap<String, Arc<Job>>,
}
struct Job {
    project: String,
    created: Instant,
    state: Mutex<JobState>,
    confirmation: tokio::sync::Notify,
}
struct JobState {
    view: Status,
    logs: HashMap<(String, String), String>,
    partial_exports: Vec<tempfile::NamedTempFile>,
    runs: HashMap<(String, String), (deployment::Run, u64, bool)>,
    exports: HashMap<(String, String), tempfile::NamedTempFile>,
}

fn stages(action: &str) -> Result<&'static [(&'static str, Stage)]> {
    match action {
        "compile" => Ok(&[("compile", Stage::Compile)]),
        "release" => Ok(&[("release", Stage::Release)]),
        "maven" => Ok(&[("maven", Stage::Maven)]),
        "compile-release" => Ok(&[("compile", Stage::Compile), ("release", Stage::Release)]),
        _ => Err("不支持的部署动作".into()),
    }
}
fn build(
    project: String,
    batches: Vec<Vec<Selection>>,
    modules: &[DeployModule],
) -> Result<Prepared> {
    if batches.is_empty()
        || batches
            .iter()
            .any(|b| b.is_empty() || b.len() > MAX_PARALLEL)
        || batches.iter().map(Vec::len).sum::<usize>() > MAX_MODULES
    {
        return Err("请选择 1–32 个模块，每批并行 1–4 个".into());
    }
    let mut seen = HashSet::new();
    let batches = batches
        .into_iter()
        .map(|batch| {
            batch
                .into_iter()
                .map(|s| {
                    let mut matching = modules.iter().filter(|m| m.module_name == s.module_name);
                    let module = matching
                        .next()
                        .ok_or_else(|| format!("未找到模块：{}", s.module_name))?;
                    if matching.next().is_some() || !seen.insert(module.git_id.clone()) {
                        return Err(format!("模块重复或名称不唯一：{}", s.module_name));
                    }
                    for (_, stage) in stages(&s.action)? {
                        if !match stage {
                            Stage::Compile => module.can_compile,
                            Stage::Release => module.can_release,
                            Stage::Maven => {
                                module.can_maven && module.module_name.ends_with("-api")
                            }
                        } {
                            return Err(format!("模块 {} 不支持该操作", s.module_name));
                        }
                    }
                    Ok(Planned {
                        module: module.clone(),
                        action: s.action,
                    })
                })
                .collect::<Result<Vec<_>>>()
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Prepared {
        plan_id: Uuid::new_v4().to_string(),
        project_id: project,
        batches,
    })
}
pub fn prepare(
    app: &AppHandle,
    project_id: String,
    batches: Vec<Vec<Selection>>,
) -> Result<Prepared> {
    let runtime = app.state::<scm::Runtime>();
    let modules = tauri::async_runtime::block_on(deployment::discover(&runtime, &project_id))?;
    let plan = build(project_id, batches, &modules)?;
    let runtime = app.state::<Runtime>();
    let mut db = runtime.0.lock().unwrap();
    db.plans
        .retain(|_, (created, _)| created.elapsed() < PLAN_TTL);
    if db.plans.len() >= 128 {
        return Err("待确认计划过多，请稍后重试".into());
    }
    db.plans
        .insert(plan.plan_id.clone(), (Instant::now(), plan.clone()));
    Ok(plan)
}
pub fn describe_plan(app: &AppHandle, plan_id: &str) -> Result<Prepared> {
    app.state::<Runtime>()
        .0
        .lock()
        .unwrap()
        .plans
        .get(plan_id)
        .filter(|(t, _)| t.elapsed() < PLAN_TTL)
        .map(|(_, p)| p.clone())
        .ok_or_else(|| "计划已失效，请重新预检".into())
}
fn active(status: &str) -> bool {
    matches!(status, "running" | "unverified")
}
pub fn execute(app: &AppHandle, plan_id: String) -> Result<String> {
    let runtime = app.state::<Runtime>();
    let mut db = runtime.0.lock().unwrap();
    let (created, p) = db.plans.remove(&plan_id).ok_or("计划已执行或不存在")?;
    if created.elapsed() >= PLAN_TTL {
        return Err("计划已过期，请重新预检".into());
    }
    if db
        .tasks
        .values()
        .any(|job| job.project == p.project_id && active(&job.state.lock().unwrap().view.status))
    {
        return Err("该项目已有未结束的部署任务".into());
    }
    if db.tasks.len() >= 16 {
        let oldest = db
            .tasks
            .iter()
            .filter(|(_, j)| !active(&j.state.lock().unwrap().view.status))
            .min_by_key(|(_, j)| j.created)
            .map(|(k, _)| k.clone())
            .ok_or("当前运行任务过多")?;
        db.tasks.remove(&oldest);
    }
    let items = p
        .batches
        .iter()
        .flatten()
        .map(|m| Item {
            module_name: m.module.module_name.clone(),
            action: m.action.clone(),
            stage: String::new(),
            status: "pending".into(),
            message: String::new(),
            log_url: String::new(),
            start_failed: false,
        })
        .collect();
    let job = Arc::new(Job {
        project: p.project_id.clone(),
        created: Instant::now(),
        state: Mutex::new(JobState {
            view: Status {
                status: "running".into(),
                items,
            },
            logs: HashMap::new(),
            partial_exports: Vec::new(),
            runs: HashMap::new(),
            exports: HashMap::new(),
        }),
        confirmation: Default::default(),
    });
    let id = Uuid::new_v4().to_string();
    db.tasks.insert(id.clone(), job.clone());
    drop(db);
    tauri::async_runtime::spawn(drive(app.clone(), job, p));
    Ok(id)
}
fn job(app: &AppHandle, id: &str) -> Result<Arc<Job>> {
    app.state::<Runtime>()
        .0
        .lock()
        .unwrap()
        .tasks
        .get(id)
        .cloned()
        .ok_or_else(|| "任务不存在或已清理".into())
}
pub fn status(app: &AppHandle, task_id: String) -> Result<Status> {
    Ok(job(app, &task_id)?.state.lock().unwrap().view.clone())
}
fn update(job: &Job, name: &str, f: impl FnOnce(&mut Item)) {
    let mut s = job.state.lock().unwrap();
    if let Some(i) = s.view.items.iter_mut().find(|i| i.module_name == name) {
        f(i)
    }
}
fn truncate_log(log: &mut String, text: &str) {
    log.push_str(text);
    if log.len() > MAX_LOG {
        let mut cut = log.len() - MAX_LOG;
        while !log.is_char_boundary(cut) {
            cut += 1;
        }
        log.drain(..cut);
        if let Some(n) = log.find('\n') {
            log.drain(..=n);
        }
        log.insert_str(0, "[仅保留最近日志]\n");
    }
}
fn stage_failure(stage: &Stage, reading_log: bool, reason: &str) -> String {
    let name = match stage {
        Stage::Maven => " Maven deploy ",
        Stage::Compile => "编译",
        Stage::Release => "部署",
    };
    if reading_log {
        format!("{name}进度暂不可读（已启动，结果未确认，仅重试读取日志）：{reason}")
    } else {
        format!("启动{name}失败：{reason}")
    }
}
// 重试范围只包含读操作；启动请求在此循环之外，偏移只在成功读取后推进。
async fn read_progress<T, F, Fut>(mut read: F, mut report: impl FnMut(&str, u64)) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let mut delay = 2;
    loop {
        match read().await {
            Ok(chunk) => return chunk,
            Err(reason) => {
                report(&reason, delay);
                tokio::time::sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(30);
            }
        }
    }
}
async fn one(app: AppHandle, job: Arc<Job>, m: Planned) -> Result<()> {
    let rt = app.state::<scm::Runtime>();
    let name = &m.module.module_name;
    for &(label, ref stage) in stages(&m.action)? {
        update(&job, name, |i| {
            i.stage = label.into();
            i.status = "running".into();
            i.log_url = m.module.log_url(stage.clone());
        });
        let run = deployment::start(&rt, &m.module, stage.clone())
            .await
            .map_err(|e| {
                // 启动被拒绝时直接展示原因，不把模块日志入口当成本次运行的日志。
                update(&job, name, |i| i.start_failed = true);
                stage_failure(stage, false, &e)
            })?;
        let key = (name.clone(), label.to_string());
        job.state
            .lock()
            .unwrap()
            .runs
            .insert(key.clone(), (run.clone(), 0, false));
        update(&job, name, |i| i.log_url = run.log_url.clone());
        let mut offset = 0;
        loop {
            let chunk = read_progress(
                || deployment::poll(&rt, &run, offset),
                |reason, delay| {
                    update(&job, name, |i| {
                        i.message = format!(
                            "{}；{delay} 秒后重读",
                            stage_failure(stage, true, &redact(reason))
                        )
                    });
                },
            )
            .await;
            update(&job, name, |i| i.message.clear());
            if chunk.next_offset > offset || chunk.success.is_some() {
                let mut s = job.state.lock().unwrap();
                truncate_log(
                    s.logs.entry((name.clone(), label.into())).or_default(),
                    &chunk.text,
                );
            }
            if let Some(saved) = job.state.lock().unwrap().runs.get_mut(&key) {
                saved.1 = chunk.next_offset;
                saved.2 = chunk.success.is_some();
            }
            offset = chunk.next_offset;
            if let Some(ok) = chunk.success {
                // Maven 日志名固定，即使页面报告成功，也不能据此放行后续批次。
                if label == "maven" {
                    update(&job, name, |i| {
                        i.status = "unverified".into();
                        i.message = format!(
                            "固定日志显示{}，请核对本次 Maven 发布结果",
                            if ok { "成功" } else { "失败" }
                        )
                    });
                    return Ok(());
                }
                if !ok {
                    return Err(format!("SCM 报告{label}失败，请查看日志"));
                }
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if label == "compile" {
            deployment::finish_compile(&rt, &run)
                .await
                .map_err(|e| format!("编译成功，但设置 SCM 编译完成标记失败：{e}"))?;
        }
    }
    update(&job, name, |i| i.status = "success".into());
    Ok(())
}
async fn drive(app: AppHandle, job: Arc<Job>, plan: Prepared) {
    let project_id = plan.project_id;
    schedule(job.clone(), plan.batches, |batch| {
        let app = app.clone();
        let job = job.clone();
        let project_id = project_id.clone();
        async move {
            // 在每批发起写入之前重读页面，不执行已更换分支、环境或会话的旧计划。
            let rt = app.state::<scm::Runtime>();
            let current = deployment::discover(&rt, &project_id).await;
            let error = match current {
                Ok(ms) if batch.iter().all(|p| ms.contains(&p.module)) => None,
                Ok(_) => Some("SCM 映射或环境已变化，请重新预检".to_string()),
                Err(e) => Some(e),
            };
            if let Some(e) = error {
                for m in &batch {
                    update(&job, &m.module.module_name, |i| {
                        i.status = "failed".into();
                        i.message = redact(&e);
                    })
                }
                return;
            }
            let mut jobs = vec![];
            for m in batch {
                let n = m.module.module_name.clone();
                jobs.push((
                    n,
                    tauri::async_runtime::spawn(one(app.clone(), job.clone(), m)),
                ));
            }
            for (n, h) in jobs {
                let result = h
                    .await
                    .map_err(|_| "执行任务异常，请核对 SCM".to_string())
                    .and_then(|r| r);
                if let Err(e) = result {
                    update(&job, &n, |i| {
                        i.status = "failed".into();
                        i.message = redact(&e);
                    });
                }
            }
        }
    })
    .await;
}
// 所有同批任务完成后才允许下一批；人工核实不会重新派发已运行的任务。
async fn schedule<T, F, Fut>(job: Arc<Job>, batches: Vec<Vec<T>>, mut run_batch: F)
where
    F: FnMut(Vec<T>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    for batch in batches {
        run_batch(batch).await;
        loop {
            let waiting = {
                let mut s = job.state.lock().unwrap();
                let waiting = s.view.items.iter().any(|i| i.status == "unverified");
                s.view.status = if waiting { "unverified" } else { "running" }.into();
                waiting
            };
            if !waiting {
                break;
            }
            job.confirmation.notified().await;
        }
        if job
            .state
            .lock()
            .unwrap()
            .view
            .items
            .iter()
            .any(|i| i.status == "failed")
        {
            break;
        }
    }
    let mut s = job.state.lock().unwrap();
    let failed = s.view.items.iter().any(|i| i.status == "failed");
    for i in &mut s.view.items {
        if i.status == "pending" {
            i.status = "skipped".into();
            i.message = "前序批次失败，未执行".into();
        }
    }
    s.view.status = if failed { "failed" } else { "success" }.into();
}

// 保留任务最近的诊断内容，不导出认证头、Cookie、凭据和私钥。
pub(crate) fn redact(text: &str) -> String {
    static SECRET: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)(authorization|cookie|password|passwd|token|secret|api[_-]?key|://[^/\s]+:[^/\s]+@)").unwrap()
    });
    static KEY: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?s)-----BEGIN [^-]*PRIVATE KEY-----.*?(?:-----END [^-]*PRIVATE KEY-----|$)",
        )
        .unwrap()
    });
    KEY.replace_all(text, "[私钥已隐藏]")
        .lines()
        .map(|line| {
            if SECRET.is_match(line) {
                "[敏感行已隐藏]".into()
            } else {
                line.chars()
                    .filter(|c| !c.is_control() || *c == '\t')
                    .collect::<String>()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
pub fn export_log(
    app: &AppHandle,
    task_id: String,
    module_name: String,
    stage: String,
) -> Result<Export> {
    let job = job(app, &task_id)?;
    let key = (module_name, stage);
    let (item, mut log, run) = {
        let s = job.state.lock().unwrap();
        if let Some(f) = s.exports.get(&key) {
            return Ok(Export {
                file_path: f.path().to_string_lossy().into_owned(),
            });
        }
        let item = s
            .view
            .items
            .iter()
            .find(|i| i.module_name == key.0)
            .cloned()
            .ok_or("未找到任务模块")?;
        if item.stage == key.1 && item.status == "running" {
            return Err("该阶段仍在运行，请稍后导出".into());
        }
        (
            item,
            s.logs.get(&key).cloned().unwrap_or_default(),
            s.runs.get(&key).cloned(),
        )
    };
    // 增量补读中断的本次日志；绝不重启编译/部署，不用固定 Maven 日志覆盖执行时的快照。
    let mut complete = run.as_ref().is_some_and(|r| r.2);
    let log_id = run
        .as_ref()
        .and_then(|r| r.0.log_id.clone())
        .unwrap_or_default();
    if let Some((ref source, mut offset, false)) = run {
        if source.log_id.is_some() {
            let rt = app.state::<scm::Runtime>();
            tauri::async_runtime::block_on(async {
                let deadline = Instant::now() + Duration::from_secs(25);
                for _ in 0..8 {
                    if Instant::now() >= deadline {
                        break;
                    }
                    let chunk = match deployment::poll(&rt, source, offset).await {
                        Ok(c) => c,
                        Err(e) => {
                            truncate_log(&mut log, &format!("\n补读 SCM 日志失败：{e}\n"));
                            break;
                        }
                    };
                    truncate_log(&mut log, &chunk.text);
                    complete = chunk.success.is_some();
                    if complete || chunk.next_offset <= offset {
                        break;
                    }
                    offset = chunk.next_offset;
                }
            });
        }
    }
    if log.is_empty() && (item.stage != key.1 || item.message.is_empty()) {
        return Err("本次任务没有该阶段的日志".into());
    }
    let note = if key.1 == "maven" {
        "（固定日志，归属需核对）"
    } else {
        ""
    };
    let mut file = tempfile::Builder::new()
        .prefix("devdock-scm-")
        .suffix(".log")
        .tempfile()
        .map_err(|_| "无法创建私有临时文件")?;
    writeln!(
        file,
        "SCM {} / {} / {}{}\n运行标识：{}；日志{}\n{}\n{}",
        job.project,
        key.0,
        key.1,
        note,
        log_id,
        if complete {
            "已结束"
        } else {
            "可能不完整，请核对 SCM"
        },
        if item.stage == key.1 {
            &item.message
        } else {
            ""
        },
        redact(&log)
    )
    .map_err(|_| "写入临时日志失败")?;
    let path = file.path().to_string_lossy().into_owned();
    let mut s = job.state.lock().unwrap();
    if complete {
        let entry = s.exports.entry(key).or_insert(file);
        return Ok(Export {
            file_path: entry.path().to_string_lossy().into_owned(),
        });
    }
    // 不完整的快照允许下次继续读取；本文件保留至任务清理。
    if s.partial_exports.len() >= 32 {
        s.partial_exports.remove(0);
    }
    s.partial_exports.push(file);
    Ok(Export { file_path: path })
}

pub fn latest(app: &AppHandle, project_id: &str) -> Option<String> {
    app.state::<Runtime>()
        .0
        .lock()
        .unwrap()
        .tasks
        .iter()
        .filter(|(_, j)| j.project == project_id)
        .max_by_key(|(_, j)| j.created)
        .map(|(id, _)| id.clone())
}
pub fn confirm(app: &AppHandle, id: &str, name: &str, success: bool) -> Result<()> {
    let job = job(app, id)?;
    let mut s = job.state.lock().unwrap();
    let item = s
        .view
        .items
        .iter_mut()
        .find(|i| i.module_name == name && i.status == "unverified" && i.stage == "maven")
        .ok_or("该模块未等待人工核实")?;
    item.status = if success { "success" } else { "failed" }.into();
    item.message = "已人工核实 Maven 发布结果".into();
    drop(s);
    job.confirmation.notify_one();
    Ok(())
}
pub fn open_log(app: &AppHandle, id: String, name: String, stage: String) -> Result<()> {
    let view = status(app, id)?;
    let item = view
        .items
        .iter()
        .find(|i| i.module_name == name && i.stage == stage)
        .ok_or("未找到该任务阶段")?;
    let url = reqwest::Url::parse(&item.log_url).map_err(|_| "此阶段没有 SCM 日志页面")?;
    if url.scheme() != "https"
        || url.path() != "/kpi/project/log"
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("日志地址无效".into());
    }
    #[cfg(target_os = "macos")]
    let launcher = "open";
    #[cfg(target_os = "windows")]
    let launcher = "rundll32.exe";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let launcher = "xdg-open";
    let mut cmd = std::process::Command::new(launcher);
    #[cfg(target_os = "windows")]
    cmd.arg("url.dll,FileProtocolHandler");
    cmd.arg(url.as_str())
        .spawn()
        .map_err(|_| "无法打开默认浏览器")?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maven_start_and_read_failures_are_distinct() {
        let reason = "SCM HTTP 200，错误码 -1：无权限";
        let starting = stage_failure(&Stage::Maven, false, reason);
        let reading = stage_failure(&Stage::Maven, true, reason);
        assert!(starting.starts_with("启动 Maven deploy 失败"));
        assert!(reading.contains("进度暂不可读"));
        assert!(reading.contains("结果未确认"));
        assert!(reading.ends_with(reason));
    }
    #[test]
    fn temporary_poll_errors_only_retry_read_and_preserve_terminal_outcome() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                for terminal in [true, false] {
                    let mut replies =
                        [Err("非 JSON".into()), Err("网络错误".into()), Ok(terminal)].into_iter();
                    let mut delays = Vec::new();
                    let observed = read_progress(
                        || std::future::ready(replies.next().unwrap()),
                        |_, delay| delays.push(delay),
                    )
                    .await;
                    assert_eq!(delays, [2, 4]);
                    assert_eq!(observed, terminal);
                }
            });
    }
    fn mock_job() -> Arc<Job> {
        Arc::new(Job {
            project: "1".into(),
            created: Instant::now(),
            confirmation: Default::default(),
            state: Mutex::new(JobState {
                view: Status {
                    status: "running".into(),
                    items: ["a", "b", "c"]
                        .iter()
                        .map(|n| Item {
                            module_name: n.to_string(),
                            action: "compile".into(),
                            stage: "compile".into(),
                            status: "pending".into(),
                            message: String::new(),
                            log_url: String::new(),
                            start_failed: false,
                        })
                        .collect(),
                },
                logs: Default::default(),
                exports: Default::default(),
                runs: Default::default(),
                partial_exports: vec![],
            }),
        })
    }
    #[test]
    fn batch_failure_skips_later_services() {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let job = mock_job();
                schedule(job.clone(), vec![vec!["a", "b"], vec!["c"]], |b| {
                    assert_eq!(b, ["a", "b"]);
                    update(&job, "a", |i| i.status = "failed".into());
                    update(&job, "b", |i| i.status = "success".into());
                    async {}
                })
                .await;
                let s = job.state.lock().unwrap();
                assert_eq!(s.view.status, "failed");
                assert_eq!(s.view.items[2].status, "skipped");
            });
    }
    #[test]
    fn fixed_log_waits_for_confirmation_before_next_batch() {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let job = mock_job();
                let runner = job.clone();
                let worker = tokio::spawn(async move {
                    schedule(runner.clone(), vec![vec!["a"], vec!["b", "c"]], |batch| {
                        for n in batch {
                            update(&runner, n, |i| {
                                i.status = if n == "a" { "unverified" } else { "success" }.into()
                            });
                        }
                        async {}
                    })
                    .await;
                });
                tokio::task::yield_now().await;
                {
                    let state = job.state.lock().unwrap();
                    assert_eq!(state.view.status, "unverified");
                    assert_eq!(state.view.items[1].status, "pending");
                }
                update(&job, "a", |i| i.status = "success".into());
                job.confirmation.notify_one();
                worker.await.unwrap();
                assert_eq!(job.state.lock().unwrap().view.status, "success");
            });
    }
    #[test]
    fn reject_unknown_actions_and_keep_stage_order() {
        assert!(stages("custom").is_err());
        assert_eq!(
            stages("compile-release")
                .unwrap()
                .iter()
                .map(|s| s.0)
                .collect::<Vec<_>>(),
            ["compile", "release"]
        );
    }
    #[test]
    fn trim_at_character_boundary() {
        let mut s = String::new();
        truncate_log(&mut s, &"中".repeat(MAX_LOG));
        assert!(s.starts_with("[仅保留最近日志]"));
        assert!(s.len() < MAX_LOG + 32);
    }
    #[test]
    fn export_omits_credentials() {
        let log="编译失败\nAuthorization: Bearer abc\n-----BEGIN PRIVATE KEY-----\nkeydata\n-----END PRIVATE KEY-----\n原因";
        let safe = redact(log);
        assert!(safe.contains("编译失败"));
        assert!(!safe.contains("abc"));
        assert!(!safe.contains("keydata"));
    }
}
