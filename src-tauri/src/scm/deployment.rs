//! SCM 测试项目部署协议。动作参数取自已登录项目页，不接受外部 URL、命令或日志文件名。
use super::*;
use serde_json::{json, Value};
use std::{net::IpAddr, sync::LazyLock};

const PROJECT_PATH: &str = "/kpi/project/project";
const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_MAVEN_LOG_RESPONSE: usize = 8 * 1024 * 1024;
pub(crate) const MAVEN_LOG_RESPONSE_TOO_LARGE: &str = "SCM Maven 日志响应超过 8 MiB 限制";
pub(crate) const INVALID_LOG_OFFSET: &str = "SCM 日志偏移无效，不能确认本次结果";
const MAX_MAVEN_MARKER_LINE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    Compile,
    Release,
    Maven,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployModule {
    pub project_id: String,
    pub module_name: String,
    pub git_id: String,
    pub branch: String,
    pub environment: String,
    pub can_compile: bool,
    pub can_release: bool,
    pub can_maven: bool,
    #[serde(skip)]
    base: String,
    #[serde(skip)]
    account: String,
    #[serde(skip)]
    generation: uuid::Uuid,
    #[serde(skip)]
    upstream: String,
    #[serde(skip)]
    downstream: String,
    #[serde(skip)]
    compile_log: String,
    #[serde(skip)]
    release_log: String,
}
impl DeployModule {
    /// Maven 固定日志没有独立页面；提供不含会话信息的 SCM 项目入口。
    pub(crate) fn project_url(&self) -> Option<String> {
        let mut url = validate_base(&self.base).ok()?.join(PROJECT_PATH).ok()?;
        url.query_pairs_mut()
            .append_pair("show_type", "2")
            .append_pair("id", &self.project_id);
        Some(url.to_string())
    }

    /// 普通服务链接是模块对应阶段的日志列表，不是本次运行独有的日志。
    pub fn log_url(&self, stage: Stage) -> String {
        match stage {
            Stage::Compile => self.compile_log.clone(),
            Stage::Release => self.release_log.clone(),
            Stage::Maven => String::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Run {
    module: DeployModule,
    stage: Stage,
    pub log_id: Option<String>,
    pub(crate) maven_offset: Option<u64>,
    // getLog 原样接收启动响应的标识（部分 SCM 版本返回 JSON 数字）。
    raw_log_id: Value,
    pub log_url: String,
}
pub struct LogChunk {
    pub text: String,
    pub next_offset: u64,
    pub outcome: Option<LogOutcome>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LogOutcome {
    Success,
    Failed(Option<String>),
}

impl From<bool> for LogOutcome {
    fn from(success: bool) -> Self {
        if success {
            Self::Success
        } else {
            Self::Failed(None)
        }
    }
}

#[derive(Default)]
pub(crate) struct MavenResult {
    phase: MavenPhase,
    partial: String,
    skip_line: bool,
}

#[derive(Default, PartialEq, Eq)]
enum MavenPhase {
    #[default]
    AwaitStart,
    AwaitProject,
    AwaitClone,
    AwaitCheckout,
    AwaitDeploy,
    Running,
    AwaitSuccess,
    Uncertain,
}

impl MavenResult {
    pub(crate) fn uncertain(&self) -> bool {
        self.phase == MavenPhase::Uncertain
    }

    pub(crate) fn observe(
        &mut self,
        text: &str,
        module: &str,
        project: &str,
        branch: &str,
    ) -> Option<bool> {
        static SEPARATOR: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?i)<br\s*/?>|[\r\n]").unwrap());
        let mut input = std::mem::take(&mut self.partial);
        input.push_str(text);
        let mut lines = SEPARATOR.split(&input).peekable();
        while let Some(line) = lines.next() {
            if lines.peek().is_none() {
                // Maven 下载进度可能合成超长行，只保留跨响应的行尾分隔符。
                if line.len() > MAX_MAVEN_MARKER_LINE {
                    self.skip_line = true;
                    if let Some(index) = line.rfind('<').filter(|i| line.len() - i <= 5) {
                        self.partial.push_str(&line[index..]);
                    }
                } else {
                    self.partial.push_str(line);
                }
                break;
            }
            let skip = std::mem::take(&mut self.skip_line);
            if !skip && line.len() <= MAX_MAVEN_MARKER_LINE {
                if let Some(result) = self.observe_line(line.trim(), module, project, branch) {
                    return Some(result);
                }
                if self.uncertain() {
                    break;
                }
            }
        }
        None
    }

    fn observe_line(
        &mut self,
        line: &str,
        module: &str,
        project: &str,
        branch: &str,
    ) -> Option<bool> {
        use MavenPhase::*;
        static SERVER_LINE: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"^\[ \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} \]\s+(.+)$").unwrap()
        });
        let captures = SERVER_LINE.captures(line)?;
        let message = captures.get(1)?.as_str();
        if message
            .strip_prefix("cd /")
            .and_then(|dir| dir.rsplit('/').next())
            == Some(module)
        {
            // 下一轮出现前必须已经取得本轮结尾，禁止跨轮匹配。
            self.phase = if self.phase == AwaitStart {
                AwaitProject
            } else {
                Uncertain
            };
            return None;
        }
        let (command, args) = message.split_once(' ').unwrap_or((message, ""));
        let command = command.rsplit('/').next().unwrap_or(command);
        self.phase = match (&self.phase, command, args) {
            (AwaitProject, "cd", id) if id == project => AwaitClone,
            (AwaitClone, "git", args) if args.starts_with("clone ") => AwaitCheckout,
            (AwaitCheckout, "git", args) if args.strip_prefix("checkout ") == Some(branch) => {
                AwaitDeploy
            }
            (AwaitCheckout, "git", args) if args.starts_with("checkout ") => Uncertain,
            (AwaitDeploy, "mvn", args)
                if args.split_ascii_whitespace().any(|arg| arg == "deploy") =>
            {
                Running
            }
            (Running, _, _) if message == "errno:0" => AwaitSuccess,
            (Running | AwaitSuccess, _, _)
                if message
                    .strip_prefix("errno:")
                    .and_then(|code| code.parse::<i32>().ok())
                    .is_some_and(|code| code != 0) =>
            {
                return Some(false)
            }
            (AwaitSuccess, _, _) if message == "deploy success" => return Some(true),
            _ => return None,
        };
        None
    }
}

