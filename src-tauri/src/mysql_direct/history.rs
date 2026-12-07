//! 本机直连的执行历史，复用 SQLPad 的存储格式，但不共享缓存或重跑能力。
use super::{blocking, R};
use crate::sqlpad::history::{Detail, History, Summary};
use serde_json::Value;
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::{AppHandle, Manager, WebviewWindow};

const DIRECTORY: &str = "mysql-direct-history";
const START_ERROR: &str = "MYSQL_HISTORY_START";
const FINISH_WARNING: &str = "无法保存本机 MySQL 执行结果；数据库操作已返回成功，请勿重复执行";

#[derive(Clone, Default)]
pub(crate) struct MysqlHistory(Arc<History>);

fn directory(app: &AppHandle) -> R<PathBuf> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(|_| "无法定位 MySQL 执行记录")?
        .join(DIRECTORY))
}

pub(super) fn preview(tool: &str, arg: &str) -> String {
    match tool {
        "mysql_list_tables" => "查询当前库的 information_schema.TABLES".into(),
        "mysql_describe_table" => {
            format!("查询当前库的 information_schema.COLUMNS（table = {arg:?}）")
        }
        _ => arg.to_owned(),
    }
}

impl MysqlHistory {
    async fn record(
        &self,
        dir: PathBuf,
        tool: &str,
        connection: String,
        sql: String,
        operation: impl Future<Output = R<Value>>,
    ) -> R<Value> {
        let store = self.0.clone();
        let start_dir = dir.clone();
        let tool = tool.to_owned();
        // 只有在待定记录持久化后才轮询数据库操作；取消后保留待定记录，不推断是否执行。
        let id = blocking(move || store.start_unreplayable(&start_dir, &tool, &connection, &sql))
            .await
            .map_err(|_| START_ERROR)?;
        let mut outcome = operation.await;
        let public_outcome = outcome
            .as_ref()
            .cloned()
            .map_err(|e| crate::log_mcp::mysql_error(e));
        let store = self.0.clone();
        let saved = blocking(move || {
            store.finish_public(&dir, &id, public_outcome.as_ref().map_err(|e| *e))
        })
        .await;
        // 写入已获成功确认时，磁盘故障不能把它变成可能触发重试的执行错误。
        if saved.is_err() {
            if let Ok(Value::Object(value)) = &mut outcome {
                value.insert("historyWarning".into(), FINISH_WARNING.into());
            }
        }
        outcome
    }
}

pub(super) async fn record(
    app: &AppHandle,
    tool: &str,
    connection: String,
    sql: String,
    operation: impl Future<Output = R<Value>>,
) -> R<Value> {
    let dir = directory(app).map_err(|_| START_ERROR)?;
    let store = app.try_state::<MysqlHistory>().ok_or(START_ERROR)?;
    store.record(dir, tool, connection, sql, operation).await
}

async fn access<T: Send + 'static>(
    window: WebviewWindow,
    app: AppHandle,
    f: impl FnOnce(&History, &Path) -> R<T> + Send + 'static,
) -> R<T> {
    crate::ensure_backend_window(&window)?;
    let dir = directory(&app)?;
    blocking(move || {
        let store = app.state::<MysqlHistory>();
        f(&store.0, &dir).map_err(|e| e.replace("SQLPad", "MySQL"))
    })
    .await
}

#[tauri::command]
pub(crate) async fn mysql_execution_history(
    window: WebviewWindow,
    app: AppHandle,
) -> R<Vec<Summary>> {
    access(window, app, History::list).await
}

#[tauri::command]
pub(crate) async fn mysql_execution_detail(
    window: WebviewWindow,
    app: AppHandle,
    id: String,
) -> R<Detail> {
    access(window, app, move |store, dir| {
        Ok(store.detail(dir, &id)?.into_detail())
    })
    .await
}

#[tauri::command]
pub(crate) async fn mysql_history_limit(window: WebviewWindow, app: AppHandle) -> R<usize> {
    access(window, app, History::limit).await
}

#[tauri::command]
pub(crate) async fn mysql_set_history_limit(
    window: WebviewWindow,
    app: AppHandle,
    limit: usize,
) -> R<usize> {
    access(window, app, move |store, dir| store.set_limit(dir, limit)).await
}

#[tauri::command]
pub(crate) async fn mysql_delete_execution(
    window: WebviewWindow,
    app: AppHandle,
    id: String,
) -> R<()> {
    access(window, app, move |store, dir| store.remove(dir, Some(&id))).await
}

