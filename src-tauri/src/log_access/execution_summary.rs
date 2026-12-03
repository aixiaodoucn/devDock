//! 日志历史保存检索条件、统计和有界的返回原文；项目历史仅保存允许展示的字段差异。
use super::{json, AppHandle, Result, Value};
use crate::scm::project_create::edit::ProjectAudit;
use crate::scm_execution_history::record;

const FORM_FIELDS: [&str; 6] = [
    "name",
    "branchSuffix",
    "details",
    "projectType",
    "user",
    "authors",
];

fn set_id(summary: &mut Value, key: &str, id: Option<&str>) {
    if let Some(id) =
        id.filter(|id| !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_digit()))
    {
        summary[key] = json!(id);
    }
}

fn anonymous_target(id: &str) -> bool {
    id.len() == 17 && id.starts_with('t') && id[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

// RPC 超时会直接丢弃执行 future；用同一析构路径收口，避免漏记或双写。
pub(super) struct Pending<T: Default, F: FnMut(T)> {
    pub summary: T,
    write: F,
}
impl<T: Default, F: FnMut(T)> Pending<T, F> {
    pub fn new(summary: T, write: F) -> Self {
        Self { summary, write }
    }
}
impl<T: Default, F: FnMut(T)> Drop for Pending<T, F> {
    fn drop(&mut self) {
        (self.write)(std::mem::take(&mut self.summary));
    }
}

pub(super) fn log_request(tool: &str, args: &Value) -> Option<Value> {
    let operation = match tool {
        "search_prod_logs" => "search",
        "scan_prod_logs" => "scan",
        _ => return None,
    };
    let scope = if operation == "search" || args["targetId"].is_string() {
        "single"
    } else if args["allTargets"] == true {
        "all"
    } else {
        "first"
    };
    let mut summary =
        json!({"source":"mcp", "operation":operation, "scope":scope, "status":"failure"});
    // 两种日志查询均使用 SCM 全文件检索的字面关键词规则，保留有效值的原始空格。
    if let Some(keyword) = args["keyword"]
        .as_str()
        .filter(|s| crate::scm::prodlog::validate_scan_keyword(s).is_ok())
    {
        summary["keyword"] = json!(keyword);
    }
    if operation == "scan" {
        summary["countOnly"] = json!(args["maxLines"].as_u64().unwrap_or(0) == 0);
    }
    set_id(&mut summary, "moduleId", args["moduleId"].as_str());
    if let Some(id @ ("info" | "wf")) = args["logId"].as_str() {
        summary["logId"] = json!(id);
    }
    if let Some(hour) = args["archiveHour"]
        .as_str()
        .filter(|s| crate::scm::prodlog::valid_archive_hour(s))
    {
        summary["archiveHour"] = json!(hour);
    }
    if let Some(id) = args["targetId"].as_str().filter(|s| anonymous_target(s)) {
        summary["targetIds"] = json!([id]);
    }
    Some(summary)
}

pub(super) fn attach_log_targets(summary: &mut Value, audit: crate::scm::prodlog::LogTargetAudit) {
    summary["targetIps"] = json!(audit.ips().collect::<Vec<_>>());
    summary["failedTargetIps"] = json!(audit.failed_ips().collect::<Vec<_>>());
}

const MAX_HISTORY_LOG_BYTES: usize = 128 * 1024;

fn collect_log_lines(summary: &mut Value, report: &Value) {
    let scan = summary["operation"] == "scan";
    let Some(rows) = report[if scan { "latestMatches" } else { "lines" }].as_array() else {
        return;
    };
    let mut lines = Vec::new();
    let mut remaining = MAX_HISTORY_LOG_BYTES;
    let mut truncated = false;
    for row in rows {
        let Some(line) = (if scan { &row["line"] } else { row }).as_str() else {
            return;
        };
        // 预算包含行间换行。保留连续完整行；仅首行过大时按 UTF-8 边界截取前缀。
        let separator = usize::from(!lines.is_empty());
        if line.len() + separator > remaining {
            if lines.is_empty() {
                let mut end = remaining;
                while !line.is_char_boundary(end) {
                    end -= 1;
                }
                lines.push(&line[..end]);
            }
            truncated = true;
            break;
        }
        remaining -= line.len() + separator;
        lines.push(line);
    }
    summary["returnedLines"] = json!(rows.len());
    summary["logLines"] = json!(lines);
    summary["historyTruncated"] = json!(truncated);
}

pub(super) fn log_result(summary: &mut Value, result: &Result<Value>) {
    if let Ok(report) = result {
        summary["status"] = json!(if summary["operation"] == "scan"
            && report["failureCount"].as_u64().unwrap_or(0) > 0
        {
            if report["successCount"].as_u64() == Some(0) {
                "failure"
            } else {
                "partial"
            }
        } else {
            "success"
        });
        for key in [
            "totalMatches",
            "targetCount",
            "successCount",
            "failureCount",
        ] {
            if let Some(n) = report[key].as_u64() {
                summary[key] = json!(n);
            }
        }
        if let Some(flag) = report["truncated"].as_bool() {
            summary["truncated"] = json!(flag);
        }
        if summary["status"] != "failure" {
            collect_log_lines(summary, report);
        }
        if let Some(rows) = report["targets"].as_array() {
            let targets: Vec<_> = rows
                .iter()
                .filter_map(|row| row["targetId"].as_str())
                .filter(|id| anonymous_target(id))
                .collect();
            summary["targetIds"] = json!(targets);
            let failed: Vec<_> = rows
                .iter()
                .filter(|row| !row["error"].is_null())
                .filter_map(|row| row["targetId"].as_str())
                .filter(|id| anonymous_target(id))
                .collect();
            if !failed.is_empty() {
                summary["failedTargetIds"] = json!(failed);
            }
        }
    }
}

pub(super) fn project_request(tool: &str, args: &Value) -> Option<Value> {
    let operation = match tool {
        "scm_create_project" => "create",
        "scm_update_project" => "update",
        "scm_remove_project_module" => "removeModule",
        _ => return None,
    };
    let mut summary = json!({"source":"mcp", "operation":operation, "status":"unknown"});
    set_id(&mut summary, "projectId", args["projectId"].as_str());
    if operation == "removeModule" {
        set_id(&mut summary, "moduleId", args["moduleId"].as_str());
    } else {
        let form = if operation == "create" {
            &args["input"]
        } else {
            &args["changes"]
        };
        summary["submittedFields"] = json!(FORM_FIELDS
            .iter()
            .filter(|key| !form[**key].is_null())
            .collect::<Vec<_>>());
        for (key, ids) in [
            ("moduleCount", &form["modules"]),
            ("addModuleCount", &args["addModuleIds"]),
            ("removeModuleCount", &args["removeModuleIds"]),
        ] {
            if let Some(ids) = ids.as_array() {
                summary[key] = json!(ids.len());
            }
        }
    }
    Some(summary)
}

fn finish_project(summary: &mut Value, error: Option<&str>) {
    let status = match error {
        None => "success",
        Some(e) if e.starts_with("PartialUpdate:") => {
            if let Ok(count) = e["PartialUpdate:".len()..].parse::<usize>() {
                summary["removedCount"] = json!(count);
            }
            "partial"
        }
        Some(e) if e.starts_with("UnknownOutcome:") || e.starts_with("MCP 服务已停用；") => {
            "unknown"
        }
        // 服务端明确拒绝时 status_reason 是任意文本，不能根据它的内容误判成未知。
        Some(e)
            if !e.starts_with("SCM 创建失败：")
                && !e.starts_with("SCM 修改失败：")
                && !e.starts_with("SCM 解除模块关联失败：")
                && e.contains("结果未确认，请先刷新项目列表核对") =>
        {
            "unknown"
        }
        Some(_) => "failure",
    };
    summary["status"] = json!(status);
}

pub(super) fn project_result(summary: &mut Value, result: &Result<Value>) {
    if let Ok(report) = result {
        set_id(summary, "projectId", report["projectId"].as_str());
    }
    finish_project(summary, result.as_ref().err().map(String::as_str));
}

pub(super) fn attach_project_audit(summary: &mut Value, audit: ProjectAudit) {
    if let Some(name) = audit.project_name.filter(|name| !name.trim().is_empty()) {
        summary["projectName"] = json!(name);
    }
    if let Some(name) = audit.module_name {
        summary["moduleName"] = json!(name);
    }
    // 写入层只累积已确认的步骤；超时或部分成功时也保留此前确认的差异。
    if let Some(changes) = audit.changes {
        if !changes.is_empty() || summary["status"] == "success" {
            summary["changes"] = json!(changes);
        }
    }
}

pub(crate) fn record_desktop_project<T>(
    app: &AppHandle,
    operation: &'static str,
    project: Option<&str>,
    module: Option<&str>,
    module_count: Option<usize>,
    audit: ProjectAudit,
    result: &Result<T>,
) {
    let mut summary = json!({"source":"desktop", "operation":operation});
    if matches!(operation, "create" | "update") {
        // 完整表单提交不等于每个字段都发生变更；创建时 authors 可省略。
        summary["submittedFields"] = json!(FORM_FIELDS
            .iter()
            .filter(|key| operation == "update" || **key != "authors")
            .collect::<Vec<_>>());
    }
    set_id(&mut summary, "projectId", project);
    set_id(&mut summary, "moduleId", module);
    if let Some(count) = module_count {
        summary["moduleCount"] = json!(count);
    }
    finish_project(&mut summary, result.as_ref().err().map(String::as_str));
    attach_project_audit(&mut summary, audit);
    record(app, "project", summary);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_keeps_keyword_and_only_returned_lines() {
        let args = json!({"moduleId":"3", "targetId":"t0123456789abcdef", "logId":"wf", "archiveHour":"2024-02-29-01", "keyword":"secret"});
        let result = Ok(
            json!({"lines":["a secret event"], "totalMatches":37, "scope":{"returnedLines":99}, "truncated":true}),
        );
        assert_eq!(
            {
                let mut summary = log_request("search_prod_logs", &args).unwrap();
                log_result(&mut summary, &result);
                summary
            },
            json!({"source":"mcp","operation":"search","scope":"single","status":"success","targetIds":["t0123456789abcdef"],"moduleId":"3","logId":"wf","archiveHour":"2024-02-29-01","keyword":"secret","totalMatches":37,"returnedLines":1,"logLines":["a secret event"],"historyTruncated":false,"truncated":true})
        );
        assert!(log_request("resolve_log_target", &args).is_none());
    }

    #[test]
    fn unresolved_ips_ignore_client_fields_and_log_text_and_keep_target_ids() {
        let args = json!({"targetId":"t0123456789abcdef", "targetIps":["192.0.2.1"], "failedTargetIps":["192.0.2.2"]});
        let mut summary = log_request("search_prod_logs", &args).unwrap();
        log_result(&mut summary, &Ok(json!({"lines":["remote 192.0.2.3"]})));
        attach_log_targets(&mut summary, Default::default());
        assert_eq!(summary["targetIds"], json!(["t0123456789abcdef"]));
        assert_eq!(summary["targetIps"], json!([]));
        assert_eq!(summary["failedTargetIps"], json!([]));
    }

    #[test]
    fn scan_keeps_ordered_merged_lines_only() {
        let mut summary = log_request("scan_prod_logs", &json!({"maxLines":3})).unwrap();
        log_result(&mut summary, &Ok(json!({
            "totalMatches":27, "successCount":2, "failureCount":1,
            "latestMatches":[{"line":"new"},{"line":"same"},{"line":"same"}],
            "targets":[{"lines":["same","extra"]},{"lines":["new","same"]},{"error":"private"}]
        })));
        assert_eq!(summary["logLines"], json!(["new", "same", "same"]));
        assert_eq!(summary["returnedLines"], 3);
        assert_eq!(summary["countOnly"], false);
        assert_eq!(summary["status"], "partial");
        assert!(!summary.to_string().contains("private"));
    }

    #[test]
    fn count_only_scan_has_no_body_and_failures_have_no_result_fields() {
        for args in [json!({}), json!({"maxLines":0})] {
            let mut summary = log_request("scan_prod_logs", &args).unwrap();
            log_result(&mut summary, &Ok(json!({"totalMatches":19,"latestMatches":[]})));
            assert_eq!(summary["countOnly"], true);
            assert_eq!(summary["logLines"], json!([]));
            assert_eq!(summary["returnedLines"], 0);
        }
        for result in [Err("private".into()), Ok(json!({"successCount":0,"failureCount":1,"latestMatches":[],"targets":[{"error":"private"}]}))] {
            let mut summary = log_request("scan_prod_logs", &json!({"keyword":" 失败 "})).unwrap();
            log_result(&mut summary, &result);
            assert_eq!(summary["status"], "failure");
            assert_eq!(summary["keyword"], " 失败 ");
            for key in ["returnedLines", "logLines", "historyTruncated"] {
                assert!(summary.get(key).is_none());
            }
            assert!(!summary.to_string().contains("private"));
        }
        for invalid in [" ", "bad\nword", "bad'word", &"x".repeat(129)] {
            assert!(log_request("search_prod_logs", &json!({"keyword":invalid})).unwrap().get("keyword").is_none());
        }
    }

    #[test]
    fn history_byte_limit_preserves_complete_lines_and_utf8_prefixes() {
        let exact = "x".repeat(MAX_HISTORY_LOG_BYTES - 2);
        let oversized = "界".repeat(MAX_HISTORY_LOG_BYTES / 3 + 1);
        for (lines, expected, truncated) in [
            (vec![exact.as_str(), "y"], vec![exact.as_str(), "y"], false),
            (vec![exact.as_str(), "界", "x"], vec![exact.as_str()], true),
            (vec![oversized.as_str()], vec![&oversized[..MAX_HISTORY_LOG_BYTES / 3 * 3]], true),
        ] {
            let mut summary = log_request("search_prod_logs", &json!({})).unwrap();
            log_result(&mut summary, &Ok(json!({"lines":lines,"truncated":false})));
            assert_eq!(summary["logLines"], json!(expected));
            assert_eq!(summary["returnedLines"], lines.len());
            assert_eq!(summary["historyTruncated"], truncated);
            assert_eq!(summary["truncated"], false);
        }
    }

    #[test]
    fn scan_handles_coverage_and_omits_private_identifiers() {
        let args =
            json!({"allTargets":true,"archiveHour":"secret","moduleId":"secret","logId":"secret"});
        for (success, failure, status) in [(0, 2, "failure"), (1, 1, "partial"), (2, 0, "success")]
        {
            let result = Ok(
                json!({"successCount":success,"failureCount":failure,"targets":[{"targetId":"secret","error":"secret"}]}),
            );
            let mut summary = log_request("scan_prod_logs", &args).unwrap();
            log_result(&mut summary, &result);
            assert_eq!(summary["status"], status);
            assert_eq!(summary["scope"], "all");
            assert!(!summary.to_string().contains("secret"));
        }
    }

    #[test]
    fn scan_marks_only_anonymous_failed_targets() {
        let mut summary = log_request("scan_prod_logs", &json!({})).unwrap();
        log_result(
            &mut summary,
            &Ok(
                json!({"failureCount":1,"successCount":1,"targets":[{"targetId":"t0000000000000001"},{"targetId":"t0000000000000002","error":"secret"}]}),
            ),
        );
        assert_eq!(summary["failedTargetIds"], json!(["t0000000000000002"]));
        assert!(!summary.to_string().contains("secret"));
    }

    #[test]
    fn dropping_dispatched_future_records_exactly_one_summary() {
        use futures_util::FutureExt;
        let args = json!({});
        let mut rows = Vec::new();
        for (seed, finish) in [
            (project_request("scm_create_project", &args).unwrap(), false),
            (log_request("search_prod_logs", &args).unwrap(), false),
            (project_request("scm_update_project", &args).unwrap(), true),
        ] {
            let work = async {
                let mut pending = Pending::new(seed, |row| rows.push(row));
                if !finish {
                    std::future::pending::<()>().await;
                }
                project_result(&mut pending.summary, &Ok(json!({"projectId":"1"})));
            };
            assert_eq!(work.now_or_never().is_some(), finish);
        }
        let statuses: Vec<_> = rows.iter().map(|r| r["status"].as_str().unwrap()).collect();
        assert_eq!(statuses, ["unknown", "failure", "success"]);
    }

    #[test]
    fn attaches_module_label_and_distinguishes_unchanged_from_unknown() {
        let mut removed = json!({"moduleId":"5","status":"success"});
        attach_project_audit(
            &mut removed,
            ProjectAudit {
                project_name: Some("项目".into()),
                module_name: Some("team/service".into()),
                ..Default::default()
            },
        );
        assert_eq!(removed["moduleName"], "team/service");
        assert_eq!(removed["projectName"], "项目");
        for (status, unchanged) in [("success", true), ("unknown", false), ("partial", false)] {
            let mut summary = json!({"status":status});
            attach_project_audit(
                &mut summary,
                ProjectAudit {
                    changes: Some(vec![]),
                    ..Default::default()
                },
            );
            assert_eq!(summary.get("changes").is_some(), unchanged);
        }
    }

    #[test]
    fn project_summary_limits_fields_and_distinguishes_write_outcomes() {
        let args = json!({"projectId":"7","projectName":"secret","changes":{"details":"secret","secret":"secret"},"revision":"secret","removeModuleIds":["secret"],"addModuleIds":["9","2"]});
        let request = project_request("scm_update_project", &args).unwrap();
        for (error, status) in [
            (None, "success"),
            (
                Some("SCM 修改失败：结果未确认，请先刷新项目列表核对"),
                "failure",
            ),
            (Some("UnknownOutcome: secret"), "unknown"),
            (
                Some("SCM 修改结果未确认，请先刷新项目列表核对，不要重复提交"),
                "unknown",
            ),
            (Some("PartialUpdate:1"), "partial"),
        ] {
            let mut summary = request.clone();
            finish_project(&mut summary, error);
            assert_eq!(summary["submittedFields"], json!(["details"]));
            assert_eq!(summary["removeModuleCount"], 1);
            assert_eq!(summary["addModuleCount"], 2);
            assert_eq!(summary["status"], status);
            assert!(!summary.to_string().contains("secret"));
            if status == "partial" {
                assert_eq!(summary["removedCount"], 1);
            }
        }
        assert!(project_request("scm_project_options", &args).is_none());
    }
}