fn check_binding(s: &Session, module: &DeployModule) -> Result<()> {
    if s.base.as_str() != module.base
        || s.username != module.account
        || s.generation != module.generation
    {
        return Err("SCM 登录账号或站点已变更，请重新准备".into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeployPolicy {
    blocked_projects: Vec<BlockedProject>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BlockedProject {
    host: String,
    project_id: String,
}

fn check_local_policy(site: &Url, project_id: &str) -> Result<()> {
    // 使用稳定的本机路径，使开发版与正式版共用规则，不随项目备份导出。
    let path = dirs::config_dir()
        .ok_or("无法定位本机 SCM 部署策略目录，已禁止部署")?
        .join("DevDock/scm-deploy-policy.json");
    check_policy_file(&path, site, project_id)
}

fn check_policy_file(path: &std::path::Path, site: &Url, project_id: &str) -> Result<()> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => return Ok(()),
        Err(_) => return Err("无法读取本机 scm-deploy-policy.json，已禁止部署".into()),
    };
    let invalid = "本机 scm-deploy-policy.json 格式无效，已禁止部署";
    let policy: DeployPolicy = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
    for rule in policy.blocked_projects {
        // 只接受主机名，不把含协议、端口或路径的误配置当成未命中。
        let host = rule.host.trim_end_matches('.');
        let url = Url::parse(&format!("https://{host}/")).map_err(|_| invalid)?;
        if !url.host_str().is_some_and(|h| h.eq_ignore_ascii_case(host))
            || !numeric_id(&rule.project_id)
        {
            return Err(invalid.into());
        }
        if site
            .host_str()
            .is_some_and(|h| h.trim_end_matches('.').eq_ignore_ascii_case(host))
            && project_id.trim_start_matches('0') == rule.project_id.trim_start_matches('0')
        {
            return Err("本机部署策略已禁止此 SCM 项目自动部署".into());
        }
    }
    Ok(())
}

pub async fn discover(runtime: &Runtime, project_id: &str) -> Result<Vec<DeployModule>> {
    if !numeric_id(project_id) {
        return Err("SCM 项目 ID 必须为数字".into());
    }
    runtime
        .with_session(async |s| {
            check_local_policy(&s.base, project_id)?;
            let html = s
                .get(PROJECT_PATH, &[("show_type", "2"), ("id", project_id)])
                .await?;
            let repos = parse_repositories(&s.get("/kpi/gitmode/list", &[]).await?)?;
            parse(
                &html,
                &repos,
                project_id,
                &s.base,
                &s.username,
                s.generation,
            )
        })
        .await
}

fn parse(
    html: &str,
    repos: &[Repository],
    pid: &str,
    base: &Url,
    account: &str,
    generation: uuid::Uuid,
) -> Result<Vec<DeployModule>> {
    check_html(html)?;
    let doc = Html::parse_document(html);
    let ip = |key: &str| {
        doc.select(&selector(key))
            .next()
            .and_then(|e| e.value().attr("value"))
            .filter(|v| v.parse::<IpAddr>().is_ok())
            .unwrap_or("")
            .to_owned()
    };
    let upstream = ip("#test_upstream_machine_ip");
    let downstream = ip("#test_downstream_machine_ip");
    let pattern = regex::Regex::new(r"分支\s*[:：]\s*([^\s]+)").unwrap();
    let mut modules = Vec::new();
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    for card in doc.select(&selector(".modelist")) {
        if std::iter::once(card)
            .chain(card.ancestors().filter_map(ElementRef::wrap))
            .any(|e| e.value().attr("id") == Some("mode_template"))
        {
            continue;
        }
        let name = card
            .select(&selector(".subpro[id]"))
            .next()
            .and_then(|e| e.value().attr("id"))
            .filter(|s| !s.is_empty())
            .ok_or("模块缺少名称")?;
        let git_ids: HashSet<_> = card
            .select(&selector("a[href]"))
            .filter_map(|e| query_id(e.value().attr("href")?, "g_pid"))
            .collect();
        if git_ids.len() != 1 {
            return Err(format!("模块 {name} 无法唯一确定 Git ID"));
        }
        let git = git_ids.into_iter().next().unwrap();
        if !names.insert(name.to_owned()) || !ids.insert(git.clone()) {
            return Err("模块名称或 Git ID 重复，已禁止部署".into());
        }
        let branch = card
            .select(&selector(".message .width"))
            .find_map(|e| pattern.captures(&text(e)).map(|c| c[1].to_owned()))
            .ok_or("模块缺少分支")?;
        // 包括已锁定的仓库也保留在列表中；目录身份不完全匹配时，所有写操作不可用。
        let matched = repos.iter().any(|r| r.id == git && r.name == name);
        let active = |e: ElementRef<'_>| e.value().attr("disabled").is_none();
        let can_maven = matched
            && name.ends_with("-api")
            && card
                .select(&selector("input[onclick]"))
                .filter(|e| active(*e))
                .any(|e| {
                    e.value().attr("onclick")
                        == Some(format!("doDeploy('{git}','{branch}',this);").as_str())
                });
        let mut m = DeployModule {
            project_id: pid.into(),
            module_name: name.into(),
            git_id: git.clone(),
            branch,
            environment: upstream.clone(),
            can_compile: false,
            can_release: false,
            can_maven,
            base: base.to_string(),
            account: account.into(),
            generation,
            upstream: upstream.clone(),
            downstream: downstream.clone(),
            compile_log: String::new(),
            release_log: String::new(),
        };
        for row in card
            .select(&selector(".message .width"))
            .filter(|e| text(*e).starts_with("测试环境"))
        {
            for button in row
                .select(&selector("input[onclick]"))
                .filter(|e| active(*e))
            {
                let call = button.value().attr("onclick").unwrap_or_default();
                if call == format!("compile({pid},{git},'test');") {
                    m.can_compile = matched && !downstream.is_empty();
                }
                if call == format!("deploy({pid},{git},'{upstream}','test');")
                    && !upstream.is_empty()
                    && !downstream.is_empty()
                {
                    m.can_release = matched;
                }
            }
            for a in row.select(&selector("a[href]")) {
                let Some(url) = a.value().attr("href").and_then(|href| base.join(href).ok()) else {
                    continue;
                };
                if url.origin() != base.origin()
                    || url.path() != "/kpi/project/log"
                    || url.username() != ""
                    || url.password().is_some()
                {
                    continue;
                }
                let q: Vec<_> = url.query_pairs().collect();
                // 仅回显白名单日志字段，不传播账号、会话或其他 URL 参数。
                if q.iter()
                    .any(|(k, _)| !matches!(k.as_ref(), "pid" | "g_pid" | "type" | "env" | "ip"))
                    || url.fragment().is_some()
                {
                    continue;
                }
                let field = |key: &str| q.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_ref());
                if field("pid") != Some(pid)
                    || field("g_pid") != Some(git.as_str())
                    || field("env") != Some("dev")
                {
                    continue;
                }
                match field("type") {
                    Some("0") => m.compile_log = url.to_string(),
                    Some("1") if field("ip") == Some(upstream.as_str()) => {
                        m.release_log = url.to_string()
                    }
                    _ => {}
                }
            }
        }
        modules.push(m);
    }
    if modules.is_empty() {
        return Err("SCM 项目页没有可识别的模块".into());
    }
    Ok(modules)
}

#[derive(Debug)]
enum PostError {
    ResponseTooLarge,
    ScmResponse {
        http: u16,
        code: Option<i64>,
        detail: String,
    },
    Other(String),
}

impl From<PostError> for String {
    fn from(error: PostError) -> Self {
        match error {
            PostError::ResponseTooLarge => "SCM 单次响应超过限制".into(),
            PostError::ScmResponse { http, code, detail } => {
                let code = code.map(|c| format!("，错误码 {c}")).unwrap_or_default();
                format!("SCM HTTP {http}{code}：{detail}")
            }
            PostError::Other(message) => message,
        }
    }
}

async fn post(s: &Session, path: &str, param: Value) -> Result<Value> {
    post_with_limit(s, path, &param, MAX_RESPONSE)
        .await
        .map_err(Into::into)
}

async fn post_with_limit(
    s: &Session,
    path: &str,
    param: &Value,
    limit: usize,
) -> std::result::Result<Value, PostError> {
    let url = s
        .base
        .join(path)
        .map_err(|_| PostError::Other("SCM 请求地址无效".into()))?;
    let mut res = s
        .client
        .post(url)
        .form(&[("param", param.to_string())])
        .send()
        .await
        .map_err(|err| PostError::Other(network_error(err)))?;
    if is_login_path(res.url()) || res.status().as_u16() == 401 {
        return Err(PostError::Other(SESSION_EXPIRED.into()));
    }
    let http = res.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|err| PostError::Other(network_error(err)))?
    {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(PostError::ResponseTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    decode_response(http.as_u16(), &bytes)
}
fn decode_response(http: u16, bytes: &[u8]) -> std::result::Result<Value, PostError> {
    if (200..300).contains(&http)
        && std::str::from_utf8(bytes).is_ok_and(|text| {
            let html = text.trim_start();
            html.starts_with('<') && is_login_page(html)
        })
    {
        return Err(PostError::Other(SESSION_EXPIRED.into()));
    }
    let data = serde_json::from_slice::<Value>(bytes).ok();
    let status = data.as_ref().and_then(|v| v.get("status"));
    let code = status
        .and_then(|s| s.get("status_code"))
        .and_then(|c| c.as_i64().or_else(|| c.as_str()?.parse().ok()));
    if (200..300).contains(&http) && code == Some(0) {
        return Ok(data.unwrap());
    }
    // 只回显结构化业务原因，不回显整段响应（登录页、Cookie 或日志正文）。
    let reason = status
        .and_then(|s| s.get("status_reason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty());
    let detail = reason
        .map(|r| {
            crate::scm_deploy::redact(r)
                .chars()
                .take(512)
                .collect::<String>()
        })
        .unwrap_or_else(|| {
            if data.is_none() {
                "未返回预期 JSON".into()
            } else {
                "未提供错误原因".into()
            }
        });
    Err(PostError::ScmResponse { http, code, detail })
}
fn wire_id(id: &str) -> Result<u64> {
    id.parse().map_err(|_| "SCM 返回的数字标识无效".into())
}
fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

pub async fn start(runtime: &Runtime, m: &DeployModule, stage: Stage) -> Result<Run> {
    runtime.with_session(async |s| {
        check_binding(s, m)?;
        // 预检后规则仍可能修改，启动每个远端阶段前重新检查。
        check_local_policy(&s.base, &m.project_id)?;
        let (path, param) = match stage {
            Stage::Compile if m.can_compile => (
                "/kpi/compile/start",
                json!({"pid":wire_id(&m.project_id)?,"git_pid":wire_id(&m.git_id)?,"env":"dev","zk_ip":m.downstream}),
            ),
            Stage::Release if m.can_release => (
                "/kpi/publish/release",
                json!({"pid":wire_id(&m.project_id)?,"git_pid":wire_id(&m.git_id)?,"env":"test","ip":m.upstream,"env_upstream_machine_ip":m.upstream,"env_downstream_machine_ip":m.downstream}),
            ),
            Stage::Maven if m.can_maven => (
                "/kpi/review/doDeploy",
                json!({"id":m.project_id,"git_pid":m.git_id,"branch":m.branch}),
            ),
            _ => return Err("模块未提供该测试环境操作或仓库已锁定".into()),
        };
        // 先取得固定日志的末尾偏移，旧日志可能在启动请求返回前就报告成功。
        let maven_offset = if stage == Stage::Maven {
            match read_maven_log(s, m, 0).await {
                Ok(data) => number(&data["offset"]),
                Err(error) if error == SESSION_EXPIRED => return Err(error),
                Err(_) => None,
            }
        } else {
            None
        };
        let data = post(s, path, param).await?;
        let log_id = if stage == Stage::Maven {
            None
        } else {
            let id = data["logid"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| data["logid"].as_u64().map(|v| v.to_string()))
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 128
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                })
                .ok_or("操作可能已受理，但 SCM 未返回有效运行标识，请勿重复提交")?;
            Some(id)
        };
        Ok(Run {
            module: m.clone(),
            stage,
            log_id,
            maven_offset,
            raw_log_id: data["logid"].clone(),
            log_url: m.log_url(stage),
        })
    }).await
}

pub async fn finish_compile(runtime: &Runtime, run: &Run) -> Result<()> {
    if run.stage != Stage::Compile {
        return Err("非编译任务不能设置完成标志".into());
    }
    runtime.with_session(async |s| {
        check_binding(s, &run.module)?;
        post(
            s,
            "/kpi/compile/setCompileFlag",
            json!({"pid":wire_id(&run.module.project_id)?,"git_pid":wire_id(&run.module.git_id)?,"env":"dev"}),
        )
        .await
        .map(|_| ())
    }).await
}

pub async fn poll(runtime: &Runtime, run: &Run, offset: u64) -> Result<LogChunk> {
    let m = &run.module;
    runtime.with_session(async |s| {
        check_binding(s, m)?;
        if run.stage == Stage::Maven {
            return decode_maven_chunk(read_maven_log(s, m, offset).await?, offset);
        }
        let param = json!({"pid":wire_id(&m.project_id)?,"git_pid":wire_id(&m.git_id)?,"offset":offset,"logid":run.raw_log_id,"action":if run.stage==Stage::Compile{"compile"}else{"release"}});
        let response = read_log_response(run.stage, |limit| {
            post_with_limit(s, "/kpi/compile/getLog", &param, limit)
        })
        .await;
        decode_run_chunk(run.stage, response, offset)
    }).await
}

fn decode_run_chunk(
    stage: Stage,
    response: std::result::Result<Value, PostError>,
    offset: u64,
) -> Result<LogChunk> {
    match response {
        Ok(data) => decode_chunk(data, offset),
        Err(error)
            if stage == Stage::Compile
                && matches!(&error, PostError::ScmResponse { http: 200, code: Some(1), detail }
                    if detail.lines().next().map(str::trim) == Some("mvn package failed")) =>
        {
            // 此回执是编译终态，不携带新的日志或偏移。
            Ok(LogChunk {
                text: String::new(),
                next_offset: offset,
                outcome: Some(LogOutcome::Failed(Some(error.into()))),
            })
        }
        Err(error) => Err(error.into()),
    }
}

async fn read_maven_log(s: &Session, m: &DeployModule, offset: u64) -> Result<Value> {
    let param =
        json!({"offset":offset,"logfile":format!("mvn_deploy.{}.{}.dev",m.project_id,m.git_id)});
    read_log_response(Stage::Maven, |limit| {
        post_with_limit(s, "/kpi/scm/getLog", &param, limit)
    })
    .await
    .map_err(Into::into)
}

fn decode_maven_chunk(data: Value, offset: u64) -> Result<LogChunk> {
    // last/suc 对应固定日志，可能仍指向此前的发布。
    Ok(LogChunk {
        next_offset: number(&data["offset"])
            .filter(|n| *n >= offset)
            .ok_or(INVALID_LOG_OFFSET)?,
        text: data["data"]
            .as_str()
            .ok_or("SCM 日志内容格式不正确")?
            .into(),
        outcome: None,
    })
}

async fn read_log_response<F>(
    stage: Stage,
    mut request: impl FnMut(usize) -> F,
) -> std::result::Result<Value, PostError>
where
    F: std::future::Future<Output = std::result::Result<Value, PostError>>,
{
    match request(MAX_RESPONSE).await {
        Err(PostError::ResponseTooLarge) if stage == Stage::Maven => {
            // 仅固定 Maven 日志超限时，用同一偏移和请求参数扩大容量重读一次。
            match request(MAX_MAVEN_LOG_RESPONSE).await {
                Err(PostError::ResponseTooLarge) => {
                    Err(PostError::Other(MAVEN_LOG_RESPONSE_TOO_LARGE.into()))
                }
                result => result,
            }
        }
        result => result,
    }
}

fn decode_chunk(data: Value, offset: u64) -> Result<LogChunk> {
    let next_offset = number(&data["offset"])
        .filter(|n| *n >= offset)
        .ok_or("SCM 日志偏移无效，不能确认本次结果")?;
    let success = match number(&data["last"]) {
        Some(1) => Some(
            data["suc"]
                .as_i64()
                .or_else(|| data["suc"].as_str()?.parse().ok())
                .ok_or("SCM 未返回有效成功标记")?
                == 0,
        ),
        Some(0) => None,
        _ => return Err("SCM 未返回有效日志结束标记".into()),
    };
    Ok(LogChunk {
        text: data["data"]
            .as_str()
            .ok_or("SCM 日志内容格式不正确")?
            .into(),
        next_offset,
        outcome: success.map(LogOutcome::from),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAVEN_START: &str = "[ 2026-12-02 10:43:09 ] cd /home/www/scmbuild_dev/mryt-backend/pos-center-api<br>[ 2026-12-02 10:43:09 ] cd 9106<br>[ 2026-12-02 10:43:09 ] /data/server/git/bin/git clone git@example.invalid:mryt-backend/pos-center-api.git<br>";
    const MAVEN_COMMAND: &str = "[ 2026-12-02 10:43:12 ] /data/server/git/bin/git checkout deploy-branch<br>[ 2026-12-02 10:43:12 ] /data/server/maven/bin/mvn clean deploy -U -Pdev<br>";
    const MAVEN_SUCCESS: &str = "[INFO] BUILD SUCCESS<br>[ 2026-12-02 10:44:09 ] errno:0<br>[ 2026-12-02 10:44:09 ] deploy success<br>";

    #[test]
    fn maven_chunk_ignores_file_status_and_rejects_offset_rollback() {
        let response = json!({"offset": 100, "data": MAVEN_SUCCESS, "last": 1, "suc": 0});
        let chunk = decode_maven_chunk(response.clone(), 80).unwrap();
        assert_eq!(chunk.text, MAVEN_SUCCESS);
        assert_eq!(chunk.next_offset, 100);
        assert_eq!(chunk.outcome, None);
        assert_eq!(
            decode_maven_chunk(response, 101).err().as_deref(),
            Some(INVALID_LOG_OFFSET)
        );
    }

    #[test]
    fn maven_result_ignores_history_and_preserves_start_across_long_chunks() {
        let mut result = MavenResult::default();
        let mut read = |text: &str| result.observe(text, "pos-center-api", "9106", "deploy-branch");
        assert_eq!(read(MAVEN_SUCCESS), None);
        let split = MAVEN_START.find("<br>").unwrap() + 2;
        assert_eq!(read(&MAVEN_START[..split]), None);
        assert_eq!(read(&MAVEN_START[split..]), None);
        assert_eq!(read(MAVEN_COMMAND), None);
        assert_eq!(read(&"下载进度".repeat(50_000)), None);
        assert_eq!(
            read(&format!("<br>{MAVEN_SUCCESS}{MAVEN_START}")),
            Some(true)
        );
    }

    #[test]
    fn maven_result_does_not_borrow_success_from_a_later_run() {
        let mut result = MavenResult::default();
        let first = format!("{MAVEN_START}{MAVEN_COMMAND}[ 2026-12-02 10:44:09 ] errno:0<br>");
        assert_eq!(
            result.observe(&first, "pos-center-api", "9106", "deploy-branch"),
            None
        );
        let later =
            format!("{MAVEN_START}{MAVEN_COMMAND}{MAVEN_SUCCESS}").replace("10:43", "10:47");
        assert_eq!(
            result.observe(&later, "pos-center-api", "9106", "deploy-branch"),
            None
        );
        assert!(result.uncertain());
    }

    #[test]
    fn maven_result_requires_matching_checkout_and_detects_nonzero_exit() {
        let mut result = MavenResult::default();
        let other = MAVEN_COMMAND.replace("deploy-branch", "other-branch");
        let text = format!("{MAVEN_START}{other}{MAVEN_SUCCESS}");
        assert_eq!(
            result.observe(&text, "pos-center-api", "9106", "deploy-branch"),
            None
        );
        assert!(result.uncertain());

        let mut result = MavenResult::default();
        let failed = format!(
            "{MAVEN_START}{MAVEN_COMMAND}[INFO] BUILD FAILURE\n[ 2026-12-02 10:44:09 ] errno:1\n"
        );
        assert_eq!(
            result.observe(&failed, "pos-center-api", "9106", "deploy-branch"),
            Some(false)
        );
    }

    #[test]
    fn local_policy_blocks_only_matching_site_and_project_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");
        let site = Url::parse("https://scm.example.invalid").unwrap();
        let other = Url::parse("https://other.example.invalid").unwrap();
        assert!(check_policy_file(&path, &site, "42").is_ok());
        std::fs::write(
            &path,
            r#"{"blockedProjects":[{"host":"SCM.example.invalid","projectId":"42"}]}"#,
        )
        .unwrap();
        assert!(check_policy_file(&path, &site, "42").is_err());
        assert!(check_policy_file(&path, &site, "0042").is_err());
        assert!(check_policy_file(&path, &other, "42").is_ok());
        assert!(check_policy_file(&path, &site, "43").is_ok());
        for invalid in [
            "{",
            r#"{"blockedProject":[]}"#,
            r#"{"blockedProjects":[{"host":"scm.example.invalid/path","projectId":"42"}]}"#,
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(check_policy_file(&path, &other, "43").is_err());
        }
        assert!(check_policy_file(dir.path(), &site, "42").is_err());
    }

    #[test]
    fn response_preserves_business_reason_not_raw_body() {
        assert_eq!(
            decode_response(200, br#"{"status":{"status_code":"0"}}"#).unwrap()["status"]
                ["status_code"],
            "0"
        );
        let err = String::from(
            decode_response(
                403,
                json!({"status":{"status_code":-2,"status_reason":"没有发布权限\nCookie: private"},"data":"private"})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap_err(),
        );
        assert!(err.contains("HTTP 403，错误码 -2：没有发布权限"));
        assert!(!err.contains("private"));
        assert_eq!(
            String::from(decode_response(502, b"<html>private</html>").unwrap_err()),
            "SCM HTTP 502：未返回预期 JSON"
        );
    }
    fn fixture() -> String {
        r#"<input id='test_upstream_machine_ip' value='10.0.0.1'>
        <input id='test_downstream_machine_ip' value='10.0.0.2'>
        <div class='modelist'><div class='subpro' id='service-api'></div><div class='message'>
          <div class='width'>分支: abc</div>
          <div class='width'>开发环境:<input onclick="deploy(1,2,'10.0.0.1','dev');"></div>
          <div class='width'>测试环境:<input onclick="compile(1,2,'test');"><input onclick="deploy(1,2,'10.0.0.1','test');">
            <a href='/kpi/project/log?pid=1&amp;g_pid=2&amp;env=dev&amp;type=0'>log</a>
          </div></div><input onclick="doDeploy('2','abc',this);"></div>"#.into()
    }
    fn parsed(html: &str, repo_name: &str) -> DeployModule {
        parse(
            html,
            &[Repository {
                id: "2".into(),
                name: repo_name.into(),
                remote: None,
            }],
            "1",
            &Url::parse("https://scm.invalid/").unwrap(),
            "tester",
            uuid::Uuid::nil(),
        )
        .unwrap()
        .remove(0)
    }
    #[test]
    fn project_url_points_to_the_scm_project_without_session_data() {
        let mut module = parsed(&fixture(), "service-api");
        assert_eq!(
            module.project_url().as_deref(),
            Some("https://scm.invalid/kpi/project/project?show_type=2&id=1")
        );
        module.base = "https://tester:password@scm.invalid/".into();
        assert!(module.project_url().is_none());
    }

    #[test]
    fn matches_only_explicit_test_actions() {
        let m = parsed(&fixture(), "service-api");
        assert!(m.can_compile && m.can_release && m.can_maven);
        assert!(m.compile_log.starts_with("https://scm.invalid/"));
        assert!(!parsed(&fixture().replace("'test');", "'dev');"), "service-api").can_release);
    }
    #[test]
    fn catalog_mismatch_disables_module() {
        let m = parsed(&fixture(), "service-api已锁定");
        assert!(!m.can_compile && !m.can_release && !m.can_maven);
    }
    #[test]
    fn unverified_log_urls_are_not_exposed() {
        assert!(parsed(
            &fixture().replace("href='/kpi", "href='https://elsewhere.invalid/kpi"),
            "service-api"
        )
        .compile_log
        .is_empty());
    }
    #[test]
    fn log_response_size_retry_policy() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let normal_limit = 2 * 1024 * 1024;
            let maven_limit = 8 * 1024 * 1024;
            let response = json!({"offset":5,"data":"x","last":0});
            for (stage, responses, expected_limits, expected) in [
                (
                    Stage::Compile,
                    vec![Err(PostError::ResponseTooLarge)],
                    vec![normal_limit],
                    Err("SCM 单次响应超过限制".into()),
                ),
                (
                    Stage::Release,
                    vec![Err(PostError::ResponseTooLarge)],
                    vec![normal_limit],
                    Err("SCM 单次响应超过限制".into()),
                ),
                (
                    Stage::Maven,
                    vec![Ok(response.clone())],
                    vec![normal_limit],
                    Ok(response.clone()),
                ),
                (
                    Stage::Maven,
                    vec![Err(PostError::ResponseTooLarge), Ok(response.clone())],
                    vec![normal_limit, maven_limit],
                    Ok(response),
                ),
                (
                    Stage::Maven,
                    vec![
                        Err(PostError::ResponseTooLarge),
                        Err(PostError::ResponseTooLarge),
                    ],
                    vec![normal_limit, maven_limit],
                    Err(MAVEN_LOG_RESPONSE_TOO_LARGE.into()),
                ),
                (
                    Stage::Maven,
                    vec![Err(PostError::Other(SESSION_EXPIRED.into()))],
                    vec![normal_limit],
                    Err(SESSION_EXPIRED.into()),
                ),
                (
                    Stage::Maven,
                    vec![
                        Err(PostError::ResponseTooLarge),
                        Err(PostError::Other(SESSION_EXPIRED.into())),
                    ],
                    vec![normal_limit, maven_limit],
                    Err(SESSION_EXPIRED.into()),
                ),
            ] {
                let mut responses = responses.into_iter();
                let mut limits = Vec::new();
                let result = read_log_response(stage, |limit| {
                    limits.push(limit);
                    std::future::ready(responses.next().expect("日志请求次数超出预期"))
                })
                .await;
                assert_eq!(limits, expected_limits, "{stage:?}");
                assert_eq!(result.map_err(String::from), expected, "{stage:?}");
            }
        });
    }

    #[test]
    fn compile_package_failure_is_a_terminal_poll_outcome() {
        let reason = "mvn package failed\nCookie: private";
        let response = |http, code, reason: &str| {
            decode_response(
                http,
                json!({"status":{"status_code":code,"status_reason":reason}})
                    .to_string()
                    .as_bytes(),
            )
        };
        let chunk = decode_run_chunk(Stage::Compile, response(200, "1", reason), 42)
            .expect("明确的编译失败应结束轮询");
        assert_eq!(
            chunk.outcome,
            Some(LogOutcome::Failed(Some(
                "SCM HTTP 200，错误码 1：mvn package failed\n[敏感行已隐藏]".into(),
            )))
        );
        assert_eq!(chunk.next_offset, 42);
        assert!(chunk.text.is_empty());
        for (stage, http, code, reason) in [
            (Stage::Release, 200, "1", reason),
            (Stage::Compile, 503, "1", reason),
            (Stage::Compile, 200, "2", reason),
            (Stage::Compile, 200, "1", "mvn package failed to start"),
            (Stage::Compile, 200, "1", "日志尚未生成"),
        ] {
            assert!(decode_run_chunk(stage, response(http, code, reason), 42).is_err());
        }
    }

    #[test]
    fn log_outcome_requires_terminal_marker_and_explicit_result() {
        assert_eq!(
            decode_chunk(json!({"offset":"5","data":"x","last":"0"}), 0)
                .unwrap()
                .outcome,
            None
        );
        assert_eq!(
            decode_chunk(json!({"offset":5,"data":"x","last":1,"suc":1}), 0)
                .unwrap()
                .outcome,
            Some(LogOutcome::Failed(None))
        );
        assert!(decode_chunk(json!({"offset":5,"data":"x","last":1}), 0).is_err());
        assert!(decode_chunk(json!({"offset":5,"data":"x","last":1,"suc":0}), 6).is_err());
    }
}
