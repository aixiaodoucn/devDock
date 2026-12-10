//! 本机直连 MySQL；桌面管理入口与面向工具的启用连接入口分离。
pub(crate) mod history;
mod query;
mod store;
use query::statement;
use serde_json::{json, Value};
pub(crate) use store::{backup, valid_database_name};
use store::{Input, Profile};
use tauri::AppHandle;
type R<T> = Result<T, String>;

pub(crate) const DATABASE_REQUIRED: &str = "多库连接必须指定 database";
pub(crate) const DATABASE_NOT_SELECTED: &str = "database 不在此连接已选库中";
pub(crate) const SESSION_REQUIRED: &str =
    "MySQL 连接缺少本次会话密码，请重新输入密码或显式选择空密码";

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> R<T> + Send + 'static) -> R<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| "MySQL 本机配置任务失败")?
}
#[tauri::command]
pub async fn mysql_direct_status(window: tauri::WebviewWindow, app: AppHandle) -> R<Value> {
    crate::ensure_backend_window(&window)?;
    blocking(move || store::list(&app)).await
}
#[tauri::command]
pub async fn mysql_direct_save(
    window: tauri::WebviewWindow,
    app: AppHandle,
    connection: Input,
) -> R<Value> {
    crate::ensure_backend_window(&window)?;
    blocking(move || store::save(&app, connection)).await
}
#[tauri::command]
pub async fn mysql_direct_remove(
    window: tauri::WebviewWindow,
    app: AppHandle,
    connection_id: String,
) -> R<Value> {
    crate::ensure_backend_window(&window)?;
    blocking(move || store::remove(&app, &connection_id)).await
}
#[tauri::command]
pub async fn mysql_direct_test(
    window: tauri::WebviewWindow,
    app: AppHandle,
    connection: Input,
) -> R<Value> {
    crate::ensure_backend_window(&window)?;
    let (p, password) = blocking(move || store::testing(&app, connection)).await?;
    query::test_connection(&p, &password).await
}

pub fn has_enabled(app: &AppHandle) -> bool {
    store::has_enabled(app).unwrap_or(false)
}

