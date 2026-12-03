//! SCM 生产日志查询与项目变更的本机摘要历史。
use crate::config::{atomic_write, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, Manager, State, WebviewWindow};

const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 10_000;

#[derive(Deserialize, Serialize)]
struct Index {
    limit: usize,
    records: Vec<Record>,
    // 先发布新索引，再删除被淘汰的详情。异常中断时下次访问会继续清理。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_removals: Vec<String>,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            limit: DEFAULT_LIMIT,
            records: vec![],
            pending_removals: vec![],
        }
    }
}

impl Record {
    fn header(&self) -> Self {
        let mut header = serde_json::Map::new();
        for key in [
            "operation",
            "status",
            "source",
            "projectId",
            "projectName",
            "moduleId",
            "moduleName",
            "keyword",
        ] {
            if let Some(value) = self.summary.get(key) {
                header.insert(key.into(), value.clone());
            }
        }
        Self {
            id: self.id.clone(),
            timestamp: self.timestamp,
            summary: header.into(),
        }
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    atomic_write(
        path,
        &serde_json::to_string(value).map_err(|e| e.to_string())?,
    )
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Record {
    id: String,
    timestamp: u64,
    summary: Value,
}

pub(crate) struct Store {
    directory: PathBuf,
    writer: Mutex<()>,
}

impl Store {
    pub(crate) fn new(directory: &Path) -> Self {
        Self {
            directory: directory.join("scm-execution-history"),
            writer: Mutex::new(()),
        }
    }

    fn path(&self, kind: &str) -> Result<PathBuf> {
        let filename = match kind {
            "log" => "scm-log-query-history.json",
            "project" => "scm-project-change-history.json",
            _ => return Err("未知 SCM 记录类型".into()),
        };
        Ok(self.directory.join(filename))
    }

    fn detail_path(&self, kind: &str, id: &str) -> Result<PathBuf> {
        uuid::Uuid::parse_str(id).map_err(|_| "无效的 SCM 记录 ID")?;
        Ok(self.path(kind)?.with_file_name(format!("{kind}-{id}.json")))
    }

    fn prepare_directory(&self) -> Result<()> {
        // 与 SQLPad 历史一样限制目录权限，临时文件和最终文件都位于该目录内。
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory
            .recursive(true)
            .create(&self.directory)
            .map_err(|_| "无法创建 SCM 历史目录".into())
    }

    fn load(&self, kind: &str) -> Result<Index> {
        let path = self.path(kind)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Index::default()),
            Err(e) => return Err(format!("读取 SCM 历史记录失败：{e}")),
        };
        const CORRUPT: &str = "SCM 历史记录损坏，已保留原文件";
        // 旧格式是完整记录数组。先写完详情，再原子替换旧文件，迁移中断不会丢失旧记录。
        if bytes.iter().copied().find(|b| !b.is_ascii_whitespace()) == Some(b'[') {
            let records: Vec<Record> = serde_json::from_slice(&bytes).map_err(|_| CORRUPT)?;
            let mut ids = std::collections::HashSet::new();
            if records.len() > DEFAULT_LIMIT
                || records
                    .iter()
                    .any(|r| uuid::Uuid::parse_str(&r.id).is_err() || !ids.insert(&r.id))
            {
                return Err(CORRUPT.into());
            }
            let mut index = Index::default();
            for record in records {
                write_json(&self.detail_path(kind, &record.id)?, &record.summary)?;
                index.records.push(record.header());
            }
            write_json(&path, &index)?;
            return Ok(index);
        }
        let mut index: Index = serde_json::from_slice(&bytes).map_err(|_| CORRUPT)?;
        let mut ids = std::collections::HashSet::new();
        if !(1..=MAX_LIMIT).contains(&index.limit)
            || index.records.len() > index.limit
            || index
                .records
                .iter()
                .any(|r| uuid::Uuid::parse_str(&r.id).is_err() || !ids.insert(&r.id))
            || index
                .pending_removals
                .iter()
                .any(|id| uuid::Uuid::parse_str(id).is_err() || ids.contains(id))
        {
            return Err(CORRUPT.into());
        }
        self.cleanup(kind, &mut index)?;
        Ok(index)
    }

    fn cleanup(&self, kind: &str, index: &mut Index) -> Result<()> {
        if index.pending_removals.is_empty() {
            return Ok(());
        }
        for id in &index.pending_removals {
            match fs::remove_file(self.detail_path(kind, id)?) {
                Ok(()) => (),
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(format!("清理 SCM 记录详情失败：{e}")),
            }
        }
        index.pending_removals.clear();
        write_json(&self.path(kind)?, index)
    }

