//! 项目 SCM 与日志 SCM 独立迁移；导入的地址和账号仅用于预填登录表单。
use super::*;

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Backup {
    #[serde(deserialize_with = "Option::deserialize")]
    project: Option<Profile>,
    #[serde(deserialize_with = "Option::deserialize")]
    log: Option<Profile>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Profile {
    pub(super) base_url: String,
    pub(super) username: String,
}

impl Profile {
    fn validate(&self) -> Result<()> {
        validate_base(&self.base_url)?;
        if self.username.trim().is_empty() || self.username.chars().any(char::is_control) {
            return Err("SCM 备份账号无效".into());
        }
        Ok(())
    }
}

pub(crate) fn validate(backup: &Backup) -> Result<()> {
    for profile in [&backup.project, &backup.log].into_iter().flatten() {
        profile.validate()?;
    }
    Ok(())
}

pub(super) async fn read_profile(runtime: &Runtime) -> Result<Option<Profile>> {
    credential_load(runtime.profile.clone())
        .await?
        .map(|value| {
            let profile: Profile =
                serde_json::from_str(&value).map_err(|_| "SCM 登录提示格式错误")?;
            profile.validate()?;
            Ok(profile)
        })
        .transpose()
}

async fn export_one(runtime: &Runtime) -> Result<Option<Profile>> {
    let state = runtime.state.lock().await;
    if let Some(session) = &state.session {
        return Ok(Some(Profile {
            base_url: session.base.to_string(),
            username: session.username.clone(),
        }));
    }
    // 只投影旧记录中的地址与账号；不构造 CookieJar，也不触发自动登录。
    #[derive(Deserialize)]
    struct Identity {
        base_url: String,
        username: String,
    }
    for store in [&runtime.password_credentials, &runtime.credentials] {
        if let Some(value) = credential_load(store.clone()).await? {
            let saved: Identity = serde_json::from_str(&value).map_err(|_| CREDENTIAL_WARNING)?;
            return Ok(Some(Profile {
                base_url: saved.base_url,
                username: saved.username,
            }));
        }
    }
    read_profile(runtime).await
}

pub(crate) async fn export(app: &AppHandle) -> Result<Backup> {
    let backup = Backup {
        project: export_one(&app.state::<Runtime>()).await?,
        log: export_one(&app.state::<LogRuntime>().0).await?,
    };
    validate(&backup)?;
    Ok(backup)
}

async fn restore_one(runtime: &Runtime, profile: Option<&Profile>, replace: bool) -> Result<()> {
    let state = runtime.state.lock().await;
    // 即使覆盖模式，也不变更目标设备上的会话、密码或旧 Cookie。
    if state.session.is_some()
        || state.password.is_some()
        || credential_load(runtime.password_credentials.clone())
            .await?
            .is_some()
        || credential_load(runtime.credentials.clone())
            .await?
            .is_some()
    {
        return Ok(());
    }
    if !replace && read_profile(runtime).await?.is_some() {
        return Ok(());
    }
    let ok = match profile {
        Some(profile) => {
            credential_save(
                runtime.profile.clone(),
                serde_json::to_string(profile).map_err(|_| "无法序列化 SCM 登录提示")?,
            )
            .await
        }
        None if replace => credential_clear(runtime.profile.clone()).await,
        None => true,
    };
    ok.then_some(())
        .ok_or_else(|| "无法更新 SCM 登录提示".into())
}

pub(crate) async fn restore(app: &AppHandle, backup: &Backup, replace: bool) -> Result<()> {
    validate(backup)?;
    restore_one(&app.state::<Runtime>(), backup.project.as_ref(), replace).await?;
    restore_one(&app.state::<LogRuntime>().0, backup.log.as_ref(), replace).await
}

#[cfg(test)]
mod tests {
    use super::super::tests::FakeCredentialStore;
    use super::*;

    fn isolated(page: LoginPage) -> Runtime {
        Runtime {
            page,
            state: Default::default(),
            credentials: Arc::new(FakeCredentialStore::default()),
            password_credentials: Arc::new(FakeCredentialStore::default()),
            profile: Arc::new(FakeCredentialStore::default()),
        }
    }

    #[test]
    fn backup_scm_isolates_accounts_and_never_restores_secrets() {
        tauri::async_runtime::block_on(async {
            assert!(serde_json::from_value::<Backup>(serde_json::json!({"project":null})).is_err());
            assert!(serde_json::from_value::<Backup>(
                serde_json::json!({"project":null,"log":null})
            )
            .is_ok());
            let projects = isolated(LoginPage::Projects);
            let logs = isolated(LoginPage::Prodlog);
            let secret = r#"{"base_url":"https://project.invalid","username":"developer","password":"private-password"}"#;
            projects.password_credentials.save(secret).unwrap();
            logs.credentials.save(r#"{"base_url":"https://logs.invalid","username":"operator","cookie":"private-cookie"}"#).unwrap();
            let backup = Backup {
                project: export_one(&projects).await.unwrap(),
                log: export_one(&logs).await.unwrap(),
            };
            validate(&backup).unwrap();
            let payload = serde_json::to_value(&backup).unwrap();
            assert_eq!(
                payload,
                serde_json::json!({"project":{"baseUrl":"https://project.invalid","username":"developer"}, "log":{"baseUrl":"https://logs.invalid","username":"operator"}})
            );
            restore_one(&projects, backup.log.as_ref(), true)
                .await
                .unwrap();
            assert_eq!(
                projects.password_credentials.load().unwrap().as_deref(),
                Some(secret)
            );
            assert!(read_profile(&projects).await.unwrap().is_none());
            let fresh = isolated(LoginPage::Prodlog);
            restore_one(&fresh, backup.log.as_ref(), false)
                .await
                .unwrap();
            restore_one(&fresh, backup.project.as_ref(), false)
                .await
                .unwrap();
            let status = fresh.status().await.unwrap();
            assert!(!status.connected && !status.password_remembered && !status.remembered);
            assert_eq!(status.username.as_deref(), Some("operator"));
            assert!(
                fresh.credentials.load().unwrap().is_none()
                    && fresh.password_credentials.load().unwrap().is_none()
            );
            assert!(serde_json::from_value::<Backup>(serde_json::json!({"project":null,"log":{"baseUrl":"https://logs.invalid","username":"operator","cookie":"private"}})).is_err());
        });
    }
}
