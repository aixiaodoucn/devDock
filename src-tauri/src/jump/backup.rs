use super::*;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Backup {
    // null 表示显式清空；缺少字段是无效备份，不能解释为清空请求。
    #[serde(deserialize_with = "Option::<Config>::deserialize")]
    config: Option<Config>,
}

pub(crate) fn validate(backup: &Backup) -> Result<()> {
    if let Some(config) = &backup.config {
        validate_config(config)?;
        if !config._legacy_services.is_empty() {
            return Err("Jump 备份不支持旧服务列表字段。".into());
        }
    }
    Ok(())
}

fn export_at(path: &Path) -> Result<Backup> {
    let mut config: Option<Config> = read_file(path)?;
    if let Some(config) = &mut config {
        config._legacy_services.clear();
    }
    let backup = Backup { config };
    validate(&backup)?;
    Ok(backup)
}

pub(crate) fn export(app: &AppHandle) -> Result<Backup> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|_| "无法定位 Jump 本机数据目录。")?;
    let runtime = app.state::<Runtime>();
    let _guard = runtime
        .credential
        .try_lock()
        .map_err(|_| "Jump 正在执行其他操作，请稍后重试。")?;
    export_at(&dir.join(CONFIG_FILE))
}

fn same_endpoint(a: &Config, b: &Config) -> bool {
    a.host == b.host && a.port == b.port && a.username == b.username
}

fn restore_at(path: &Path, backup: &Backup, replace: bool) -> Result<bool> {
    validate(backup)?;
    let local = export_at(path)?.config;
    let Some(incoming) = &backup.config else {
        if replace && local.is_some() {
            fs::remove_file(path).map_err(|_| "无法清空 Jump 配置。")?;
            return Ok(true);
        }
        return Ok(false);
    };
    let mut next = incoming.clone();
    if let Some(mut existing) = local {
        if replace {
            // Jump 的密码绑定不区分 RSA 策略；备份不能替本机已有端点开启弱算法。
            if same_endpoint(&existing, incoming) && !existing.legacy_rsa && incoming.legacy_rsa {
                return Err(
                    "无法通过备份为本机 Jump 端点启用旧 RSA 算法；请合并或手工配置。".into(),
                );
            }
        } else {
            // 不在不同跳板机间迁移资产绑定。相同端点仅补充不重名的环境。
            if !same_endpoint(&existing, incoming) {
                return Ok(false);
            }
            let names: HashSet<_> = existing
                .environments
                .iter()
                .map(|env| env.name.to_ascii_lowercase())
                .collect();
            let count = existing.environments.len();
            existing.environments.extend(
                incoming
                    .environments
                    .iter()
                    .filter(|env| !names.contains(&env.name.to_ascii_lowercase()))
                    .cloned(),
            );
            if existing.environments.len() == count {
                return Ok(false);
            }
            validate_config(&existing)?;
            next = existing;
        }
    }
    write_file(path, &next)?;
    Ok(true)
}

pub(crate) fn restore(app: &AppHandle, backup: &Backup, replace: bool) -> Result<()> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|_| "无法定位 Jump 本机数据目录。")?;
    let runtime = app.state::<Runtime>();
    let _guard = runtime
        .credential
        .try_lock()
        .map_err(|_| "Jump 正在执行其他操作，请稍后重试。")?;
    if restore_at(&dir.join(CONFIG_FILE), backup, replace)? {
        // 关闭按旧配置建立的连接，但不读写内存或持久化密码。
        runtime.connections.clear();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(host: &str, names: &[&str]) -> Backup {
        serde_json::from_value(json!({"config":{"host":host,"port":2222,"username":"tester","legacyRsa":false,"environments":names.iter().map(|name|json!({"name":name,"asset":"app","systemUser":"reader"})).collect::<Vec<_>>()}})).unwrap()
    }

    #[test]
    fn backup_merge_respects_endpoint_and_replace_can_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(CONFIG_FILE);
        let local = section("local", &["A"]);
        let other = section("other", &["other"]);
        assert!(export_at(&path).unwrap().config.is_none());
        assert!(restore_at(&path, &local, false).unwrap());
        assert!(!restore_at(&path, &other, false).unwrap());
        assert!(restore_at(&path, &section("local", &["a", "b"]), false).unwrap());
        let merged = export_at(&path).unwrap().config.unwrap();
        assert_eq!(
            merged
                .environments
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            ["A", "b"]
        );
        assert!(restore_at(&path, &other, true).unwrap());
        let creds = Credential::for_config(local.config.as_ref().unwrap(), "local-only".into());
        assert!(!creds.matches(&export_at(&path).unwrap().config.unwrap()));
        assert!(!restore_at(&path, &Backup::default(), false).unwrap());
        assert!(restore_at(&path, &Backup::default(), true).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn backup_rejects_passwords_invalid_bindings_and_weakening_existing_endpoint() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(CONFIG_FILE);
        let local = section("local", &["dev"]);
        restore_at(&path, &local, true).unwrap();
        let original = fs::read(&path).unwrap();
        let mut value = serde_json::to_value(&local).unwrap();
        value["config"]["password"] = json!("not-portable");
        assert!(serde_json::from_value::<Backup>(value).is_err());
        assert!(serde_json::from_value::<Backup>(json!({})).is_err());
        let mut weak = local.clone();
        weak.config.as_mut().unwrap().legacy_rsa = true;
        assert!(restore_at(&path, &weak, true).is_err());
        assert!(restore_at(&path, &section("local", &["a", "A"]), true).is_err());
        assert_eq!(fs::read(path).unwrap(), original);
    }
}