    fn with_index<T>(&self, kind: &str, f: impl FnOnce(Index) -> Result<T>) -> Result<T> {
        // 读写、旧版迁移及淘汰详情共用锁，避免清空和并发写入相互覆盖。
        let _lock = self.writer.lock().map_err(|_| "SCM 历史锁异常")?;
        f(self.load(kind)?)
    }

    fn save(&self, kind: &str, mut index: Index) -> Result<()> {
        if index.records.len() > index.limit {
            index
                .pending_removals
                .extend(index.records.drain(index.limit..).map(|r| r.id));
        }
        self.prepare_directory()?;
        write_json(&self.path(kind)?, &index)?;
        self.cleanup(kind, &mut index)
    }

    fn list(&self, kind: &str) -> Result<Vec<Record>> {
        self.with_index(kind, |index| Ok(index.records))
    }

    fn detail(&self, kind: &str, id: &str) -> Result<Value> {
        self.with_index(kind, |index| {
            if !index.records.iter().any(|r| r.id == id) {
                return Err("记录不存在，请刷新列表".into());
            }
            let bytes =
                fs::read(self.detail_path(kind, id)?).map_err(|_| "读取 SCM 记录详情失败")?;
            serde_json::from_slice(&bytes).map_err(|_| "SCM 记录详情损坏".into())
        })
    }

    fn limit(&self, kind: &str) -> Result<usize> {
        self.with_index(kind, |index| Ok(index.limit))
    }

    fn set_limit(&self, kind: &str, limit: usize) -> Result<usize> {
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err("保留条数必须是 1–10000 的整数".into());
        }
        self.with_index(kind, |mut index| {
            index.limit = limit;
            self.save(kind, index)?;
            Ok(limit)
        })
    }

    fn remove(&self, kind: &str, id: Option<&str>) -> Result<()> {
        self.with_index(kind, |mut index| {
            if id.is_none() {
                // 同时清理进程在发布索引之前中断时留下的详情，只识别当前类别的 UUID 文件。
                self.prepare_directory()?;
                let prefix = format!("{kind}-");
                for entry in fs::read_dir(&self.directory).map_err(|e| e.to_string())? {
                    let name = entry.map_err(|e| e.to_string())?.file_name();
                    if let Some(id) = name
                        .to_str()
                        .and_then(|s| s.strip_prefix(&prefix))
                        .and_then(|s| s.strip_suffix(".json"))
                        .filter(|s| uuid::Uuid::parse_str(s).is_ok())
                    {
                        index.pending_removals.push(id.to_owned());
                    }
                }
                index.records.clear();
                return self.save(kind, index);
            }
            index.records.retain(|r| {
                if id == Some(r.id.as_str()) {
                    index.pending_removals.push(r.id.clone());
                    false
                } else {
                    true
                }
            });
            self.save(kind, index)
        })
    }

    fn append(&self, kind: &str, summary: Value) -> Result<()> {
        self.with_index(kind, |mut index| {
            let record = Record {
                id: uuid::Uuid::new_v4().to_string(),
                timestamp: crate::build_history::now_ms(),
                summary,
            };
            self.prepare_directory()?;
            write_json(&self.detail_path(kind, &record.id)?, &record.summary)?;
            index.records.insert(0, record.header());
            self.save(kind, index)
        })
    }
}

pub(crate) fn record(app: &AppHandle, kind: &str, summary: Value) {
    // SCM 写入可能已经生效；历史落盘失败不能改变业务结果或诱发重试。
    if app.state::<Store>().append(kind, summary).is_err() {
        eprintln!("SCM 执行摘要未能保存，请检查本机历史文件和可用空间。");
    }
}

#[tauri::command]
pub(crate) async fn scm_execution_history(
    window: WebviewWindow,
    store: State<'_, Store>,
    kind: String,
) -> Result<Vec<Record>> {
    crate::ensure_backend_window(&window)?;
    store.list(&kind)
}

#[tauri::command]
pub(crate) async fn scm_execution_detail(
    window: WebviewWindow,
    store: State<'_, Store>,
    kind: String,
    id: String,
) -> Result<Value> {
    crate::ensure_backend_window(&window)?;
    store.detail(&kind, &id)
}

#[tauri::command]
pub(crate) async fn scm_history_limit(
    window: WebviewWindow,
    store: State<'_, Store>,
    kind: String,
) -> Result<usize> {
    crate::ensure_backend_window(&window)?;
    store.limit(&kind)
}

#[tauri::command]
pub(crate) async fn scm_set_history_limit(
    window: WebviewWindow,
    store: State<'_, Store>,
    kind: String,
    limit: usize,
) -> Result<usize> {
    crate::ensure_backend_window(&window)?;
    store.set_limit(&kind, limit)
}

#[tauri::command]
pub(crate) async fn scm_delete_execution(
    window: WebviewWindow,
    store: State<'_, Store>,
    kind: String,
    id: String,
) -> Result<()> {
    crate::ensure_backend_window(&window)?;
    store.remove(&kind, Some(&id))
}

