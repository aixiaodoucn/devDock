//! 只保存登录提示和候选连接，不保存凭据，也不把候选视为已授权。
use super::*;
use tauri::{AppHandle, Manager};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Backup {
    #[serde(deserialize_with = "Option::deserialize")]
    profile: Option<Profile>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Profile {
    pub(super) base_url: String,
    pub(super) username: String,
    allowed: Vec<Candidate>,
    #[serde(deserialize_with = "Option::deserialize")]
    default_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    id: String,
    name: String,
    driver: String,
}

impl Profile {
    fn new(
        base_url: String,
        username: String,
        connections: Vec<Connection>,
        default_id: Option<String>,
    ) -> Self {
        let allowed: Vec<_> = connections
            .into_iter()
            .filter(|c| driver_quote(&c.driver).is_some())
            .map(|Connection { id, name, driver }| Candidate { id, name, driver })
            .collect();
        let default_id = default_id.filter(|id| allowed.iter().any(|c| c.id == *id));
        Self {
            base_url,
            username,
            allowed,
            default_id,
        }
    }

    fn validate(&self) -> Result<()> {
        root_url(&self.base_url)?;
        let mut ids = HashSet::new();
        if self.username.trim().is_empty()
            || self.username.chars().any(char::is_control)
            || self.allowed.iter().any(|c| {
                c.id.trim().is_empty()
                    || c.name.trim().is_empty()
                    || driver_quote(&c.driver).is_none()
                    || !ids.insert(&c.id)
            })
            || self.default_id.as_ref().is_some_and(|id| !ids.contains(id))
        {
            return Err("SQLPad 备份账号或候选连接无效".into());
        }
        Ok(())
    }

    pub(super) fn stage(self, session: &mut Session, email: &str) -> Result<()> {
        // 禁止跨站、跨账号复用；真正授权由登录后的远端连接列表逐项复核。
        if root_url(&self.base_url)? == session.root && self.username == email {
            session.pending_connections = self
                .allowed
                .into_iter()
                .map(|Candidate { id, name, driver }| Connection { id, name, driver })
                .collect();
            session.pending_default = self.default_id;
        }
        Ok(())
    }
}

pub(crate) fn validate(backup: &Backup) -> Result<()> {
    backup.profile.as_ref().map_or(Ok(()), Profile::validate)
}

pub(super) async fn read_profile(runtime: &Runtime) -> Result<Option<Profile>> {
    runtime
        .credentials
        .load(Entry::Profile)
        .await?
        .map(|value| {
            let profile: Profile =
                serde_json::from_str(&value).map_err(|_| "SQLPad 登录提示格式错误")?;
            profile.validate()?;
            Ok(profile)
        })
        .transpose()
}

async fn export_profile(runtime: &Runtime) -> Result<Option<Profile>> {
    let slot = runtime.session.lock().await;
    if let Some(session) = slot.as_ref() {
        return Ok(session.status.username.clone().map(|user| {
            Profile::new(
                session.root.to_string(),
                user,
                session.granted_connections(),
                session.status.selected_id.clone(),
            )
        }));
    }
    // 直接投影旧文件：不反序列化密码、Cookie，也不访问远端服务。
    #[derive(Deserialize)]
    struct Local {
        root: String,
        #[serde(alias = "email")]
        username: Option<String>,
        allowed: Option<Vec<Connection>>,
        default_id: Option<String>,
        connection: Option<Connection>,
    }
    for entry in [Entry::Password, Entry::LegacyCookie] {
        if let Some(value) = runtime.credentials.load(entry).await? {
            let saved: Local =
                serde_json::from_str(&value).map_err(|_| credentials::LOAD_WARNING)?;
            let (allowed, default) = match (saved.allowed, saved.connection) {
                (Some(allowed), _) => (allowed, saved.default_id),
                (None, Some(c)) => (vec![c.clone()], Some(c.id)),
                _ => (vec![], None),
            };
            return Ok(saved
                .username
                .map(|user| Profile::new(saved.root, user, allowed, default)));
        }
    }
    read_profile(runtime).await
}

pub(crate) async fn export(app: &AppHandle) -> Result<Backup> {
    let backup = Backup {
        profile: export_profile(&app.state::<Runtime>()).await?,
    };
    validate(&backup)?;
    Ok(backup)
}

async fn restore_profile(runtime: &Runtime, backup: &Backup, replace: bool) -> Result<()> {
    validate(backup)?;
    let slot = runtime.session.lock().await;
    // 不覆盖本机登录；包含密码或 Cookie 的文件只检查存在性。
    if slot.is_some()
        || runtime.credentials.load(Entry::Password).await?.is_some()
        || runtime
            .credentials
            .load(Entry::LegacyCookie)
            .await?
            .is_some()
        || (!replace && read_profile(runtime).await?.is_some())
    {
        return Ok(());
    }
    match &backup.profile {
        Some(profile) => {
            runtime
                .credentials
                .save(
                    Entry::Profile,
                    serde_json::to_string(profile).map_err(|_| "无法序列化 SQLPad 登录提示")?,
                )
                .await
        }
        None if replace => runtime.credentials.clear(Entry::Profile).await,
        None => Ok(()),
    }
}

pub(crate) async fn restore(app: &AppHandle, backup: &Backup, replace: bool) -> Result<()> {
    restore_profile(&app.state::<Runtime>(), backup, replace).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn backup() -> Backup {
        serde_json::from_value(json!({"profile":{"baseUrl":"https://sql.invalid", "username":"user", "allowed":[{"id":"1","name":"Original","driver":"mysql"}],"defaultId":"1"}})).unwrap()
    }

    fn connection(name: &str, driver: &str) -> Connection {
        Connection {
            id: "1".into(),
            name: name.into(),
            driver: driver.into(),
        }
    }

    #[test]
    fn backup_sqlpad_only_grants_after_account_and_remote_metadata_match() {
        for (root, email, name, driver, expected) in [
            ("https://sql.invalid", "user", "Original", "mysql", true),
            ("https://other.invalid", "user", "Original", "mysql", false),
            ("https://sql.invalid", "other", "Original", "mysql", false),
            ("https://sql.invalid", "user", "Changed", "mysql", false),
            ("https://sql.invalid", "user", "Original", "postgres", false),
        ] {
            let mut session = Session::new(root_url(root).unwrap(), Default::default()).unwrap();
            backup()
                .profile
                .unwrap()
                .stage(&mut session, email)
                .unwrap();
            assert!(session.status.allowed_ids.is_empty());
            session
                .update_connections(vec![connection(name, driver)])
                .unwrap();
            assert_eq!(!session.status.allowed_ids.is_empty(), expected);
            assert_eq!(session.status.selected_id.is_some(), expected);
        }
    }

    #[test]
    fn backup_sqlpad_cold_exports_only_allowlisted_fields_and_preserves_local_login() {
        tauri::async_runtime::block_on(async {
            assert!(serde_json::from_value::<Backup>(json!({})).is_err());
            assert!(serde_json::from_value::<Backup>(json!({"profile":null})).is_ok());
            let runtime = Runtime::default();
            let local = json!({"root":"https://sql.invalid", "email":"user", "password":"private-password", "allowed":[{"id":"1","name":"Original","driver":"mysql"}], "default_id":"1"}).to_string();
            runtime.credentials.fixture.write().unwrap().password = Some(local.clone());
            let actual = Backup {
                profile: export_profile(&runtime).await.unwrap(),
            };
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(backup()).unwrap()
            );
            restore_profile(&runtime, &backup(), true).await.unwrap();
            assert!(read_profile(&runtime).await.unwrap().is_none());
            assert_eq!(
                runtime.credentials.load(Entry::Password).await.unwrap(),
                Some(local)
            );

            let fresh = Runtime::default();
            restore_profile(&fresh, &backup(), true).await.unwrap();
            let status = fresh.status().await.unwrap();
            assert!(
                !status.connected && status.allowed_ids.is_empty() && status.selected_id.is_none()
            );
            assert_eq!(status.username.as_deref(), Some("user"));
            assert!(fresh
                .credentials
                .load(Entry::Password)
                .await
                .unwrap()
                .is_none());
            assert!(fresh
                .credentials
                .load(Entry::LegacyCookie)
                .await
                .unwrap()
                .is_none());
            let mut payload = serde_json::to_value(backup()).unwrap();
            payload["profile"]["allowed"][0]["cookie"] = json!("untrusted");
            assert!(serde_json::from_value::<Backup>(payload).is_err());
            let mut invalid = backup();
            invalid.profile.as_mut().unwrap().default_id = Some("unknown".into());
            assert!(restore_profile(&fresh, &invalid, true).await.is_err());
        });
    }
}
