#[path = "backup.rs"]
pub(crate) mod backup;
use super::*;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
use tauri::Manager;

// 同一把锁串行处理连接配置、临时会话和独立的私有密码表。
static SESSIONS: LazyLock<Mutex<Sessions>> = LazyLock::new(|| Mutex::new(Sessions::default()));
const STORE_ERR: &str = "无法读写 MySQL 连接配置";
const PASSWORDS_ERR: &str = "无法读写本机 MySQL 私有密码文件";
const PASSWORDS_KEY: &str = "mysql-direct-passwords";
const MAX_CONFIG: u64 = 1024 * 1024;
const MAX_PASSWORD_BYTES: usize = 1024;

#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum TlsMode {
    #[default]
    VerifyIdentity,
    Required,
    Disabled,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Input {
    pub(super) id: Option<String>,
    name: String,
    pub(super) host: String,
    port: u16,
    username: String,
    databases: Option<Vec<String>>,
    database: Option<String>,
    enabled: bool,
    #[serde(default)]
    tls_mode: TlsMode,
    pub(super) password: Option<String>,
    // 旧调用未传此字段时保留原行为；桌面表单总是明确传入。
    remember_password: Option<bool>,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", try_from = "StoredProfile")]
pub(super) struct Profile {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    databases: Vec<String>,
    pub enabled: bool,
    pub tls_mode: TlsMode,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredProfile {
    id: String,
    name: String,
    host: String,
    port: u16,
    username: String,
    databases: Option<Vec<String>>,
    database: Option<String>,
    enabled: bool,
    #[serde(default)]
    tls_mode: TlsMode,
    // 只接受旧字段，不使用其内容，也不再序列化；不触碰原有系统凭据。
    #[serde(rename = "secret")]
    _legacy_secret: Option<serde::de::IgnoredAny>,
}

// 发现列表可以比实际保存的选中库列表更大。
pub(super) const MAX_DISCOVERED_DATABASES: usize = 5000;
const MAX_SELECTED_DATABASES: usize = 500;
pub(super) const MAX_DATABASE_NAME_BYTES: usize = 255;

pub(crate) fn valid_database_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= MAX_DATABASE_NAME_BYTES
        && !name.chars().any(char::is_control)
}

fn validate_databases(databases: &[String], allow_empty: bool) -> R<()> {
    if databases.is_empty() && !allow_empty {
        return Err("至少选择一个数据库".into());
    }
    let mut seen = HashSet::new();
    if databases.len() > MAX_SELECTED_DATABASES
        || databases
            .iter()
            .any(|name| !valid_database_name(name) || !seen.insert(name))
    {
        return Err("数据库名称为空、过长、重复、数量超限或包含无效字符".into());
    }
    Ok(())
}

impl TryFrom<StoredProfile> for Profile {
    type Error = String;

    fn try_from(stored: StoredProfile) -> R<Self> {
        // 旧字段只在读取时补齐；下一次正常写入时仅持久化新数组。
        let databases = stored
            .databases
            .unwrap_or_else(|| stored.database.into_iter().collect());
        validate_databases(&databases, false)?;
        Ok(Self {
            id: stored.id,
            name: stored.name,
            host: stored.host,
            port: stored.port,
            username: stored.username,
            databases,
            enabled: stored.enabled,
            tls_mode: stored.tls_mode,
        })
    }
}

impl Profile {
    fn with_databases(&self, mut fields: Value) -> Value {
        fields["databases"] = json!(self.databases);
        if let [only] = self.databases.as_slice() {
            fields["database"] = json!(only);
        }
        fields
    }

    pub(super) fn public(&self, password: Option<&str>, password_remembered: bool) -> Value {
        self.with_databases(json!({
            "id": self.id, "name": self.name, "host": self.host, "port": self.port,
            "username": self.username, "enabled": self.enabled, "tlsMode": self.tls_mode,
            "sessionReady": password.is_some(),
            "passwordRemembered": password_remembered,
            "hasPassword": password.is_some_and(|value| !value.is_empty())
        }))
    }

    fn endpoint(&self) -> (&str, u16, &str, TlsMode) {
        (&self.host, self.port, &self.username, self.tls_mode)
    }

    pub(super) fn tool_public(&self) -> Value {
        self.with_databases(json!({"id":self.id,"name":self.name}))
    }

    pub(super) fn target_database(&self, requested: Option<&str>) -> R<&str> {
        // 精确匹配仅用于选择默认库；SQL 自身的访问范围由 MySQL 账号权限决定。
        match requested {
            Some(name) => self
                .databases
                .iter()
                .map(String::as_str)
                .find(|stored| *stored == name)
                .ok_or_else(|| DATABASE_NOT_SELECTED.into()),
            None => match self.databases.as_slice() {
                [only] => Ok(only),
                _ => Err(DATABASE_REQUIRED.into()),
            },
        }
    }
}
fn validate_fields(name: &str, host: &str, port: u16, username: &str) -> R<()> {
    if port == 0
        || [name, host, username]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 255 || s.chars().any(char::is_control))
    {
        return Err("连接字段为空、过长或包含无效字符".into());
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b".-:_".contains(&b))
    {
        return Err("主机必须是域名或 IP 地址".into());
    }
    Ok(())
}
impl Input {
    pub(super) fn profile(&self, id: String, allow_empty_databases: bool) -> R<Profile> {
        validate_fields(&self.name, &self.host, self.port, &self.username)?;
        if self
            .password
            .as_ref()
            .is_some_and(|p| p.len() > MAX_PASSWORD_BYTES)
        {
            return Err("连接字段为空、过长或包含无效字符".into());
        }
        let databases = self.databases.clone().unwrap_or_else(|| {
            self.database
                .as_ref()
                .filter(|name| !name.is_empty())
                .cloned()
                .into_iter()
                .collect()
        });
        validate_databases(&databases, allow_empty_databases)?;
        Ok(Profile {
            id,
            name: self.name.clone(),
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            databases,
            enabled: self.enabled,
            tls_mode: self.tls_mode,
        })
    }
}
fn path(app: &tauri::AppHandle) -> R<PathBuf> {
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(|_| STORE_ERR)?
        .join("mysql-direct-v1.json"))
}
fn load_from(path: &Path) -> R<Vec<Profile>> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(_) => return Err(STORE_ERR.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| STORE_ERR)?;
    if bytes.len() as u64 > MAX_CONFIG {
        return Err(STORE_ERR.into());
    }
    serde_json::from_slice(&bytes).map_err(|_| STORE_ERR.into())
}
fn stage_profiles(path: &Path, profiles: &[Profile]) -> R<tempfile::NamedTempFile> {
    let dir = path.parent().ok_or(STORE_ERR)?;
    fs::create_dir_all(dir).map_err(|_| STORE_ERR)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| STORE_ERR)?;
    let bytes = serde_json::to_vec(profiles).map_err(|_| STORE_ERR)?;
    if bytes.len() as u64 > MAX_CONFIG {
        return Err(STORE_ERR.into());
    }
    tmp.write_all(&bytes)
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| STORE_ERR)?;
    Ok(tmp)
}
fn index(profiles: &[Profile], id: &str) -> R<usize> {
    profiles
        .iter()
        .position(|p| p.id == id)
        .ok_or_else(|| "连接不存在".into())
}
fn draft(
    profiles: &[Profile],
    input: &Input,
    allow_empty_databases: bool,
) -> R<(Profile, Option<usize>)> {
    let i = input
        .id
        .as_deref()
        .map(|id| index(profiles, id))
        .transpose()?;
    let profile = input.profile(
        input
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        allow_empty_databases,
    )?;
    Ok((profile, i))
}

