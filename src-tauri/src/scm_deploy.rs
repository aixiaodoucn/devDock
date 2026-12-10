//! 测试 SCM 部署队列。计划只读，确认后按批次执行；不因超时重新提交远端操作。
use crate::scm::{
    self,
    deployment::{self, DeployModule, LogOutcome, Stage},
};
use crate::{build_history::now_ms, scm_deploy_history as history};
use futures_util::{future, FutureExt};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    future::{poll_fn, Future},
    io::Write,
    panic::AssertUnwindSafe,
    sync::{Arc, LazyLock, Mutex},
    task::Poll,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};
use tokio::sync::watch;
use uuid::Uuid;

type Result<T> = std::result::Result<T, String>;
const MAX_MODULES: usize = 32;
const MAX_PARALLEL: usize = 4;
const MAX_LOG: usize = 128 * 1024;
const MAVEN_LOG_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const ORDINARY_LOG_READ_TIMEOUT: Duration = Duration::from_secs(120);
const RELEASE_LOG_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_url: Option<String>,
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
impl Store {
    fn project_active(&self, project: &str) -> bool {
        self.tasks
            .values()
            .any(|job| job.project == project && active(&job.state.lock().unwrap().view.status))
    }
}
struct Job {
    app: Option<AppHandle>,
    project: String,
    created: Instant,
    state: Mutex<JobState>,
    confirmation: tokio::sync::Notify,
    cancelled: watch::Sender<bool>,
    log_refresh: watch::Sender<()>,
    history: Option<JobHistory>,
}
struct JobHistory {
    store: Arc<history::Store>,
    task_id: String,
    started_at: u64,
}
fn deployment_notification(
    previous: &str,
    next: &str,
    items: &[Item],
) -> Option<(bool, &'static str)> {
    if previous == next {
        return None;
    }
    match next {
        "blocked" => Some((false, "任务已暂停，请检查失败模块后重试或人工确认。")),
        "unverified" => Some((false, "任务已暂停，请核实 SCM 执行结果后继续。")),
        "success" => {
            // 人工确认编译阶段可结束整个模块，计划中的发布阶段可能没有执行。
            let complete = items.iter().all(|item| {
                item.status == "success"
                    && stages(&item.action)
                        .ok()
                        .and_then(|s| s.last())
                        .is_some_and(|(last, _)| *last == item.stage)
            });
            if complete {
                Some((true, "所有模块已完成。"))
            } else {
                Some((false, "任务已结束，部分计划阶段未执行，请核对部署记录。"))
            }
        }
        _ => None,
    }
}

impl Job {
    // 调度和人工确认共用此入口；只在任务级状态变化时投递。
    fn set_status(&self, state: &mut JobState, next: &str) {
        let notice = deployment_notification(&state.view.status, next, &state.view.items);
        state.view.status = next.into();
        if let (Some(app), Some((successful, body))) = (&self.app, notice) {
            let title = format!("SCM 编译部署 · {}", self.project);
            crate::task_notification::send(app, successful, &title, body);
        }
    }