#[tauri::command]
pub(crate) async fn scm_clear_history(
    window: WebviewWindow,
    store: State<'_, Store>,
    kind: String,
) -> Result<()> {
    crate::ensure_backend_window(&window)?;
    store.remove(&kind, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn persists_newest_first_and_limits_each_kind_separately() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        assert!(store.list("log").unwrap().is_empty());
        store
            .append("project", json!({"projectId": "123"}))
            .unwrap();
        for n in 0..=DEFAULT_LIMIT {
            store.append("log", json!({"returnedLines": n})).unwrap();
        }
        let reopened = Store::new(dir.path());
        let logs = reopened.list("log").unwrap();
        assert_eq!(logs.len(), DEFAULT_LIMIT);
        assert_eq!(
            reopened.detail("log", &logs[0].id).unwrap()["returnedLines"],
            DEFAULT_LIMIT
        );
        assert_eq!(
            reopened.detail("log", &logs.last().unwrap().id).unwrap()["returnedLines"],
            1
        );
        assert_ne!(logs[0].id, logs[1].id);
        assert!(logs[0].timestamp > 0);
        let projects = reopened.list("project").unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].summary["projectId"], "123");
    }

    #[test]
    fn log_list_shows_keyword_without_reading_or_duplicating_log_lines() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let text = "只应出现在详情里的日志行";
        store.append("log", json!({"keyword":"员工花名册", "logLines":[text]})).unwrap();
        let row = store.list("log").unwrap().pop().unwrap();
        assert_eq!(row.summary["keyword"], "员工花名册");
        assert!(!fs::read_to_string(store.path("log").unwrap()).unwrap().contains(text));
        assert_eq!(store.detail("log", &row.id).unwrap()["logLines"], json!([text]));
        // 即使该条详情暂不可读，折叠列表仍能只靠索引展示关键词。
        fs::remove_file(store.detail_path("log", &row.id).unwrap()).unwrap();
        assert_eq!(store.list("log").unwrap()[0].summary, row.summary);
    }

    #[test]
    fn legacy_records_expand_and_can_be_trimmed_deleted_or_cleared_independently() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        fs::create_dir_all(&store.directory).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let original = json!({"operation":"update", "projectId":"42", "changes":[{"field":"name","before":"A","after":"B"}]});
        fs::write(
            store.path("project").unwrap(),
            json!([{"id":id,"timestamp":123,"summary":original}]).to_string(),
        )
        .unwrap();
        assert_eq!(store.limit("project").unwrap(), 100);
        assert_eq!(store.detail("project", &id).unwrap(), original);
        assert!(store.list("project").unwrap()[0]
            .summary
            .get("changes")
            .is_none());
        store.set_limit("project", 2).unwrap();
        assert!(store.set_limit("project", 0).is_err());
        assert!(store.set_limit("project", 10_001).is_err());
        store.append("project", json!({"projectId":"43"})).unwrap();
        store.set_limit("project", 1).unwrap();
        assert!(store.detail("project", &id).is_err());
        let remaining = store.list("project").unwrap().remove(0);
        store.append("log", json!({"moduleId":"7"})).unwrap();
        store.remove("project", Some(&remaining.id)).unwrap();
        assert!(store.list("project").unwrap().is_empty());
        store.append("project", original).unwrap();
        let orphan = store
            .detail_path("project", &uuid::Uuid::new_v4().to_string())
            .unwrap();
        fs::write(&orphan, "{}").unwrap();
        store.remove("project", None).unwrap();
        assert!(!orphan.exists());
        let reopened = Store::new(dir.path());
        assert!(reopened.list("project").unwrap().is_empty());
        assert_eq!(reopened.limit("project").unwrap(), 1);
        assert_eq!(reopened.list("log").unwrap().len(), 1);
        assert_eq!(reopened.limit("log").unwrap(), 100);
    }

    #[test]
    fn concurrent_requests_keep_each_summary_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        std::thread::scope(|scope| {
            for id in 0..8 {
                let store = &store;
                scope.spawn(move || store.append("project", json!({"projectId": id})).unwrap());
            }
        });
        let mut ids: Vec<_> = store
            .list("project")
            .unwrap()
            .into_iter()
            .map(|r| r.summary["projectId"].as_i64().unwrap())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn corrupt_history_is_not_overwritten_and_other_kind_remains_available() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        store.append("log", json!({})).unwrap();
        let path = store.path("log").unwrap();
        fs::write(&path, "broken").unwrap();
        assert!(store.append("log", json!({})).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "broken");
        assert!(store.list("project").unwrap().is_empty());
        assert!(store.list("../config").is_err());
    }
}