#[derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BoundPassword {
    host: String,
    port: u16,
    username: String,
    tls_mode: TlsMode,
    password: String,
}

impl BoundPassword {
    fn new(p: &Profile, password: String) -> Self {
        Self {
            host: p.host.clone(),
            port: p.port,
            username: p.username.clone(),
            tls_mode: p.tls_mode,
            password,
        }
    }

    fn matches(&self, p: &Profile) -> bool {
        p.endpoint()
            == (
                self.host.as_str(),
                self.port,
                self.username.as_str(),
                self.tls_mode,
            )
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
struct Passwords(HashMap<String, BoundPassword>);

impl Passwords {
    fn password(&self, p: &Profile) -> Option<&str> {
        let saved = self.0.get(&p.id)?;
        saved.matches(p).then_some(saved.password.as_str())
    }
}

#[derive(Default)]
enum PasswordFile {
    #[default]
    Local,
    #[cfg(test)]
    Fixture(PathBuf),
}

impl PasswordFile {
    fn load(&self) -> R<Passwords> {
        let raw = match self {
            Self::Local => {
                crate::local_credentials::load(PASSWORDS_KEY).map_err(|_| PASSWORDS_ERR)?
            }
            #[cfg(test)]
            Self::Fixture(path) => match fs::read_to_string(path) {
                Ok(raw) => Some(raw),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return Err(PASSWORDS_ERR.into()),
            },
        };
        let Some(raw) = raw else {
            return Ok(Passwords::default());
        };
        let table: Passwords = serde_json::from_str(&raw).map_err(|_| PASSWORDS_ERR)?;
        if table
            .0
            .values()
            .any(|entry| entry.password.len() > MAX_PASSWORD_BYTES)
        {
            return Err(PASSWORDS_ERR.into());
        }
        Ok(table)
    }

    fn save(&self, passwords: &Passwords) -> R<()> {
        if passwords.0.is_empty() {
            match self {
                Self::Local => {
                    crate::local_credentials::clear(PASSWORDS_KEY).map_err(|_| PASSWORDS_ERR)?
                }
                #[cfg(test)]
                Self::Fixture(path) => fs::remove_file(path).map_err(|_| PASSWORDS_ERR)?,
            }
        } else {
            let raw = serde_json::to_string(passwords).map_err(|_| PASSWORDS_ERR)?;
            match self {
                Self::Local => crate::local_credentials::save(PASSWORDS_KEY, &raw)
                    .map_err(|_| PASSWORDS_ERR)?,
                #[cfg(test)]
                Self::Fixture(path) => fs::write(path, raw).map_err(|_| PASSWORDS_ERR)?,
            }
        }
        Ok(())
    }

    fn remove(&self, id: &str) -> R<()> {
        // 读取失败不是空表，否则改动一个连接可能覆盖所有其他密码。
        let mut passwords = self.load()?;
        if passwords.0.remove(id).is_some() {
            self.save(&passwords)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Sessions {
    transient: Passwords,
    file: PasswordFile,
}

impl Sessions {
    #[cfg(test)]
    fn with_fixture(root: &Path) -> Self {
        Self {
            transient: Passwords::default(),
            file: PasswordFile::Fixture(root.join("mysql-direct-passwords.json")),
        }
    }

    fn password<'a>(&'a self, remembered: &'a Passwords, p: &Profile) -> Option<&'a str> {
        self.transient
            .password(p)
            .or_else(|| remembered.password(p))
    }

    fn available<'a>(
        &'a self,
        remembered: &'a Passwords,
        profiles: &'a [Profile],
    ) -> impl Iterator<Item = &'a Profile> {
        profiles
            .iter()
            .filter(|p| p.enabled && self.password(remembered, p).is_some())
    }

    fn has_enabled_at(&self, path: &Path) -> R<bool> {
        let profiles = load_from(path)?;
        let remembered = self.file.load().unwrap_or_default();
        let enabled = self.available(&remembered, &profiles).next().is_some();
        Ok(enabled)
    }

    fn status(&self, profiles: &[Profile]) -> Value {
        let remembered = self.file.load().unwrap_or_default();
        let connections: Vec<_> = profiles
            .iter()
            .map(|p| {
                let password = self.password(&remembered, p);
                let password_remembered = remembered
                    .password(p)
                    .is_some_and(|stored| Some(stored) == password);
                p.public(password, password_remembered)
            })
            .collect();
        json!({"connections": connections})
    }

    fn tool_status(&self, profiles: &[Profile]) -> Value {
        let remembered = self.file.load().unwrap_or_default();
        let connections: Vec<_> = self
            .available(&remembered, profiles)
            .map(Profile::tool_public)
            .collect();
        json!({"connections": connections})
    }

    fn selected(
        &self,
        profiles: &[Profile],
        id: &str,
        requested: Option<&str>,
    ) -> R<(Profile, String, String)> {
        let p = enabled(profiles, id)?;
        let remembered = self.file.load().unwrap_or_default();
        let password = self.password(&remembered, p).ok_or(SESSION_REQUIRED)?;
        let database = p.target_database(requested)?.to_owned();
        Ok((p.clone(), password.to_owned(), database))
    }

    fn unchanged_endpoint(profiles: &[Profile], index: Option<usize>, draft: &Profile) -> bool {
        index.is_some_and(|i| profiles[i].endpoint() == draft.endpoint())
    }

    fn testing(&self, profiles: &[Profile], input: Input) -> R<(Profile, String)> {
        let (p, i) = draft(profiles, &input, true)?;
        let password = match input.password {
            Some(password) => password,
            None if input.remember_password != Some(false)
                && Self::unchanged_endpoint(profiles, i, &p) =>
            {
                let remembered = self.file.load().unwrap_or_default();
                self.password(&remembered, &p)
                    .ok_or(SESSION_REQUIRED)?
                    .to_owned()
            }
            None => return Err(SESSION_REQUIRED.into()),
        };
        Ok((p, password))
    }

    fn save_at(&mut self, path: &Path, input: Input) -> R<Value> {
        let mut profiles = load_from(path)?;
        let (p, i) = draft(&profiles, &input, false)?;
        if i.is_none() && profiles.len() >= 64 {
            return Err("最多保存 64 个连接".into());
        }
        let same_endpoint = Self::unchanged_endpoint(&profiles, i, &p);
        let row = i.unwrap_or(profiles.len());
        if i.is_some() {
            profiles[row] = p;
        } else {
            profiles.push(p);
        }
        let p = &profiles[row];
        let staged = stage_profiles(path, &profiles)?;

        match input.remember_password {
            Some(true) => {
                let mut remembered = self.file.load()?;
                let password = input
                    .password
                    .or_else(|| {
                        if same_endpoint {
                            self.password(&remembered, p).map(str::to_owned)
                        } else {
                            None
                        }
                    })
                    .ok_or(SESSION_REQUIRED)?;
                let entry = BoundPassword::new(p, password);
                if remembered.0.get(&p.id) != Some(&entry) {
                    remembered.0.insert(p.id.clone(), entry);
                    self.file.save(&remembered)?;
                }
                staged.persist(path).map_err(|_| STORE_ERR)?;
                self.transient.0.remove(&p.id);
            }
            Some(false) => {
                if i.is_some() {
                    self.file.remove(&p.id)?;
                }
                staged.persist(path).map_err(|_| STORE_ERR)?;
                self.transient.0.remove(&p.id);
            }
            None => {
                if i.is_some() && !same_endpoint {
                    // 不让旧的持久密码在端点改回后重新生效。
                    self.file.remove(&p.id)?;
                }
                staged.persist(path).map_err(|_| STORE_ERR)?;
                if let Some(password) = input.password {
                    self.transient
                        .0
                        .insert(p.id.clone(), BoundPassword::new(p, password));
                } else if !same_endpoint {
                    self.transient.0.remove(&p.id);
                }
            }
        }
        Ok(self.status(&profiles))
    }

    fn remove_at(&mut self, path: &Path, id: &str) -> R<Value> {
        let mut profiles = load_from(path)?;
        profiles.remove(index(&profiles, id)?);
        let staged = stage_profiles(path, &profiles)?;
        self.file.remove(id)?;
        staged.persist(path).map_err(|_| STORE_ERR)?;
        self.transient.0.remove(id);
        Ok(self.status(&profiles))
    }
}

pub(super) fn enabled<'a>(profiles: &'a [Profile], id: &str) -> R<&'a Profile> {
    let p = &profiles[index(profiles, id)?];
    if !p.enabled {
        return Err("连接未启用".into());
    }
    Ok(p)
}
pub(super) fn selected(
    app: &tauri::AppHandle,
    id: &str,
    requested: Option<&str>,
) -> R<(Profile, String, String)> {
    let sessions = SESSIONS.lock().map_err(|_| STORE_ERR)?;
    sessions.selected(&load_from(&path(app)?)?, id, requested)
}
pub(super) fn testing(app: &tauri::AppHandle, input: Input) -> R<(Profile, String)> {
    let sessions = SESSIONS.lock().map_err(|_| STORE_ERR)?;
    sessions.testing(&load_from(&path(app)?)?, input)
}
pub(super) fn list(app: &tauri::AppHandle) -> R<Value> {
    let sessions = SESSIONS.lock().map_err(|_| STORE_ERR)?;
    Ok(sessions.status(&load_from(&path(app)?)?))
}
pub(super) fn tool_list(app: &tauri::AppHandle) -> R<Value> {
    let sessions = SESSIONS.lock().map_err(|_| STORE_ERR)?;
    Ok(sessions.tool_status(&load_from(&path(app)?)?))
}
pub(super) fn has_enabled(app: &tauri::AppHandle) -> R<bool> {
    SESSIONS
        .lock()
        .map_err(|_| STORE_ERR)?
        .has_enabled_at(&path(app)?)
}
pub(super) fn save(app: &tauri::AppHandle, input: Input) -> R<Value> {
    SESSIONS
        .lock()
        .map_err(|_| STORE_ERR)?
        .save_at(&path(app)?, input)
}
pub(super) fn remove(app: &tauri::AppHandle, id: &str) -> R<Value> {
    SESSIONS
        .lock()
        .map_err(|_| STORE_ERR)?
        .remove_at(&path(app)?, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft_json(overrides: Value) -> Value {
        let mut fields = json!({
            "name":"local", "host":"localhost", "port":3306, "username":"user",
            "databases":["app"], "enabled":true
        });
        fields
            .as_object_mut()
            .unwrap()
            .extend(overrides.as_object().unwrap().clone());
        fields
    }

    fn input(overrides: Value) -> Input {
        serde_json::from_value(draft_json(overrides)).unwrap()
    }

    #[test]
    fn enabled_summary_distinguishes_unconfigured_disabled_enabled_and_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let mut sessions = Sessions::with_fixture(dir.path());
        let path = dir.path().join("mysql-direct-v1.json");
        assert_eq!(sessions.has_enabled_at(&path), Ok(false));
        fs::write(&path, b"[]").unwrap();
        assert_eq!(sessions.has_enabled_at(&path), Ok(false));

        let disabled = json!({
            "id":"disabled","name":"local","host":"localhost","port":3306,"username":"user",
            "database":"app","enabled":false,"secret":"unused-reference"
        });
        fs::write(&path, json!([disabled]).to_string()).unwrap();
        assert_eq!(sessions.has_enabled_at(&path), Ok(false));

        let mut enabled = disabled.clone();
        enabled["id"] = json!("enabled");
        enabled["enabled"] = json!(true);
        fs::write(&path, json!([disabled, enabled]).to_string()).unwrap();
        assert_eq!(sessions.has_enabled_at(&path), Ok(false));
        let profiles = load_from(&path).unwrap();
        assert_eq!(sessions.tool_status(&profiles), json!({"connections": []}));
        assert_eq!(
            sessions.status(&profiles)["connections"][1]["enabled"],
            true
        );
        assert_eq!(
            sessions.status(&profiles)["connections"][1]["sessionReady"],
            false
        );
        assert_eq!(
            sessions.status(&profiles)["connections"][1]["hasPassword"],
            false
        );
        assert_eq!(
            sessions
                .selected(&profiles, "enabled", None)
                .err()
                .as_deref(),
            Some(SESSION_REQUIRED)
        );
        assert_eq!(
            sessions
                .selected(&profiles, "disabled", None)
                .err()
                .as_deref(),
            Some("连接未启用")
        );

        sessions
            .save_at(
                &path,
                input(json!({"id":"disabled","enabled":false,"password":"disabled-password"})),
            )
            .unwrap();
        assert_eq!(sessions.has_enabled_at(&path), Ok(false));
        let ready = sessions
            .save_at(&path, input(json!({"id":"enabled","password":""})))
            .unwrap();
        assert_eq!(ready["connections"][1]["sessionReady"], true);
        assert_eq!(ready["connections"][1]["hasPassword"], false);
        let profiles = load_from(&path).unwrap();
        assert_eq!(sessions.has_enabled_at(&path), Ok(true));
        assert_eq!(sessions.selected(&profiles, "enabled", None).unwrap().1, "");
        assert_eq!(
            sessions.tool_status(&profiles),
            json!({"connections": [profiles[1].tool_public()]})
        );
        let restarted = Sessions::with_fixture(dir.path());
        assert_eq!(restarted.has_enabled_at(&path), Ok(false));
        assert_eq!(
            restarted.status(&profiles)["connections"][1]["enabled"],
            true
        );
        assert_eq!(
            restarted
                .selected(&profiles, "enabled", None)
                .err()
                .as_deref(),
            Some(SESSION_REQUIRED)
        );
        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains("secret") && !on_disk.contains("disabled-password"));

        fs::write(&path, b"[").unwrap();
        assert!(sessions.has_enabled_at(&path).is_err());
        assert!(sessions.has_enabled_at(dir.path()).is_err());
    }