#[tauri::command]
pub(crate) async fn mysql_clear_history(window: WebviewWindow, app: AppHandle) -> R<()> {
    access(window, app, |store, dir| store.remove(dir, None)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, future::pending};

    fn run(test: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test);
    }

    #[test]
    fn records_pending_before_execution_then_stores_result_without_replay() {
        run(async {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join(DIRECTORY);
            let store = MysqlHistory::default();
            let outcome = json!({"affectedRows":1,"lastInsertId":"0","database":"demo"});
            let sql = " UPDATE item SET active=0 WHERE id=1; ";
            store
                .record(
                    dir.clone(),
                    "mysql_execute",
                    "test · demo".into(),
                    sql.into(),
                    async {
                        let index = serde_json::to_value(store.0.list(&dir).unwrap()).unwrap();
                        assert_eq!(index[0]["connection"], "test · demo");
                        assert_eq!(index[0]["tool"], "mysql_execute");
                        assert_eq!(index[0]["canRerun"], false);
                        assert_eq!(index[0]["hasResult"], false);
                        assert!(index[0]["startedAt"].as_u64().unwrap() > 0);
                        let id = index[0]["id"].as_str().unwrap();
                        let detail =
                            serde_json::to_value(store.0.detail(&dir, id).unwrap().into_detail())
                                .unwrap();
                        assert_eq!(detail["sql"], sql);
                        assert!(detail["error"].as_str().unwrap().contains("勿自动重试"));
                        Ok(outcome.clone())
                    },
                )
                .await
                .unwrap();
            let index = serde_json::to_value(store.0.list(&dir).unwrap()).unwrap();
            assert_eq!(index[0]["hasResult"], true);
            let id = index[0]["id"].as_str().unwrap();
            let disk = serde_json::to_value(store.0.detail(&dir, id).unwrap()).unwrap();
            assert_eq!(disk["result"], outcome);
            assert!(disk["error"].is_null());
            assert!(disk.get("replay").is_none());
        });
    }

    #[test]
    fn retains_unknown_state_when_the_call_is_cancelled_after_start() {
        run(async {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join(DIRECTORY);
            let store = MysqlHistory::default();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let task_dir = dir.clone();
            let task = tokio::spawn(async move {
                store
                    .record(
                        task_dir,
                        "mysql_execute",
                        "test · demo".into(),
                        "DELETE FROM t".into(),
                        async {
                            tx.send(()).unwrap();
                            pending::<R<Value>>().await
                        },
                    )
                    .await
            });
            rx.await.unwrap();
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            let reopened = MysqlHistory::default();
            let rows = serde_json::to_value(reopened.0.list(&dir).unwrap()).unwrap();
            let record = reopened
                .0
                .detail(&dir, rows[0]["id"].as_str().unwrap())
                .unwrap();
            let detail = serde_json::to_value(record.into_detail()).unwrap();
            assert!(detail["result"].is_null());
            assert!(detail["error"].as_str().unwrap().contains("勿自动重试"));
        });
    }

    #[test]
    fn keeps_fixed_history_errors_and_keeps_database_outcomes_on_write_failure() {
        run(async {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join(DIRECTORY);
            let store = MysqlHistory::default();
            let raw = "driver diagnostic with a private value";
            assert_eq!(
                store
                    .record(
                        dir.clone(),
                        "mysql_list_tables",
                        "test · demo".into(),
                        "list tables".into(),
                        async { Err(raw.into()) }
                    )
                    .await
                    .unwrap_err(),
                raw
            );
            let rows = serde_json::to_value(store.0.list(&dir).unwrap()).unwrap();
            let id = rows[0]["id"].as_str().unwrap();
            let disk = fs::read_to_string(dir.join(format!("execution-{id}.json"))).unwrap();
            assert!(!disk.contains(raw));
            assert!(disk.contains("勿自动重试"));

            let returned = store
                .record(
                    dir.clone(),
                    "mysql_execute",
                    "test · demo".into(),
                    "UPDATE t SET id=0".into(),
                    async {
                        // 让索引仍存在，但详情不可读，以模拟数据库成功后历史落盘失败。
                        let rows = serde_json::to_value(store.0.list(&dir).unwrap()).unwrap();
                        let id = rows[0]["id"].as_str().unwrap();
                        fs::write(dir.join(format!("execution-{id}.json")), b"broken detail")
                            .unwrap();
                        Ok(json!({"affectedRows":2}))
                    },
                )
                .await
                .unwrap();
            assert_eq!(returned["affectedRows"], 2);
            assert_eq!(returned["historyWarning"], FINISH_WARNING);

            let file = temp.path().join("not-a-directory");
            fs::write(&file, b"").unwrap();
            let error = MysqlHistory::default()
                .record(
                    file,
                    "mysql_execute",
                    "test · demo".into(),
                    "DELETE FROM t".into(),
                    async { panic!("must not execute without a pending record") },
                )
                .await
                .unwrap_err();
            assert_eq!(error, START_ERROR);
        });
    }

    #[test]
    fn uses_an_independent_index_and_retention_without_replaying_metadata() {
        run(async {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join(DIRECTORY);
            let sqlpad_dir = temp.path().join("sqlpad-history");
            let sqlpad = History::default();
            let mysql = MysqlHistory::default();
            assert_eq!(sqlpad.set_limit(&sqlpad_dir, 2).unwrap(), 2);
            assert_eq!(mysql.0.set_limit(&dir, 1).unwrap(), 1);
            sqlpad
                .start_unreplayable(&sqlpad_dir, "query", "prod", "SELECT 1")
                .unwrap();
            for tool in ["mysql_list_tables", "mysql_describe_table"] {
                mysql
                    .record(
                        dir.clone(),
                        tool,
                        "test · demo".into(),
                        preview(tool, "table\"name"),
                        async { Ok(json!({"rows":[]})) },
                    )
                    .await
                    .unwrap();
            }
            let rows = serde_json::to_value(mysql.0.list(&dir).unwrap()).unwrap();
            assert_eq!(rows.as_array().unwrap().len(), 1);
            assert_eq!(rows[0]["tool"], "mysql_describe_table");
            let id = rows[0]["id"].as_str().unwrap();
            let record = mysql.0.detail(&dir, id).unwrap();
            let detail = serde_json::to_value(record.into_detail()).unwrap();
            assert_eq!(
                detail["sql"],
                "查询当前库的 information_schema.COLUMNS（table = \"table\\\"name\"）"
            );
            mysql.0.remove(&dir, Some(id)).unwrap();
            mysql.0.remove(&dir, None).unwrap();
            assert!(mysql.0.list(&dir).unwrap().is_empty());
            assert_eq!(MysqlHistory::default().0.limit(&dir).unwrap(), 1);
            assert_eq!(sqlpad.limit(&sqlpad_dir).unwrap(), 2);
            assert_eq!(sqlpad.list(&sqlpad_dir).unwrap().len(), 1);
        });
    }
}
