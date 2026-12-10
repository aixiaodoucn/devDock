use super::*;
use serde::{Deserialize, Serialize};

// 备份仅接受当前的公开配置字段；本机文件兼容的旧 secret 字段不属于此格式。
#[derive(Serialize, Deserialize)]
#[serde(remote = "Profile", rename_all = "camelCase", deny_unknown_fields)]
struct PortableProfile {
    id: String,
    name: String,
    host: String,
    port: u16,
    username: String,
    databases: Vec<String>,
    enabled: bool,
    tls_mode: TlsMode,
}

#[derive(Clone, Serialize, Deserialize)]
struct Connection(#[serde(with = "PortableProfile")] Profile);

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Backup {
    connections: Vec<Connection>,
}

pub(crate) fn validate(backup: &Backup) -> R<()> {
    let mut ids = HashSet::new();
    for Connection(p) in &backup.connections {
        if p.id.trim().is_empty()
            || p.id.len() > 64
            || p.id.chars().any(char::is_control)
            || !ids.insert(&p.id)
        {
            return Err("MySQL 备份含无效或重复的连接 ID".into());
        }
        validate_fields(&p.name, &p.host, p.port, &p.username)?;
        validate_databases(&p.databases, false)?;
    }
    if serde_json::to_vec(&backup.connections)
        .map_err(|_| STORE_ERR)?
        .len() as u64
        > MAX_CONFIG
    {
        return Err(STORE_ERR.into());
    }
    Ok(())
}

fn export_at(path: &Path) -> R<Backup> {
    let backup = Backup {
        connections: load_from(path)?.into_iter().map(Connection).collect(),
    };
    validate(&backup)?;
    Ok(backup)
}

pub(crate) fn export(app: &tauri::AppHandle) -> R<Backup> {
    let _guard = SESSIONS.lock().map_err(|_| STORE_ERR)?;
    export_at(&path(app)?)
}

fn restore_at(path: &Path, backup: &Backup, replace: bool) -> R<()> {
    validate(backup)?;
    let mut profiles = if replace {
        Vec::new()
    } else {
        load_from(path)?
    };
    // 合并只补充本地没有的连接，保持本地顺序及端点、权限设置。
    let ids: HashSet<_> = profiles.iter().map(|p| p.id.clone()).collect();
    profiles.extend(
        backup
            .connections
            .iter()
            .filter(|Connection(p)| !ids.contains(&p.id))
            .map(|Connection(p)| p.clone()),
    );
    stage_profiles(path, &profiles)?
        .persist(path)
        .map_err(|_| STORE_ERR)?;
    // 不读写会话或私有密码表；现有凭据查找始终校验 ID、端点、账号和 TLS 模式。
    Ok(())
}

pub(crate) fn restore(app: &tauri::AppHandle, backup: &Backup, replace: bool) -> R<()> {
    let _guard = SESSIONS.lock().map_err(|_| STORE_ERR)?;
    restore_at(&path(app)?, backup, replace)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, host: &str) -> Value {
        json!({"id":id,"name":"work","host":host,"port":3306,"username":"u","databases":["db"],"enabled":true,"tlsMode":"verifyIdentity"})
    }

    #[test]
    fn backup_merge_replace_and_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("connections.json");
        let passwords = tmp.path().join("mysql-direct-passwords.json");
        let local = row("local", "old");
        let kept = row("kept", "keep");
        let changed = row("local", "new");
        let added = row("added", "new");
        let mut legacy = local.clone();
        legacy["secret"] = json!("private");
        fs::write(&path, json!([legacy, kept]).to_string()).unwrap();
        fs::write(&passwords, b"untouched").unwrap();
        let mut sessions = Sessions::with_fixture(tmp.path());
        let original = export_at(&path).unwrap();
        let profile = &original.connections[0].0;
        sessions.transient.0.insert(
            profile.id.clone(),
            BoundPassword::new(profile, "local-only".into()),
        );
        assert_eq!(
            serde_json::to_value(original).unwrap()["connections"],
            json!([local, kept])
        );
        let incoming = serde_json::from_value(json!({"connections":[changed, added]})).unwrap();
        restore_at(&path, &incoming, false).unwrap();
        assert_eq!(
            serde_json::to_value(export_at(&path).unwrap()).unwrap()["connections"],
            json!([local, kept, added])
        );
        assert!(sessions.transient.0.contains_key("local"));
        restore_at(&path, &incoming, true).unwrap();
        assert_eq!(
            serde_json::to_value(export_at(&path).unwrap()).unwrap()["connections"],
            json!([changed, added])
        );
        assert!(sessions
            .transient
            .password(&incoming.connections[0].0)
            .is_none());
        assert!(sessions.transient.0.contains_key("local"));
        assert_eq!(fs::read(passwords).unwrap(), b"untouched");
    }

    #[test]
    fn backup_rejects_invalid_connections_before_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("connections.json");
        let mut r = row("same", "localhost");
        fs::write(&path, "[]").unwrap();
        for rows in [json!([r, r]), json!([row("id", "bad host")])] {
            let backup = serde_json::from_value(json!({"connections":rows})).unwrap();
            assert!(restore_at(&path, &backup, true).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "[]");
        }
        for key in ["secret", "password", "rememberPassword"] {
            r[key] = json!("forbidden");
            assert!(serde_json::from_value::<Backup>(json!({"connections":[r]})).is_err());
            r.as_object_mut().unwrap().remove(key);
        }
    }
}