    #[test]
    fn library_selection_changes_keep_the_existing_id_and_endpoint() {
        let old: Profile = serde_json::from_value(json!({
            "id":"saved","name":"local","host":"localhost","port":3306,"username":"user",
            "database":"old","enabled":true,"secret":"existing-reference"
        }))
        .unwrap();
        let profiles = [old.clone()];
        let mut input = json!({
            "id":"saved","name":"renamed","host":"localhost","port":3306,"username":"user",
            "enabled":true
        });
        // 未选择数据库、旧 UI 的空库字段以及显式空数组都允许发现，但不能保存。
        for unselected in [json!({}), json!({"database":""}), json!({"databases":[]})] {
            let mut draft_input = input.clone();
            draft_input
                .as_object_mut()
                .unwrap()
                .extend(unselected.as_object().unwrap().clone());
            let draft_input: Input = serde_json::from_value(draft_input).unwrap();
            let (for_discovery, index) = draft(&profiles, &draft_input, true).unwrap();
            assert_eq!(index, Some(0));
            assert!(for_discovery.endpoint() == old.endpoint());
            assert_eq!(for_discovery.databases, Vec::<String>::new());
            assert!(draft(&profiles, &draft_input, false).is_err());
        }

        input["databases"] = json!(["App", "audit"]);
        let input: Input = serde_json::from_value(input).unwrap();
        let (saved, index) = draft(&profiles, &input, false).unwrap();
        assert_eq!(index, Some(0));
        assert_eq!(saved.id, old.id);
        assert!(saved.endpoint() == old.endpoint());
        assert_eq!(
            saved.public(None, false)["databases"],
            json!(["App", "audit"])
        );
        assert_eq!(saved.target_database(None), Err(DATABASE_REQUIRED.into()));
        assert_eq!(
            saved.target_database(Some("app")),
            Err(DATABASE_NOT_SELECTED.into())
        );
        assert_eq!(
            saved.target_database(Some("App ")),
            Err(DATABASE_NOT_SELECTED.into())
        );
        assert_eq!(saved.target_database(Some("App")), Ok("App"));
        assert_eq!(saved.target_database(Some("audit")), Ok("audit"));
        assert_eq!(old.target_database(None), Ok("old"));
        assert_eq!(
            old.tool_public(),
            json!({"id":"saved","name":"local","databases":["old"],"database":"old"})
        );
        assert_eq!(
            saved.tool_public(),
            json!({"id":"saved","name":"renamed","databases":["App","audit"]})
        );
    }