pub(crate) async fn enabled_snapshot(app: AppHandle) -> Option<bool> {
    // 快照只检查本机配置和凭据，不发起数据库连接。
    blocking(move || store::has_enabled(&app)).await.ok()
}
fn field<'a>(args: &'a Value, key: &str, max: usize) -> R<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= max)
        .ok_or_else(|| format!("参数 {key} 缺失、为空或过长"))
}
pub async fn call(app: &AppHandle, name: &str, args: &Value) -> R<Value> {
    let app = app.clone();
    if name == "mysql_list_connections" {
        return blocking(move || store::tool_list(&app)).await;
    }
    let arg = match name {
        "mysql_execute" => {
            let sql = field(args, "sql", 32768)?;
            statement(sql)?;
            sql
        }
        "mysql_list_tables" => "",
        "mysql_describe_table" => field(args, "table", 256)?,
        _ => return Err("未知 MySQL 工具".into()),
    };
    let id = field(args, "connectionId", 64)?.to_owned();
    let requested = args
        .get("database")
        .map(|value| {
            value
                .as_str()
                .filter(|name| valid_database_name(name))
                .map(str::to_owned)
                .ok_or("参数 database 为空、过长或包含无效字符")
        })
        .transpose()?;
    let config_app = app.clone();
    let (p, password, database) =
        blocking(move || store::selected(&config_app, &id, requested.as_deref())).await?;
    let target = format!("{} · {database}", p.name);
    history::record(&app, name, target, history::preview(name, arg), async {
        let mut conn = query::connect(&p, &password, &database).await?;
        let mut result = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            query::run(&mut conn, name, arg),
        )
        .await
        .map_err(|_| "MySQL 操作超时；写操作结果未知，请勿直接重试")??;
        result["database"] = json!(database);
        Ok(result)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_profile_migrates_to_an_array_without_changing_its_identity() {
        let profile: Profile = serde_json::from_value(json!({
            "id":"stored-id","name":"local","host":"localhost","port":3306,
            "username":"user","database":"App","enabled":true,"secret":"sealed-reference"
        }))
        .unwrap();
        assert_eq!(profile.public(None, false)["databases"], json!(["App"]));
        assert_eq!(profile.public(None, false)["database"], "App");
        let migrated = serde_json::to_value(profile).unwrap();
        assert_eq!(migrated["databases"], json!(["App"]));
        assert!(migrated.get("database").is_none());
        assert_eq!(migrated["id"], "stored-id");
        assert!(migrated.get("secret").is_none());
        assert!(serde_json::from_value::<Profile>(migrated).is_ok());
    }

    #[test]
    fn multi_database_input_keeps_exact_names_and_rejects_invalid_selections() {
        let mut draft = json!({
            "name":"local","host":"localhost","port":3306,"username":"user",
            "database":"legacy","databases":["app","App"," app"],"enabled":true
        });
        let input: Input = serde_json::from_value(draft.clone()).unwrap();
        let public = input
            .profile("id".into(), false)
            .unwrap()
            .public(None, false);
        assert_eq!(public["databases"], draft["databases"]);
        assert!(public.get("database").is_none());

        for selection in [
            json!([]),
            json!(["app", "app"]),
            json!([" "]),
            json!(["bad\0name"]),
            json!(["x".repeat(256)]),
        ] {
            draft["databases"] = selection;
            let input: Input = serde_json::from_value(draft.clone()).unwrap();
            assert!(input.profile("id".into(), false).is_err());
        }
        draft.as_object_mut().unwrap().remove("databases");
        let input: Input = serde_json::from_value(draft).unwrap();
        assert_eq!(
            input
                .profile("id".into(), false)
                .unwrap()
                .public(None, false)["databases"],
            json!(["legacy"])
        );
    }

    #[test]
    fn only_one_unambiguous_dml_statement() {
        for sql in [
            " SELECT 1;  ",
            "insert into t values ('a;#/*')",
            "UPDATE `t` set n=2",
            "INSERT INTO `orders` (`id`) VALUES (1)",
            "delete from t where s='it''s ok'",
        ] {
            assert!(statement(sql).is_ok(), "{sql}");
        }
        for sql in [
            "select 1; drop table t",
            "/*!50000 SELECT 1 */",
            "select 1 -- x",
            "select 1#x",
            "select 1 /*x*/",
            "create table t(x int)",
            "select 'unterminated",
            "select 'a\\'b'",
            "select 1 into outfile 'x'",
            "select load_file('x')",
            "select `load_file` ('x')",
            "select 1;;",
            "select\0 1",
        ] {
            assert!(statement(sql).is_err(), "{sql}");
        }
    }

    // 仅手动对一次性 TLS 测试库运行；只操作连接级临时表，断开连接自动销毁。
    #[test]
    #[ignore = "需要显式提供 MYSQL_DIRECT_TEST_* 一次性数据库凭据"]
    fn disposable_mysql_crud_and_limits() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(disposable_mysql());
    }
    async fn disposable_mysql() {
        use sqlx::Executor;
        let env = |key: &str| {
            std::env::var(format!("MYSQL_DIRECT_TEST_{key}")).expect("请配置一次性测试库")
        };
        let input: Input = serde_json::from_value(json!({"name":"disposable", "host":env("HOST"), "port":env("PORT").parse::<u16>().unwrap(), "username":env("USER"), "database":env("DATABASE"), "enabled":true})).unwrap();
        let profile = input.profile("test".into(), false).unwrap();
        let mut conn = query::connect(
            &profile,
            &env("PASSWORD"),
            profile.target_database(None).unwrap(),
        )
        .await
        .unwrap();
        conn.execute("CREATE TEMPORARY TABLE mysql_direct_crud_sample (id INT PRIMARY KEY, data VARBINARY(16), amount DECIMAL(12,4))").await.unwrap();
        for (sql, count) in [("INSERT INTO `mysql_direct_crud_sample` (`id`,data,amount) VALUES (1,X'ff00',1.5000),(2,NULL,0)",2),("UPDATE mysql_direct_crud_sample SET amount=2.2500 WHERE id=1",1),("DELETE FROM mysql_direct_crud_sample WHERE id=2",1)] {
            assert_eq!(query::run(&mut conn,"mysql_execute",sql).await.unwrap()["affectedRows"],count);
        }
        let selected = query::run(
            &mut conn,
            "mysql_execute",
            "SELECT id,data,amount FROM mysql_direct_crud_sample",
        )
        .await
        .unwrap();
        assert_eq!(selected["rows"], json!([[1,{"hex":"ff00"},"2.2500"]]));
        assert!(
            query::run(&mut conn, "mysql_execute", "SELECT REPEAT('a',32769)")
                .await
                .is_err()
        );
    }

    #[test]
    fn tls_mode_defaults_to_identity_for_legacy_config_and_input() {
        use sqlx::mysql::MySqlSslMode;

        let legacy_input = json!({"name":"local","host":"localhost","port":3306,"username":"user","database":"app","enabled":true});
        let input: Input = serde_json::from_value(legacy_input.clone()).unwrap();
        let profile = input.profile("id".into(), false).unwrap();
        assert_eq!(profile.public(None, false)["tlsMode"], "verifyIdentity");
        assert!(matches!(
            query::connect_options(&profile, "", Some("app")).get_ssl_mode(),
            MySqlSslMode::VerifyIdentity
        ));

        let mut legacy_config = legacy_input;
        legacy_config["id"] = json!("id");
        legacy_config["secret"] = Value::Null;
        let profile: Profile = serde_json::from_value(legacy_config).unwrap();
        assert_eq!(profile.public(None, false)["tlsMode"], "verifyIdentity");
    }

    #[test]
    fn tls_mode_requires_an_explicit_supported_value() {
        use sqlx::mysql::MySqlSslMode;

        let mut draft = json!({"name":"local","host":"localhost","port":3306,"username":"user","database":"app","enabled":true,"tlsMode":"required"});
        let input: Input = serde_json::from_value(draft.clone()).unwrap();
        let profile = input.profile("id".into(), false).unwrap();
        let saved = serde_json::to_value(profile).unwrap();
        assert_eq!(saved["tlsMode"], "required");
        let profile: Profile = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(profile.public(None, false)["tlsMode"], "required");
        assert!(matches!(
            query::connect_options(&profile, "", Some("app")).get_ssl_mode(),
            MySqlSslMode::Required
        ));

        // 显式禁用 TLS 适用于公网连接；不以主机名或握手结果自动降级。
        draft["host"] = json!("db.example.com");
        draft["tlsMode"] = json!("disabled");
        let input: Input = serde_json::from_value(draft.clone()).unwrap();
        let profile = input.profile("id".into(), false).unwrap();
        let saved = serde_json::to_value(profile).unwrap();
        assert_eq!(saved["tlsMode"], "disabled");
        let profile: Profile = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(profile.public(None, false)["tlsMode"], "disabled");
        assert!(matches!(
            query::connect_options(&profile, "", Some("app")).get_ssl_mode(),
            MySqlSslMode::Disabled
        ));

        for invalid in [json!("preferred"), json!("DISABLED"), Value::Null] {
            draft["tlsMode"] = invalid.clone();
            let mut saved = saved.clone();
            saved["tlsMode"] = invalid;
            assert!(serde_json::from_value::<Input>(draft.clone()).is_err());
            assert!(serde_json::from_value::<Profile>(saved).is_err());
        }
    }

    #[test]
    fn validates_limits_and_checks_enabled_before_session_access() {
        assert!(statement(&format!("SELECT '{}'", "a".repeat(32768))).is_err());
        let mut input: Input = serde_json::from_value(json!({"name":"local","host":"localhost","port":3306,"username":"user","database":"app","enabled":false,"password":"sentinel-secret"})).unwrap();
        let mut profiles = vec![input.profile("key".into(), false).unwrap()];
        assert!(store::enabled(&profiles, "key").is_err());
        profiles[0].enabled = true;
        assert!(store::enabled(&profiles, "wrong").is_err());
        assert!(store::enabled(&profiles, "key").is_ok());
        assert!(!serde_json::to_string(&profiles)
            .unwrap()
            .contains("sentinel-secret"));
        input.password = Some("x".repeat(1025));
        assert!(input.profile("id".into(), false).is_err());
    }
}