    // 持有任务状态锁时保存，避免并行模块的旧快照覆盖新状态。
    fn save_history(&self, state: &JobState) {
        let Some(history) = &self.history else {
            return;
        };
        let view = &state.view;
        let record = history::Record {
            task_id: history.task_id.clone(),
            project_id: self.project.clone(),
            started_at: history.started_at,
            ended_at: (!active(&view.status)).then(now_ms),
            status: view.status.clone(),
            items: view
                .items
                .iter()
                .map(|item| history::HistoryItem {
                    module_name: item.module_name.clone(),
                    action: item.action.clone(),
                    stage: item.stage.clone(),
                    status: item.status.clone(),
                })
                .collect(),
        };
        if let Err(error) = history.store.save(record) {
            let _ = writeln!(
                std::io::stderr(),
                "SCM 部署历史保存失败（{}）：{error}",
                history.task_id
            );
        }
    }
}
struct JobState {
    view: Status,
    logs: HashMap<(String, String), String>,
    partial_exports: Vec<tempfile::NamedTempFile>,
    runs: HashMap<(String, String), (deployment::Run, u64, bool)>,
    exports: HashMap<(String, String), tempfile::NamedTempFile>,
    attempts: HashMap<(String, String), u32>,
    compile_markers: HashMap<String, deployment::Run>,
    pending_retry: Option<String>,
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
pub(super) fn active(status: &str) -> bool {
    status == "running" || paused(status)
}
fn paused(status: &str) -> bool {
    matches!(status, "blocked" | "unverified")
}
fn pause_status(items: &[Item]) -> Option<&'static str> {
    if items.iter().any(|i| i.status == "failed") {
        Some("blocked")
    } else if items.iter().any(|i| i.status == "unverified") {
        Some("unverified")
    } else {
        None
    }
}
pub fn execute(app: &AppHandle, plan_id: String) -> Result<String> {
    let runtime = app.state::<Runtime>();
    let mut db = runtime.0.lock().unwrap();
    let (created, p) = db.plans.remove(&plan_id).ok_or("计划已执行或不存在")?;
    if created.elapsed() >= PLAN_TTL {
        return Err("计划已过期，请重新预检".into());
    }
    if db.project_active(&p.project_id) {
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
            project_url: None,
            start_failed: false,
        })
        .collect();
    let id = Uuid::new_v4().to_string();
    let job = Arc::new(Job {
        app: Some(app.clone()),
        project: p.project_id.clone(),
        created: Instant::now(),
        history: Some(JobHistory {
            store: app.state::<Arc<history::Store>>().inner().clone(),
            task_id: id.clone(),
            started_at: now_ms(),
        }),
        state: Mutex::new(JobState {
            view: Status {
                status: "running".into(),
                items,
            },
            logs: HashMap::new(),
            partial_exports: Vec::new(),
            runs: HashMap::new(),
            exports: HashMap::new(),
            attempts: HashMap::new(),
            compile_markers: HashMap::new(),
            pending_retry: None,
        }),
        confirmation: Default::default(),
        cancelled: watch::Sender::new(false),
        log_refresh: watch::Sender::new(()),
    });
    job.save_history(&job.state.lock().unwrap());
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
pub fn refresh_logs(app: &AppHandle, task_id: &str) -> Result<()> {
    // 只唤醒现有轮询，由持有本次运行及偏移的阶段继续读取。
    job(app, task_id)?.log_refresh.send_replace(());
    Ok(())
}
pub fn cancel(app: &AppHandle, task_id: &str) -> Result<Status> {
    let job = job(app, task_id)?;
    Ok(cancel_job(&job))
}
fn cancel_job(job: &Job) -> Status {
    let mut s = job.state.lock().unwrap();
    if active(&s.view.status) {
        for i in &mut s.view.items {
            match i.status.as_str() {
                "running" | "unverified" => {
                    i.status = "cancelled".into();
                    i.message = "已在 Dev Dock 本地取消；SCM 可能仍在运行，请到 SCM 核对。".into();
                }
                "pending" => {
                    i.status = "skipped".into();
                    i.message = "任务已在本地取消，未执行".into();
                }
                _ => {}
            }
        }
        s.pending_retry = None;
        job.set_status(&mut s, "cancelled");
        job.cancelled.send_replace(true);
        job.save_history(&s);
    }
    s.view.clone()
}
async fn until_cancelled<T>(job: &Job, work: impl Future<Output = T>) -> Option<T> {
    let mut signal = job.cancelled.subscribe();
    let cancelled = async move {
        let _ = signal.wait_for(|cancelled| *cancelled).await;
    };
    futures_util::pin_mut!(cancelled, work);
    match future::select(cancelled, work).await {
        future::Either::Left(_) => None,
        future::Either::Right((result, _)) => Some(result),
    }
}
async fn guarded_write<T>(job: &Job, request: impl Future<Output = Result<T>>) -> Result<T> {
    futures_util::pin_mut!(request);
    poll_fn(|cx| {
        // 每次推进写请求都与本地取消互斥（不跨 await 持锁）。此前交给 HTTP 层的请求可能已到 SCM。
        let s = job.state.lock().unwrap();
        if !active(&s.view.status) {
            return Poll::Ready(Err("任务已结束，不再提交 SCM 操作".into()));
        }
        request.as_mut().poll(cx)
    })
    .await
}
fn update(job: &Job, name: &str, f: impl FnOnce(&mut Item)) {
    let mut s = job.state.lock().unwrap();
    if !active(&s.view.status) {
        return;
    }
    if let Some(i) = s.view.items.iter_mut().find(|i| i.module_name == name) {
        let previous_status = i.status.clone();
        f(i);
        // 轮询只更新提示或日志链接时，无需写入历史。
        if i.status != previous_status {
            job.save_history(&s);
        }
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
async fn wait_for_log_poll(refresh: &mut watch::Receiver<()>, delay: Duration) {
    let _ = tokio::time::timeout(delay, refresh.changed()).await;
}

// 重试范围只包含读操作；启动请求在此循环之外，偏移只在成功读取后推进。
async fn read_progress<T, F, Fut>(
    refresh: &mut watch::Receiver<()>,
    offset: u64,
    stage: Stage,
    mut read: F,
    mut report: impl FnMut(&str, u64),
) -> Result<T>
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    // 本次读取涵盖已经收到的刷新；读取期间的新信号可跳过下一次等待。
    refresh.borrow_and_update();
    let mut result = read(offset).await;
    // 普通阶段只限制连续读失败，成功读即返回，下轮从头计时。
    let deadline =
        (stage != Stage::Maven).then(|| tokio::time::Instant::now() + ORDINARY_LOG_READ_TIMEOUT);
    let mut delay = 2;
    while let Err(reason) = result {
        if matches!(
            reason.as_str(),
            deployment::MAVEN_LOG_RESPONSE_TOO_LARGE | deployment::INVALID_LOG_OFFSET
        ) || deadline.is_some_and(|at| tokio::time::Instant::now() >= at)
        {
            return Err(reason);
        }
        report(&reason, delay);
        let retry = async {
            wait_for_log_poll(refresh, Duration::from_secs(delay)).await;
            // 即使同时收到刷新，也不在窗口耗尽后发新请求。
            if deadline.is_some_and(|at| tokio::time::Instant::now() >= at) {
                return None;
            }
            refresh.borrow_and_update();
            Some(read(offset).await)
        };
        result = match deadline {
            Some(at) => tokio::time::timeout_at(at, retry).await.ok().flatten(),
            None => retry.await,
        }
        .ok_or(reason)?;
        delay = (delay * 2).min(30);
    }
    result
}
struct ReleaseLogIdle(tokio::time::Instant);

impl ReleaseLogIdle {
    fn new() -> Self {
        Self(tokio::time::Instant::now() + RELEASE_LOG_IDLE_TIMEOUT)
    }

    // None 表示无进展到期；读取本身的失败仍交给原有错误处理。
    async fn read(
        &mut self,
        offset: u64,
        read: impl Future<Output = Result<deployment::LogChunk>>,
    ) -> Option<Result<deployment::LogChunk>> {
        // 到期时即使收到刷新，也不启动下一次读取。
        if tokio::time::Instant::now() >= self.0 {
            return None;
        }
        let result = tokio::time::timeout_at(self.0, read).await.ok()?;
        if let Ok(chunk) = &result {
            let now = tokio::time::Instant::now();
            // 到期时已返回的明确终态优先，不采纳迟到的非终态回包。
            if chunk.outcome.is_none() && now >= self.0 {
                return None;
            }
            if chunk.next_offset > offset {
                self.0 = now + RELEASE_LOG_IDLE_TIMEOUT;
            }
        }
        Some(result)
    }

    async fn wait(&self, refresh: &mut watch::Receiver<()>) {
        let wait = wait_for_log_poll(refresh, Duration::from_secs(1));
        let _ = tokio::time::timeout_at(self.0, wait).await;
    }
}

fn remaining_stages(action: &str, first_stage: &str) -> Result<&'static [(&'static str, Stage)]> {
    let stages = stages(action)?;
    let first = if first_stage.is_empty() {
        0
    } else {
        stages
            .iter()
            .position(|(label, _)| *label == first_stage)
            .ok_or("部署模块的阶段无效")?
    };
    Ok(&stages[first..])
}
fn start_attempt(job: &Job, module: &DeployModule, label: &str, stage: &Stage) -> Result<()> {
    let name = &module.module_name;
    let mut s = job.state.lock().unwrap();
    if !active(&s.view.status) {
        return Err("任务已结束".into());
    }
    let i = s
        .view
        .items
        .iter_mut()
        .find(|i| i.module_name == *name)
        .ok_or("未找到任务模块")?;
    i.stage = label.into();
    i.status = "running".into();
    i.log_url = module.log_url(stage.clone());
    i.project_url = None;
    i.start_failed = false;
    i.message.clear();
    // 重试只清理本阶段缓存；此前已完成阶段和已交付的导出文件不受影响。
    let key = (name.clone(), label.into());
    *s.attempts.entry(key.clone()).or_default() += 1;
    s.logs.remove(&key);
    s.runs.remove(&key);
    if let Some(file) = s.exports.remove(&key) {
        keep_snapshot(&mut s, file);
    }
    job.save_history(&s);
    Ok(())
}
fn maven_unverified(job: &Job, module: &DeployModule, reason: &str) {
    // 无法关联日志时暂停后续批次，等待人工核对。
    update(job, &module.module_name, |item| {
        item.status = "unverified".into();
        item.project_url = module.project_url();
        item.message = format!("Maven deploy 已启动，{reason}，请到 SCM 核对结果。");
    });
}
fn ordinary_unverified(job: &Job, key: &(String, String), reason: &str, message: &str) {
    // 导出日志保留脱敏诊断，但不把协议错误显示为部署结果。
    let diagnostic = format!("\nSCM 日志读取已暂停：{}\n", redact(reason));
    {
        let mut state = job.state.lock().unwrap();
        if !active(&state.view.status) {
            return;
        }
        truncate_log(state.logs.entry(key.clone()).or_default(), &diagnostic);
    }
    update(job, &key.0, |item| {
        item.status = "unverified".into();
        item.message = message.into();
    });
}
async fn one(app: AppHandle, job: Arc<Job>, m: Planned) -> Result<()> {
    let rt = app.state::<scm::Runtime>();
    let name = &m.module.module_name;
    let (first_stage, compile_marker) = {
        let s = job.state.lock().unwrap();
        let item = s
            .view
            .items
            .iter()
            .find(|i| i.module_name == *name)
            .ok_or("未找到任务模块")?;
        (item.stage.clone(), s.compile_markers.get(name).cloned())
    };
    for &(label, ref stage) in remaining_stages(&m.action, &first_stage)? {
        if label == "compile" {
            if let Some(run) = &compile_marker {
                // 编译本身已成功，重试只补写完成标记，不重新启动编译。
                update(&job, name, |i| {
                    i.status = "running".into();
                    i.message.clear();
                });
                finish_compile(&rt, &job, run, name).await?;
                continue;
            }
        }
        start_attempt(&job, &m.module, label, stage)?;
        let run = guarded_write(&job, deployment::start(&rt, &m.module, stage.clone()))
            .await
            .map_err(|e| {
                // 启动被拒绝时直接展示原因，不把模块日志入口当成本次运行的日志。
                update(&job, name, |i| i.start_failed = true);
                stage_failure(stage, false, &e)
            })?;
        let key = (name.clone(), label.to_string());
        let is_maven = stage == &Stage::Maven;
        let mut offset = run.maven_offset.unwrap_or(0);
        job.state
            .lock()
            .unwrap()
            .runs
            .insert(key.clone(), (run.clone(), offset, false));
        update(&job, name, |i| i.log_url = run.log_url.clone());
        if is_maven && run.maven_offset.is_none() {
            maven_unverified(&job, &m.module, "无法取得提交前的日志偏移");
            return Ok(());
        }
        let mut refresh = job.log_refresh.subscribe();
        let mut maven_result = deployment::MavenResult::default();
        let mut deadline = tokio::time::Instant::now() + MAVEN_LOG_IDLE_TIMEOUT;
        let mut release_idle = (*stage == Stage::Release).then(ReleaseLogIdle::new);
        loop {
            let read = read_progress(
                &mut refresh,
                offset,
                *stage,
                |offset| deployment::poll(&rt, &run, offset),
                |reason, delay| {
                    update(&job, name, |i| {
                        i.message = if is_maven {
                            format!(
                                "{}；{delay} 秒后重读",
                                stage_failure(stage, true, &redact(reason))
                            )
                        } else {
                            "暂时无法读取 SCM 进度，正在重试。".into()
                        };
                    });
                },
            );
            let chunk = if is_maven {
                tokio::time::timeout_at(deadline, read)
                    .await
                    .unwrap_or_else(|_| Err("120 秒内未读到新的发布日志".into()))
            } else if let Some(idle) = &mut release_idle {
                let Some(result) = idle.read(offset, read).await else {
                    ordinary_unverified(
                        &job,
                        &key,
                        "发布日志偏移连续 5 分钟未前进，未取得终态",
                        "已连续 5 分钟没有新的发布日志，无法确认结果。请到 SCM 核实本次部署。",
                    );
                    return Ok(());
                };
                result
            } else {
                read.await
            };
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(reason) => {
                    if is_maven {
                        maven_unverified(&job, &m.module, &reason);
                    } else {
                        ordinary_unverified(
                            &job,
                            &key,
                            &reason,
                            "持续无法读取 SCM 日志，请核实本次操作结果。",
                        );
                    }
                    return Ok(());
                }
            };
            update(&job, name, |i| i.message.clear());
            let advanced = chunk.next_offset > offset;
            let outcome = if is_maven && advanced {
                deadline = tokio::time::Instant::now() + MAVEN_LOG_IDLE_TIMEOUT;
                maven_result
                    .observe(&chunk.text, name, &m.module.project_id, &m.module.branch)
                    .map(LogOutcome::from)
            } else {
                chunk.outcome
            };
            if advanced || outcome.is_some() {
                let mut s = job.state.lock().unwrap();
                truncate_log(
                    s.logs.entry((name.clone(), label.into())).or_default(),
                    &chunk.text,
                );
            }
            if let Some(saved) = job.state.lock().unwrap().runs.get_mut(&key) {
                saved.1 = chunk.next_offset;
                saved.2 = outcome.is_some();
            }
            offset = chunk.next_offset;
            if is_maven && maven_result.uncertain() {
                maven_unverified(&job, &m.module, "日志出现其他发布，无法确认本轮结果");
                return Ok(());
            }
            match outcome {
                Some(LogOutcome::Success) => break,
                Some(LogOutcome::Failed(reason)) => {
                    return Err(
                        reason.unwrap_or_else(|| format!("SCM 报告{label}失败，请查看日志"))
                    );
                }
                None => {}
            }
            if let Some(idle) = &release_idle {
                idle.wait(&mut refresh).await;
            } else {
                wait_for_log_poll(&mut refresh, Duration::from_secs(1)).await;
            }
        }
        if label == "compile" {
            job.state
                .lock()
                .unwrap()
                .compile_markers
                .insert(name.clone(), run.clone());
            finish_compile(&rt, &job, &run, name).await?;
        }
    }
    update(&job, name, |i| i.status = "success".into());
    Ok(())
}
async fn finish_compile(
    rt: &scm::Runtime,
    job: &Job,
    run: &deployment::Run,
    name: &str,
) -> Result<()> {
    guarded_write(job, deployment::finish_compile(rt, run))
        .await
        .map_err(|e| format!("编译成功，但设置 SCM 编译完成标记失败：{e}"))?;
    job.state.lock().unwrap().compile_markers.remove(name);
    Ok(())
}
async fn drive(app: AppHandle, job: Arc<Job>, plan: Prepared) {
    let project_id = plan.project_id;
    schedule(
        job.clone(),
        plan.batches,
        |m| &m.module.module_name,
        |batch| {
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
                // 同批 future 归调度器持有，取消时一起丢弃，不遗留分离运行的 SCM 写入。
                future::join_all(batch.into_iter().map(|m| {
                    let app = app.clone();
                    let job = job.clone();
                    async move {
                        let n = m.module.module_name.clone();
                        let result = AssertUnwindSafe(one(app, job.clone(), m))
                            .catch_unwind()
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
                }))
                .await;
            }
        },
    )
    .await;
}
// 所有同批任务完成后才允许下一批；人工核实不会重新派发已运行的任务。
async fn schedule<T, F, Fut>(
    job: Arc<Job>,
    batches: Vec<Vec<T>>,
    name: impl Fn(&T) -> &str,
    run_batch: F,
) where
    T: Clone,
    F: FnMut(Vec<T>) -> Fut,
    Fut: Future<Output = ()>,
{
    until_cancelled(&job, run_batches(&job, batches, name, run_batch)).await;
}
async fn run_batches<T, F, Fut>(
    job: &Job,
    batches: Vec<Vec<T>>,
    name: impl Fn(&T) -> &str,
    mut run_batch: F,
) where
    T: Clone,
    F: FnMut(Vec<T>) -> Fut,
    Fut: Future<Output = ()>,
{
    for batch in batches {
        run_batch(batch.clone()).await;
        loop {
            let (retry, waiting) = {
                let mut s = job.state.lock().unwrap();
                if !active(&s.view.status) {
                    return;
                }
                let retry = s.pending_retry.take();
                let waiting = retry
                    .is_none()
                    .then(|| pause_status(&s.view.items))
                    .flatten();
                let status = waiting.unwrap_or("running");
                if s.view.status != status {
                    job.set_status(&mut s, status);
                    job.save_history(&s);
                }
                (retry, waiting.is_some())
            };
            if let Some(retry) = retry {
                // 只重跑本批被用户选中的失败模块，并经过原有预检。
                if let Some(item) = batch.iter().find(|item| name(item) == retry) {
                    run_batch(vec![item.clone()]).await;
                }
            } else if waiting {
                job.confirmation.notified().await;
            } else {
                break;
            }
        }
    }
    let mut s = job.state.lock().unwrap();
    if active(&s.view.status) {
        job.set_status(&mut s, "success");
        job.save_history(&s);
    }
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
    let (item, mut log, run, attempt) = {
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
            s.attempts.get(&key).copied(),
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
            tauri::async_runtime::block_on(until_cancelled(&job, async {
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
                    complete = chunk.outcome.is_some();
                    if complete || chunk.next_offset <= offset {
                        break;
                    }
                    offset = chunk.next_offset;
                }
            }));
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
    if complete && attempt == s.attempts.get(&key).copied() {
        let entry = s.exports.entry(key).or_insert(file);
        return Ok(Export {
            file_path: entry.path().to_string_lossy().into_owned(),
        });
    }
    // 不完整或已被新尝试替代的快照不作为本阶段导出缓存。
    keep_snapshot(&mut s, file);
    Ok(Export { file_path: path })
}
fn keep_snapshot(s: &mut JobState, file: tempfile::NamedTempFile) {
    if s.partial_exports.len() >= 32 {
        s.partial_exports.remove(0);
    }
    s.partial_exports.push(file);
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
    confirm_job(&job, name, success)
}
fn confirm_job(job: &Job, name: &str, success: bool) -> Result<()> {
    let mut s = job.state.lock().unwrap();
    let task_paused = paused(&s.view.status);
    let item = s
        .view
        .items
        .iter_mut()
        .find(|i| {
            i.module_name == name
                && (i.status == "unverified" || (task_paused && success && i.status == "failed"))
        })
        .ok_or("该模块未等待人工处理")?;
    item.status = if success { "success" } else { "failed" }.into();
    item.message = if success {
        "已人工确认此模块完成"
    } else {
        "已人工确认该阶段失败，可选择重试或处理完成后继续"
    }
    .into();
    if task_paused {
        let next = pause_status(&s.view.items).unwrap_or("running");
        job.set_status(&mut s, next);
    }
    job.save_history(&s);
    drop(s);
    job.confirmation.notify_one();
    Ok(())
}
pub fn retry(app: &AppHandle, id: &str, name: &str) -> Result<()> {
    let job = job(app, id)?;
    request_retry(&job, name)
}
fn request_retry(job: &Job, name: &str) -> Result<()> {
    let mut s = job.state.lock().unwrap();
    if !paused(&s.view.status) {
        return Err("请等待同批任务结束后再重试".into());
    }
    if !s
        .view
        .items
        .iter()
        .any(|i| i.module_name == name && i.status == "failed")
    {
        return Err("只能重试当前批次中失败的模块；待核实时请先确认结果".into());
    }
    s.pending_retry = Some(name.into());
    job.set_status(&mut s, "running");
    job.save_history(&s);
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
    let (address, expected_path) = match item.project_url.as_deref() {
        Some(address) => (address, "/kpi/project/project"),
        None => (item.log_url.as_str(), "/kpi/project/log"),
    };
    let url = reqwest::Url::parse(address).map_err(|_| "此阶段没有可打开的 SCM 页面")?;
    if url.scheme() != "https"
        || url.path() != expected_path
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("SCM 页面地址无效".into());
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
    fn deployment_notifications_follow_state_transitions() {
        let job = mock_job();
        let mut state = job.state.lock().unwrap();
        for (before, after, expected) in [
            ("running", "blocked", Some(false)),
            ("blocked", "blocked", None),
            ("blocked", "unverified", Some(false)),
            ("unverified", "unverified", None),
            ("unverified", "running", None),
            ("running", "cancelled", None),
        ] {
            assert_eq!(
                deployment_notification(before, after, &state.view.items).map(|n| n.0),
                expected
            );
        }
        for item in &mut state.view.items {
            item.status = "success".into();
            item.action = "compile-release".into();
            item.stage = "release".into();
        }
        assert!(
            deployment_notification("running", "success", &state.view.items)
                .unwrap()
                .0
        );
        state.view.items[0].stage = "compile".into();
        assert!(
            !deployment_notification("running", "success", &state.view.items)
                .unwrap()
                .0
        );
        state.view.items[0].stage = "release".into();
        state.view.items[0].status = "skipped".into();
        assert!(
            !deployment_notification("running", "success", &state.view.items)
                .unwrap()
                .0
        );
        assert!(deployment_notification("blocked", "cancelled", &state.view.items).is_none());
    }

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
                    let signal = watch::Sender::new(());
                    let mut refresh = signal.subscribe();
                    let observed = read_progress(
                        &mut refresh,
                        0,
                        Stage::Release,
                        |_| std::future::ready(replies.next().unwrap()),
                        |_, delay| delays.push(delay),
                    )
                    .await;
                    assert_eq!(delays, [2, 4]);
                    assert_eq!(observed, Ok(terminal));
                }
            });
    }
    #[test]
    fn ordinary_poll_stops_after_120_seconds_of_errors_even_with_refresh() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let signal = watch::Sender::new(());
                let mut refresh = signal.subscribe();
                let reason = "SCM HTTP 200：非 JSON";
                let read = read_progress(
                    &mut refresh,
                    42,
                    Stage::Release,
                    |offset| {
                        assert_eq!(offset, 42);
                        std::future::ready(Err::<(), _>(reason.into()))
                    },
                    |_, _| {},
                );
                futures_util::pin_mut!(read);
                assert!(futures_util::poll!(read.as_mut()).is_pending());
                tokio::time::advance(Duration::from_secs(119)).await;
                signal.send_replace(());
                assert!(futures_util::poll!(read.as_mut()).is_pending());
                tokio::time::advance(Duration::from_secs(1)).await;
                assert_eq!(
                    futures_util::poll!(read.as_mut()),
                    Poll::Ready(Err(reason.into()))
                );
            });
    }
    #[test]
    fn release_poll_stops_after_five_minutes_without_offset_progress() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                for next_offset in [0, 1] {
                    let started = tokio::time::Instant::now();
                    let signal = watch::Sender::new(());
                    let mut refresh = signal.subscribe();
                    let mut idle = ReleaseLogIdle::new();
                    let reply = |offset| {
                        std::future::ready(Ok(deployment::LogChunk {
                            text: String::new(),
                            next_offset: offset,
                            outcome: None,
                        }))
                    };
                    assert!(matches!(idle.read(0, reply(0)).await, Some(Ok(_))));
                    tokio::time::advance(Duration::from_secs(240)).await;
                    assert!(matches!(idle.read(0, reply(next_offset)).await, Some(Ok(_))));

                    let expires_at =
                        started + Duration::from_secs(if next_offset > 0 { 540 } else { 300 });
                    tokio::time::sleep_until(expires_at - Duration::from_millis(500)).await;
                    signal.send_replace(());
                    idle.wait(&mut refresh).await;
                    assert!(matches!(
                        idle.read(next_offset, reply(next_offset)).await,
                        Some(Ok(_))
                    ));
                    idle.wait(&mut refresh).await;
                    assert_eq!(tokio::time::Instant::now(), expires_at);
                    signal.send_replace(());
                    idle.wait(&mut refresh).await;
                    assert!(idle
                        .read(next_offset, async { panic!("到期后刷新不应再读日志") })
                        .await
                        .is_none());
                }
            });
    }

    #[test]
    fn release_poll_preserves_explicit_terminal_outcomes_at_idle_deadline() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                for terminal in [None, Some(true), Some(false)] {
                    let mut idle = ReleaseLogIdle::new();
                    let (complete, response) = tokio::sync::oneshot::channel();
                    let read = idle.read(42, async {
                        Ok(deployment::LogChunk {
                            text: String::new(),
                            next_offset: 42,
                            outcome: response.await.unwrap(),
                        })
                    });
                    futures_util::pin_mut!(read);
                    assert!(futures_util::poll!(read.as_mut()).is_pending());
                    tokio::time::advance(Duration::from_secs(300)).await;
                    complete.send(terminal.map(LogOutcome::from)).unwrap();
                    assert_eq!(
                        read.await.map(|chunk| chunk.unwrap().outcome),
                        terminal.map(|success| Some(LogOutcome::from(success)))
                    );
                }
            });
    }

    #[test]
    fn release_idle_deadline_bounds_an_inflight_read() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let started = tokio::time::Instant::now();
                let mut idle = ReleaseLogIdle::new();
                let result = tokio::time::timeout(
                    Duration::from_secs(301),
                    idle.read(0, std::future::pending()),
                )
                .await
                .expect("读取不应超过无进展期限");
                assert!(result.is_none());
                assert_eq!(started.elapsed(), Duration::from_secs(300));
            });
    }

    #[test]
    fn maven_size_limit_stops_read_retries() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let mut replies = [
                    Err("网络错误".into()),
                    Err(deployment::MAVEN_LOG_RESPONSE_TOO_LARGE.into()),
                ]
                .into_iter();
                let mut delays = Vec::new();
                let signal = watch::Sender::new(());
                let mut refresh = signal.subscribe();
                let result: Result<()> = read_progress(
                    &mut refresh,
                    0,
                    Stage::Maven,
                    |_| std::future::ready(replies.next().expect("超限后不应继续读取")),
                    |_, delay| delays.push(delay),
                )
                .await;
                assert_eq!(result, Err(deployment::MAVEN_LOG_RESPONSE_TOO_LARGE.into()));
                assert_eq!(delays, [2]);
            });
    }
    #[test]
    fn log_refresh_wakes_parallel_backoffs_at_the_same_offsets_and_coalesces_clicks() {
        use std::cell::Cell;

        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let signal = watch::Sender::new(());
                let mut first = signal.subscribe();
                let mut second = signal.subscribe();
                let first_reads = Cell::new(0);
                let second_reads = Cell::new(0);
                let read = |reads: &Cell<u32>, offset| {
                    reads.set(reads.get() + 1);
                    std::future::ready(if reads.get() == 3 {
                        Ok(offset)
                    } else {
                        Err("网络错误".into())
                    })
                };
                let polling = future::join(
                    read_progress(
                        &mut first,
                        64,
                        Stage::Compile,
                        |offset| {
                            assert_eq!(offset, 64);
                            read(&first_reads, offset)
                        },
                        |_, _| {},
                    ),
                    read_progress(
                        &mut second,
                        128,
                        Stage::Release,
                        |offset| {
                            assert_eq!(offset, 128);
                            read(&second_reads, offset)
                        },
                        |_, _| {},
                    ),
                );
                futures_util::pin_mut!(polling);
                let started = tokio::time::Instant::now();
                assert!(futures_util::poll!(polling.as_mut()).is_pending());
                assert_eq!((first_reads.get(), second_reads.get()), (1, 1));

                signal.send_replace(());
                signal.send_replace(());
                assert!(futures_util::poll!(polling.as_mut()).is_pending());
                assert_eq!((first_reads.get(), second_reads.get()), (2, 2));

                signal.send_replace(());
                assert_eq!(
                    futures_util::poll!(polling.as_mut()),
                    Poll::Ready((Ok(64), Ok(128)))
                );
                assert_eq!(started.elapsed(), Duration::ZERO);
            });
    }
    #[test]
    fn log_refresh_does_not_restart_an_inflight_read() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let signal = watch::Sender::new(());
                let mut refresh = signal.subscribe();
                let started = tokio::time::Instant::now();
                {
                    let (complete, response) = tokio::sync::oneshot::channel();
                    let mut response = Some(response);
                    let read = read_progress(
                        &mut refresh,
                        64,
                        Stage::Release,
                        |_| {
                            let response = response.take().expect("读取结束前不得重复请求");
                            async move { response.await.unwrap() }
                        },
                        |_, _| unreachable!(),
                    );
                    futures_util::pin_mut!(read);
                    assert!(futures_util::poll!(read.as_mut()).is_pending());
                    signal.send_replace(());
                    assert!(futures_util::poll!(read.as_mut()).is_pending());
                    complete.send(Ok(64)).unwrap();
                    assert_eq!(read.await, Ok(64));
                }
                // 如读取尚未得到终态，读取期间的刷新会跳过正常轮询间隔。
                wait_for_log_poll(&mut refresh, Duration::from_secs(1)).await;
                assert_eq!(started.elapsed(), Duration::ZERO);
            });
    }
    fn mock_job() -> Arc<Job> {
        mock_job_with_history(None)
    }
    fn mock_job_with_history(history: Option<JobHistory>) -> Arc<Job> {
        Arc::new(Job {
            app: None,
            history,
            project: "1".into(),
            created: Instant::now(),
            confirmation: Default::default(),
            cancelled: watch::Sender::new(false),
            log_refresh: watch::Sender::new(()),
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
                            project_url: None,
                            start_failed: false,
                        })
                        .collect(),
                },
                logs: Default::default(),
                exports: Default::default(),
                runs: Default::default(),
                partial_exports: vec![],
                attempts: Default::default(),
                compile_markers: Default::default(),
                pending_retry: None,
            }),
        })
    }
    #[test]
    fn scm_deploy_history_tracks_pause_resume_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(history::Store::new(dir.path()));
        let job = mock_job_with_history(Some(JobHistory {
            store: store.clone(),
            task_id: "task".into(),
            started_at: 42,
        }));
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let runner = job.clone();
                let worker = tokio::spawn(async move {
                    schedule(
                        runner.clone(),
                        vec![vec!["a"]],
                        |&n| n,
                        |_| {
                            update(&runner, "a", |i| i.status = "failed".into());
                            std::future::ready(())
                        },
                    )
                    .await;
                });
                tokio::task::yield_now().await;
                let records = store.list().unwrap();
                assert_eq!(records[0].status, "blocked");
                assert_eq!(records[0].items[0].status, "failed");
                assert_eq!(records[0].ended_at, None);
                request_retry(&job, "a").unwrap();
                assert_eq!(store.list().unwrap()[0].status, "running");
                cancel_job(&job);
                worker.await.unwrap();
            });
        let records = history::Store::new(dir.path()).list().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, "cancelled");
        assert_eq!(records[0].started_at, 42);
        assert!(records[0].ended_at.unwrap() >= 42);
        assert_eq!(records[0].items[1].status, "skipped");
    }
    #[test]
    fn scm_deploy_history_write_failure_does_not_stop_task_completion() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(history::Store::new(dir.path()));
        let job = mock_job_with_history(Some(JobHistory {
            store: store.clone(),
            task_id: "task".into(),
            started_at: 42,
        }));
        let path = dir.path().join("scm-deploy-history.json");
        std::fs::create_dir(&path).unwrap();
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(schedule(
                job.clone(),
                vec![vec!["a"]],
                |&n| n,
                |_| {
                    update(&job, "a", |i| i.status = "success".into());
                    std::future::ready(())
                },
            ));
        assert_eq!(job.state.lock().unwrap().view.status, "success");
        assert!(path.is_dir());
        std::fs::remove_dir(path).unwrap();
        let records = store.list().unwrap();
        assert_eq!(records[0].status, "success");
        assert_eq!(records[0].items[0].status, "success");
        assert!(records[0].ended_at.unwrap() >= 42);
    }
    #[test]
    fn failure_blocks_queue_until_manual_completion() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let job = mock_job();
                let runner = job.clone();
                let worker = tokio::spawn(async move {
                    schedule(
                        runner.clone(),
                        vec![vec!["a", "b"], vec!["c"]],
                        |&n| n,
                        |batch| {
                            match batch.as_slice() {
                                ["a", "b"] => {
                                    update(&runner, "a", |i| i.status = "failed".into());
                                    update(&runner, "b", |i| i.status = "success".into());
                                }
                                ["c"] => update(&runner, "c", |i| i.status = "success".into()),
                                _ => panic!("不应重新派发已人工处理的模块"),
                            }
                            async {}
                        },
                    )
                    .await;
                });
                tokio::task::yield_now().await;
                let view = job.state.lock().unwrap().view.clone();
                assert_eq!(view.status, "blocked");
                assert_eq!(view.items[2].status, "pending");
                assert!(active(&view.status));
                confirm_job(&job, "a", true).unwrap();
                tokio::time::timeout(Duration::from_secs(1), worker)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(job.state.lock().unwrap().view.status, "success");
            });
    }
    #[test]
    fn retry_waits_for_batch_and_only_runs_selected_failure() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let job = mock_job();
                let runner = job.clone();
                let (batch_done, wait) = tokio::sync::oneshot::channel();
                let worker = tokio::spawn(async move {
                    let mut wait = Some(wait);
                    let mut calls = 0;
                    schedule(
                        runner.clone(),
                        vec![vec!["a", "b"], vec!["c"]],
                        |&n| n,
                        |batch| {
                            calls += 1;
                            let runner = runner.clone();
                            let call = calls;
                            let wait = wait.take();
                            async move {
                                match call {
                                    1 => {
                                        assert_eq!(batch, ["a", "b"]);
                                        update(&runner, "a", |i| i.status = "failed".into());
                                        wait.unwrap().await.unwrap();
                                        update(&runner, "b", |i| i.status = "success".into());
                                    }
                                    2 => {
                                        assert_eq!(batch, ["a"]);
                                        update(&runner, "a", |i| i.status = "success".into());
                                    }
                                    3 => {
                                        assert_eq!(batch, ["c"]);
                                        update(&runner, "c", |i| i.status = "success".into());
                                    }
                                    _ => panic!("不应重复执行"),
                                }
                            }
                        },
                    )
                    .await;
                });
                tokio::task::yield_now().await;
                assert!(request_retry(&job, "a").is_err());
                batch_done.send(()).unwrap();
                tokio::task::yield_now().await;
                {
                    let s = job.state.lock().unwrap();
                    assert_eq!(s.view.status, "blocked");
                    assert_eq!(s.view.items[2].status, "pending");
                }
                request_retry(&job, "a").unwrap();
                assert!(request_retry(&job, "a").is_err());
                tokio::time::timeout(Duration::from_secs(1), worker)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(job.state.lock().unwrap().view.status, "success");
            });
    }
    #[test]
    fn maven_manual_failure_allows_retry_or_completion_without_scm_write() {
        let job = mock_job();
        update(&job, "a", |i| {
            i.status = "unverified".into();
            i.stage = "maven".into();
        });
        job.state.lock().unwrap().view.status = "unverified".into();
        assert!(request_retry(&job, "a").is_err());
        confirm_job(&job, "a", false).unwrap();
        assert_eq!(job.state.lock().unwrap().view.items[0].status, "failed");
        confirm_job(&job, "a", true).unwrap();
        assert_eq!(job.state.lock().unwrap().view.items[0].status, "success");
        assert!(request_retry(&job, "a").is_err());
    }
    #[test]
    fn retry_begins_at_failed_stage_only() {
        let labels = |failed_stage| {
            remaining_stages("compile-release", failed_stage)
                .unwrap()
                .iter()
                .map(|(label, _)| *label)
                .collect::<Vec<_>>()
        };
        assert_eq!(labels("release"), ["release"]);
        assert_eq!(labels("compile"), ["compile", "release"]);
        assert_eq!(labels(""), ["compile", "release"]);
    }
    #[test]
    fn unverified_release_waits_for_confirmation_and_does_not_resubmit() {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let job = mock_job();
                let runner = job.clone();
                let mut calls = 0;
                let worker = tokio::spawn(async move {
                    schedule(
                        runner.clone(),
                        vec![vec!["a"], vec!["b"]],
                        |&n| n,
                        |batch| {
                            calls += 1;
                            match (calls, batch.as_slice()) {
                                (1, ["a"]) => update(&runner, "a", |i| {
                                    i.action = "release".into();
                                    i.stage = "release".into();
                                    i.status = "unverified".into();
                                }),
                                (2, ["b"]) => {
                                    update(&runner, "b", |i| i.status = "success".into());
                                }
                                _ => panic!("人工确认不得重新提交待核实的发布"),
                            }
                            async {}
                        },
                    )
                    .await;
                });
                tokio::task::yield_now().await;
                assert_eq!(job.state.lock().unwrap().view.status, "unverified");
                assert!(request_retry(&job, "a").is_err());
                job.log_refresh.send_replace(());
                tokio::task::yield_now().await;
                assert_eq!(job.state.lock().unwrap().view.items[1].status, "pending");
                confirm_job(&job, "a", true).unwrap();
                worker.await.unwrap();
                assert_eq!(job.state.lock().unwrap().view.status, "success");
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
                    schedule(
                        runner.clone(),
                        vec![vec!["a"], vec!["b", "c"]],
                        |&n| n,
                        |batch| {
                            for n in batch {
                                update(&runner, n, |i| {
                                    i.status =
                                        if n == "a" { "unverified" } else { "success" }.into()
                                });
                            }
                            async {}
                        },
                    )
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
    fn cancel_unverified_job_stops_later_batches_and_releases_project() {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let job = mock_job();
                let mut store = Store::default();
                store.tasks.insert("old".into(), job.clone());
                let runner = job.clone();
                let worker = tokio::spawn(async move {
                    schedule(
                        runner.clone(),
                        vec![vec!["a", "b"], vec!["c"]],
                        |&n| n,
                        |batch| {
                            assert_eq!(batch, ["a", "b"]);
                            update(&runner, "a", |i| i.status = "unverified".into());
                            update(&runner, "b", |i| i.status = "success".into());
                            async {}
                        },
                    )
                    .await;
                });
                tokio::task::yield_now().await;
                assert_eq!(job.state.lock().unwrap().view.status, "unverified");
                assert!(store.project_active("1"));

                let cancelled = cancel_job(&job);
                assert_eq!(cancelled.status, "cancelled");
                assert_eq!(cancelled.items[0].status, "cancelled");
                assert!(cancelled.items[0].message.contains("SCM 可能仍在运行"));
                assert_eq!(cancelled.items[1].status, "success");
                assert_eq!(cancelled.items[2].status, "skipped");
                assert!(!store.project_active("1"));
                worker.await.unwrap();
                assert_eq!(job.state.lock().unwrap().view.status, "cancelled");
            });
    }
    #[test]
    fn cancel_drops_inflight_read_and_rejects_stale_write_and_item_update() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let job = mock_job();
                let runner = job.clone();
                let (reading, started) = tokio::sync::oneshot::channel();
                let (read_guard, dropped) = tokio::sync::oneshot::channel::<()>();
                let worker = tokio::spawn(async move {
                    let mut reading = Some(reading);
                    let mut read_guard = Some(read_guard);
                    schedule(
                        runner.clone(),
                        vec![vec!["a"], vec!["b"]],
                        |&n| n,
                        |batch| {
                            assert_eq!(batch, ["a"]);
                            update(&runner, "a", |i| i.status = "running".into());
                            let reading = reading.take().unwrap();
                            let read_guard = read_guard.take().unwrap();
                            async move {
                                reading.send(()).unwrap();
                                std::future::pending::<()>().await;
                                drop(read_guard);
                            }
                        },
                    )
                    .await;
                });
                started.await.unwrap();
                cancel_job(&job);
                update(&job, "a", |i| i.status = "success".into());
                let writes = std::cell::Cell::new(0);
                let result = guarded_write(&job, async {
                    writes.set(writes.get() + 1);
                    Ok(())
                })
                .await;
                assert!(result.is_err());
                assert_eq!(writes.get(), 0);
                tokio::time::timeout(Duration::from_secs(1), worker)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(dropped.await.is_err());
                let view = &job.state.lock().unwrap().view;
                assert_eq!(view.status, "cancelled");
                assert_eq!(view.items[0].status, "cancelled");
                assert_eq!(view.items[1].status, "skipped");
            });
    }
    #[test]
    fn cancel_blocked_job_prevents_further_write_polls() {
        let job = mock_job();
        let mut store = Store::default();
        store.tasks.insert("old".into(), job.clone());
        let polls = std::cell::Cell::new(0);
        let request = guarded_write(
            &job,
            poll_fn(|_| {
                polls.set(polls.get() + 1);
                Poll::<Result<()>>::Pending
            }),
        );
        futures_util::pin_mut!(request);
        let mut cx = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(request.as_mut().poll(&mut cx).is_pending());
        // 即便之后唤醒旧写 future，第二次 poll 也不能推进它。
        update(&job, "a", |i| i.status = "failed".into());
        job.state.lock().unwrap().view.status = "blocked".into();
        assert!(store.project_active("1"));
        let view = cancel_job(&job);
        assert!(!store.project_active("1"));
        assert_eq!(view.status, "cancelled");
        assert_eq!(view.items[0].status, "failed");
        assert_eq!(view.items[1].status, "skipped");
        assert!(matches!(
            request.as_mut().poll(&mut cx),
            Poll::Ready(Err(_))
        ));
        assert_eq!(polls.get(), 1);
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