    #[test]
    fn saves_and_tests_never_send_a_previous_password_to_a_changed_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mysql-direct-v1.json");
        let mut sessions = Sessions::with_fixture(dir.path());
        let saved = sessions
            .save_at(&path, input(json!({"password":"session-sentinel"})))
            .unwrap();
        let id = saved["connections"][0]["id"].as_str().unwrap();
        assert_eq!(saved["connections"][0]["sessionReady"], true);
        assert_eq!(saved["connections"][0]["hasPassword"], true);
        assert!(!saved.to_string().contains("session-sentinel"));
        assert!(!fs::read_to_string(&path)
            .unwrap()
            .contains("session-sentinel"));

        let changed_selection = sessions
            .save_at(
                &path,
                input(json!({"id":id,"name":"renamed","databases":["App","audit"]})),
            )
            .unwrap();
        assert_eq!(changed_selection["connections"][0]["sessionReady"], true);
        assert_eq!(
            sessions
                .selected(&load_from(&path).unwrap(), id, Some("audit"))
                .unwrap()
                .1,
            "session-sentinel"
        );

        for (field, changed) in [
            ("host", json!("other.local")),
            ("port", json!(3307)),
            ("username", json!("other")),
            ("tlsMode", json!("disabled")),
        ] {
            let mut draft = json!({"id":id});
            draft[field] = changed;
            let profiles = load_from(&path).unwrap();
            assert_eq!(
                sessions
                    .testing(&profiles, input(draft.clone()))
                    .err()
                    .as_deref(),
                Some(SESSION_REQUIRED)
            );
            let mut explicit = draft.clone();
            explicit["password"] = json!("test-only");
            assert_eq!(
                sessions.testing(&profiles, input(explicit)).unwrap().1,
                "test-only"
            );
            assert_eq!(
                sessions
                    .testing(&profiles, input(json!({"id":id})))
                    .unwrap()
                    .1,
                "session-sentinel"
            );
            let changed = sessions.save_at(&path, input(draft)).unwrap();
            assert_eq!(changed["connections"][0]["sessionReady"], false);
            assert_eq!(changed["connections"][0]["enabled"], true);
            let reverted = sessions.save_at(&path, input(json!({"id":id}))).unwrap();
            assert_eq!(reverted["connections"][0]["sessionReady"], false);
            sessions
                .save_at(&path, input(json!({"id":id,"password":"session-sentinel"})))
                .unwrap();
        }
    }

    #[test]
    fn testing_does_not_activate_a_session_and_removal_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mysql-direct-v1.json");
        let mut sessions = Sessions::with_fixture(dir.path());
        assert_eq!(
            sessions.testing(&[], input(json!({}))).err().as_deref(),
            Some(SESSION_REQUIRED)
        );
        assert_eq!(
            sessions
                .testing(&[], input(json!({"password":""})))
                .unwrap()
                .1,
            ""
        );
        assert!(!path.exists());

        let saved = sessions.save_at(&path, input(json!({}))).unwrap();
        let id = saved["connections"][0]["id"].as_str().unwrap();
        let profiles = load_from(&path).unwrap();
        assert_eq!(
            sessions
                .testing(&profiles, input(json!({"id":id,"password":"test-only"})))
                .unwrap()
                .1,
            "test-only"
        );
        assert_eq!(
            sessions
                .testing(&profiles, input(json!({"id":id})))
                .err()
                .as_deref(),
            Some(SESSION_REQUIRED)
        );
        assert_eq!(sessions.has_enabled_at(&path), Ok(false));
        sessions
            .save_at(&path, input(json!({"id":id,"password":""})))
            .unwrap();
        assert_eq!(
            sessions
                .testing(&profiles, input(json!({"id":id})))
                .unwrap()
                .1,
            ""
        );
        assert_eq!(
            sessions.remove_at(&path, id).unwrap(),
            json!({"connections": []})
        );
        assert_eq!(sessions.transient.password(&profiles[0]), None);
    }

    #[test]
    fn explicit_opt_out_tests_a_draft_but_saves_only_config_and_clears_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mysql-direct-v1.json");
        let mut sessions = Sessions::with_fixture(dir.path());
        let saved = sessions
            .save_at(
                &path,
                input(json!({"password":"draft-secret","rememberPassword":false})),
            )
            .unwrap();
        let id = saved["connections"][0]["id"].as_str().unwrap();
        assert_eq!(saved["connections"][0]["sessionReady"], false);
        let profiles = load_from(&path).unwrap();
        assert_eq!(
            sessions
                .testing(
                    &profiles,
                    input(json!({"id":id,"password":"draft-secret","rememberPassword":false}))
                )
                .unwrap()
                .1,
            "draft-secret"
        );
        assert_eq!(sessions.has_enabled_at(&path), Ok(false));

        let ready = sessions
            .save_at(
                &path,
                input(json!({"id":id,"password":"","rememberPassword":true})),
            )
            .unwrap();
        assert_eq!(ready["connections"][0]["sessionReady"], true);
        assert_eq!(ready["connections"][0]["hasPassword"], false);
        assert_eq!(ready["connections"][0]["passwordRemembered"], true);
        let ready = sessions
            .save_at(&path, input(json!({"id":id,"rememberPassword":true})))
            .unwrap();
        assert_eq!(ready["connections"][0]["sessionReady"], true);
        let ready = sessions
            .save_at(
                &path,
                input(json!({"password":"other-secret","rememberPassword":true})),
            )
            .unwrap();
        let other = ready["connections"][1]["id"].as_str().unwrap();
        let profiles = load_from(&path).unwrap();
        assert_eq!(
            sessions
                .testing(&profiles, input(json!({"id":id,"rememberPassword":false})))
                .err()
                .as_deref(),
            Some(SESSION_REQUIRED)
        );
        assert_eq!(sessions.selected(&profiles, id, None).unwrap().1, "");

        let cleared = sessions
            .save_at(&path, input(json!({"id":id,"rememberPassword":false})))
            .unwrap();
        assert_eq!(cleared["connections"][0]["sessionReady"], false);
        assert_eq!(
            sessions.selected(&profiles, id, None).err().as_deref(),
            Some(SESSION_REQUIRED)
        );
        assert_eq!(
            sessions.selected(&profiles, other, None).unwrap().1,
            "other-secret"
        );
        let mut restarted = Sessions::with_fixture(dir.path());
        assert_eq!(restarted.has_enabled_at(&path), Ok(true));
        assert_eq!(
            restarted.tool_status(&profiles)["connections"],
            json!([profiles[1].tool_public()])
        );
        assert_eq!(
            restarted.selected(&profiles, other, None).unwrap().1,
            "other-secret"
        );
        assert_eq!(
            restarted.status(&profiles)["connections"][0]["passwordRemembered"],
            false
        );
        assert_eq!(
            restarted.status(&profiles)["connections"][1]["passwordRemembered"],
            true
        );
        assert_eq!(
            restarted.remove_at(&path, other).unwrap()["connections"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(!dir.path().join("mysql-direct-passwords.json").exists());
        let on_disk = fs::read_to_string(&path).unwrap();
        for forbidden in [
            "draft-secret",
            "other-secret",
            "password",
            "rememberPassword",
        ] {
            assert!(!on_disk.contains(forbidden));
        }
    }

    #[test]
    fn persisted_password_requires_opt_in_and_exact_connection_binding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mysql-direct-v1.json");
        let password_file = dir.path().join("mysql-direct-passwords.json");
        let mut sessions = Sessions::with_fixture(dir.path());
        let saved = sessions
            .save_at(&path, input(json!({"password":"session-only"})))
            .unwrap();
        let id = saved["connections"][0]["id"].as_str().unwrap();
        assert_eq!(saved["connections"][0]["passwordRemembered"], false);
        assert!(!password_file.exists());

        let saved = sessions
            .save_at(&path, input(json!({"id":id,"rememberPassword":true})))
            .unwrap();
        assert_eq!(saved["connections"][0]["passwordRemembered"], true);
        let mut restarted = Sessions::with_fixture(dir.path());
        let profiles = load_from(&path).unwrap();
        assert_eq!(
            restarted
                .testing(&profiles, input(json!({"id":id})))
                .unwrap()
                .1,
            "session-only"
        );
        assert!(!saved.to_string().contains("session-only"));
        assert!(!restarted
            .tool_status(&profiles)
            .to_string()
            .contains("session-only"));
        let raw = fs::read_to_string(&password_file).unwrap();
        for (field, changed) in [
            ("id", json!("different-id")),
            ("host", json!("different.local")),
            ("port", json!(3307)),
            ("username", json!("different-user")),
            ("tlsMode", json!("required")),
        ] {
            let mut mismatched = serde_json::to_value(&profiles[0]).unwrap();
            mismatched[field] = changed;
            let mismatched = [serde_json::from_value(mismatched).unwrap()];
            assert_eq!(restarted.tool_status(&mismatched)["connections"], json!([]));
            assert_eq!(
                restarted.status(&mismatched)["connections"][0]["passwordRemembered"],
                false
            );
        }
        let disabled = restarted
            .save_at(
                &path,
                input(json!({"id":id,"enabled":false,"name":"renamed","databases":["audit"]})),
            )
            .unwrap();
        assert_eq!(disabled["connections"][0]["passwordRemembered"], true);
        assert_eq!(restarted.has_enabled_at(&path), Ok(false));
        assert_eq!(fs::read_to_string(&password_file).unwrap(), raw);

        restarted
            .save_at(&path, input(json!({"id":id,"tlsMode":"required"})))
            .unwrap();
        assert!(!password_file.exists());
        let restored = restarted.save_at(&path, input(json!({"id":id}))).unwrap();
        assert_eq!(restored["connections"][0]["sessionReady"], false);
    }

    #[test]
    fn unreadable_password_table_does_not_claim_persistence_or_replace_other_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mysql-direct-v1.json");
        let password_file = dir.path().join("mysql-direct-passwords.json");
        let mut sessions = Sessions::with_fixture(dir.path());
        let saved = sessions
            .save_at(
                &path,
                input(json!({"password":"stored","rememberPassword":true})),
            )
            .unwrap();
        let id = saved["connections"][0]["id"].as_str().unwrap();
        let raw = fs::read_to_string(&password_file).unwrap();
        fs::write(&password_file, "{").unwrap();
        let saved = sessions
            .save_at(&path, input(json!({"password":"session-only"})))
            .unwrap();
        let legacy = saved["connections"][1]["id"].as_str().unwrap();
        assert_eq!(saved["connections"][0]["sessionReady"], false);
        assert_eq!(saved["connections"][0]["passwordRemembered"], false);
        assert_eq!(saved["connections"][1]["sessionReady"], true);
        let profiles = load_from(&path).unwrap();
        assert_eq!(
            sessions
                .testing(
                    &profiles,
                    input(json!({"id":id,"password":"test-only","rememberPassword":true}))
                )
                .unwrap()
                .1,
            "test-only"
        );
        assert_eq!(
            sessions.save_at(&path, input(json!({"id":legacy,"rememberPassword":true}))),
            Err(PASSWORDS_ERR.into())
        );
        assert_eq!(
            sessions.save_at(&path, input(json!({"id":id,"rememberPassword":false}))),
            Err(PASSWORDS_ERR.into())
        );
        assert_eq!(sessions.remove_at(&path, id), Err(PASSWORDS_ERR.into()));
        assert_eq!(fs::read_to_string(&password_file).unwrap(), "{");
        fs::write(&password_file, raw).unwrap();
        assert_eq!(sessions.selected(&profiles, id, None).unwrap().1, "stored");
        assert_eq!(
            sessions.selected(&profiles, legacy, None).unwrap().1,
            "session-only"
        );
    }

    #[test]
    fn saving_still_limits_selected_databases_to_five_hundred() {
        let inputs = |count| {
            input(json!({"databases":(0..count).map(|i| format!("db{i}")).collect::<Vec<_>>() }))
        };
        assert!(inputs(500).profile("id".into(), false).is_ok());
        assert!(inputs(501).profile("id".into(), false).is_err());
    }
}
