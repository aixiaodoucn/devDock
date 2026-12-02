//! 本机 SCM 部署历史，仅保存任务与模块状态。
use crate::config::{self, Result};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

const MAX_RECORDS: usize = 20;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub task_id: String,
    pub project_id: String,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub status: String,
    pub items: Vec<HistoryItem>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    pub module_name: String,
    pub action: String,
    pub stage: String,
    pub status: String,
}

pub struct Store {
    path: PathBuf,
    // 保存失败时保留最新快照，下次有状态更新时一并补写。
    pending: Mutex<Vec<Record>>,
}

impl Store {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("scm-deploy-history.json"),
            pending: Mutex::default(),
        }
    }

    pub fn list(&self) -> Result<Vec<Record>> {
        let pending = self.pending.lock().map_err(|_| "部署历史锁异常")?;
        Ok(merge(self.read()?, &pending))
    }

    pub fn save(&self, record: Record) -> Result<()> {
        let mut pending = self.pending.lock().map_err(|_| "部署历史锁异常")?;
        let records = merge(std::mem::take(&mut *pending), &[record]);
        *pending = records;
        self.flush(self.read()?, &mut pending)
    }

    // 在应用取得单实例锁后调用。仍在远端运行的操作无法判定结果或结束时间。
    pub fn recover(&self) -> Result<usize> {
        let mut pending = self.pending.lock().map_err(|_| "部署历史锁异常")?;
        let records = self.read()?;
        let interrupted: Vec<_> = merge(records.clone(), &pending)
            .into_iter()
            .filter(|record| crate::scm_deploy::active(&record.status))
            .map(|mut record| {
                record.status = "interrupted".into();
                record.ended_at = None;
                for item in &mut record.items {
                    if item.status == "running" {
                        item.status = "interrupted".into();
                    }
                }
                record
            })
            .collect();
        let count = interrupted.len();
        // 旧版本的历史文件即使全是结束记录，启动时也要写回裁剪结果。
        if count > 0 || records.len() > MAX_RECORDS {
            *pending = merge(std::mem::take(&mut *pending), &interrupted);
            self.flush(records, &mut pending)?;
        }
        Ok(count)
    }

    fn read(&self) -> Result<Vec<Record>> {
        match fs::read_to_string(&self.path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|_| "SCM 部署历史文件损坏，已保留原文件".into())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(format!("读取 SCM 部署历史失败：{error}")),
        }
    }

    fn flush(&self, records: Vec<Record>, pending: &mut Vec<Record>) -> Result<()> {
        let text = serde_json::to_string(&merge(records, pending)).map_err(|e| e.to_string())?;
        config::atomic_write(&self.path, &text)?;
        pending.clear();
        Ok(())
    }
}

fn merge(mut records: Vec<Record>, updates: &[Record]) -> Vec<Record> {
    records.retain(|record| {
        !updates
            .iter()
            .any(|update| update.task_id == record.task_id)
    });
    let mut merged = updates.to_vec();
    merged.extend(records);
    // 活动任务由队列管理，部署历史按开始时间保留最近的记录。
    merged.sort_by_key(|record| Reverse(record.started_at));
    merged.truncate(MAX_RECORDS);
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(id: &str, started_at: u64, status: &str) -> Record {
        Record {
            task_id: id.into(),
            project_id: "9106".into(),
            started_at,
            ended_at: (status == "success").then_some(started_at + 1),
            status: status.into(),
            items: vec![HistoryItem {
                module_name: "demo-api".into(),
                action: "maven".into(),
                stage: "maven".into(),
                status: status.into(),
            }],
        }
    }

    #[test]
    fn scm_deploy_history_restarts_without_inventing_end_times() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        assert!(store.list().unwrap().is_empty());
        for (index, status) in ["running", "blocked", "unverified", "success"]
            .into_iter()
            .enumerate()
        {
            store.save(record(status, index as u64, status)).unwrap();
        }
        assert!(store.list().unwrap()[1..]
            .iter()
            .all(|r| r.ended_at.is_none()));
        let reopened = Store::new(dir.path());
        assert_eq!(reopened.recover().unwrap(), 3);
        let records = Store::new(dir.path()).list().unwrap();
        assert_eq!(
            serde_json::to_value(&records[0]).unwrap(),
            json!({
                "taskId":"success", "projectId":"9106", "startedAt":3, "endedAt":4,
                "status":"success", "items":[{"moduleName":"demo-api","action":"maven","stage":"maven","status":"success"}]
            })
        );
        assert!(records[1..]
            .iter()
            .all(|r| r.status == "interrupted" && r.ended_at.is_none()));
        assert_eq!(records[1].items[0].status, "unverified");
        assert_eq!(records[3].items[0].status, "interrupted");
        assert_eq!(reopened.recover().unwrap(), 0);
    }

    #[test]
    fn scm_deploy_history_upserts_trims_and_sorts_by_start_time() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        store.save(record("paused", 0, "blocked")).unwrap();
        for i in (1..=21).rev() {
            let status = if i == 21 { "running" } else { "success" };
            store.save(record(&i.to_string(), i, status)).unwrap();
        }
        store.save(record("21", 21, "success")).unwrap();
        store.save(record("paused", 0, "running")).unwrap();
        let records = store.read().unwrap();
        assert_eq!(records[0].status, "success");
        assert_eq!(
            records.iter().map(|r| r.started_at).collect::<Vec<_>>(),
            (2..=21).rev().collect::<Vec<_>>()
        );
    }

    #[test]
    fn scm_deploy_history_recover_persists_trim_for_completed_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let records: Vec<_> = (0..25)
            .map(|i| record(&i.to_string(), i, "success"))
            .collect();
        fs::write(&store.path, serde_json::to_string(&records).unwrap()).unwrap();

        assert_eq!(store.recover().unwrap(), 0);
        let records = Store::new(dir.path()).read().unwrap();
        assert_eq!(
            records.iter().map(|r| r.started_at).collect::<Vec<_>>(),
            (5..25).rev().collect::<Vec<_>>()
        );
        assert!(records.iter().all(|r| r.status == "success"));
    }

    #[test]
    fn scm_deploy_history_retries_failed_writes_and_preserves_corrupt_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        fs::write(&store.path, "{broken").unwrap();
        assert!(store.save(record("a", 1, "success")).is_err());
        assert!(store.recover().is_err());
        assert!(store.list().is_err());
        assert_eq!(fs::read_to_string(&store.path).unwrap(), "{broken");
        fs::remove_file(&store.path).unwrap();
        assert_eq!(store.list().unwrap()[0].status, "success");
        store.save(record("b", 2, "running")).unwrap();
        let records = Store::new(dir.path()).list().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].task_id, "a");
    }
}
