//! 独立保存显式记住的登录信息；旧会话文件仅兼容读取普通 Cookie。
use super::*;
use cookie_store::{Cookie, CookieStore};
use reqwest::cookie::CookieStore as HttpCookies;
use std::sync::RwLock;

pub(super) const LOAD_WARNING: &str = "无法读取本机已记住的 SQLPad 登录";
pub(super) const SAVE_WARNING: &str = "无法保存 SQLPad 登录，记住密码仅在本次运行有效";
#[cfg(not(test))]
pub(super) const CLEAR_WARNING: &str = "无法删除本机已记住的 SQLPad 登录";
pub(super) const RESTORE_WARNING: &str = "无法自动恢复 SQLPad 登录，请重新登录";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PasswordSnapshot {
    pub(super) root: String,
    pub(super) email: String,
    pub(super) password: String,
    pub(super) allowed: Vec<Connection>,
    pub(super) default_id: Option<String>,
}

impl PasswordSnapshot {
    pub(super) fn decode(value: &str) -> Result<(Self, Url)> {
        let saved: Self = serde_json::from_str(value).map_err(|_| LOAD_WARNING)?;
        let root = root_url(&saved.root).map_err(|_| LOAD_WARNING)?;
        Session::validate_connections(&saved.allowed).map_err(|_| LOAD_WARNING)?;
        if saved.email.trim().is_empty() || saved.password.is_empty() {
            return Err(LOAD_WARNING.into());
        }
        Ok((saved, root))
    }
}

#[derive(Default)]
pub(super) struct Jar(RwLock<CookieStore>);
impl HttpCookies for Jar {
    fn set_cookies(&self, headers: &mut dyn Iterator<Item = &header::HeaderValue>, url: &Url) {
        if let Ok(mut store) = self.0.write() {
            for value in headers.filter_map(|h| h.to_str().ok()) {
                let _ = store.parse(value, url);
            }
        }
    }
    fn cookies(&self, url: &Url) -> Option<header::HeaderValue> {
        let store = self.0.read().ok()?;
        let value = store
            .get_request_values(url)
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        (!value.is_empty())
            .then(|| header::HeaderValue::from_str(&value).ok())
            .flatten()
    }
}

#[derive(Deserialize)]
struct Saved {
    root: String,
    cookies: Vec<Cookie<'static>>,
    username: Option<String>,
    connection: Option<Connection>, // 旧版本单库格式
    allowed: Option<Vec<Connection>>,
    default_id: Option<String>,
}
impl Jar {
    pub(super) fn restore(value: &str) -> Result<Session> {
        let saved: Saved = serde_json::from_str(value).map_err(|_| INVALID_RESPONSE)?;
        let root = root_url(&saved.root)?;
        // 保留 Cookie 原始域、路径和到期时间，过期项不会被重新赋予有效期。
        let store =
            CookieStore::from_cookies(saved.cookies.into_iter().map(Ok::<_, String>), false)?;
        if store.iter_unexpired().next().is_none() {
            return Err(AUTH_REQUIRED.into());
        }
        let mut session = Session::new(root, Self(RwLock::new(store)))?;
        session.status.username = saved.username;
        session.status.remembered = true;
        if let Some(allowed) = saved.allowed {
            session.pending_connections = allowed;
            session.pending_default = saved.default_id;
        } else if let Some(old) = saved.connection {
            session.pending_default = Some(old.id.clone());
            session.pending_connections.push(old);
        }
        Ok(session)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Entry {
    Profile,
    LegacyCookie,
    Password,
}

#[cfg(not(test))]
impl Entry {
    fn key(self) -> &'static str {
        match self {
            Self::Profile => "sqlpad-profile",
            Self::LegacyCookie => "sqlpad",
            Self::Password => "sqlpad-password",
        }
    }
}

#[derive(Default)]
pub(super) struct Storage {
    // 测试永远不读写真实用户凭据；可跨 Runtime 共享以模拟重启。
    #[cfg(test)]
    pub(super) fixture: Arc<RwLock<Fixture>>,
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct Fixture {
    pub(super) profile: Option<String>,
    pub(super) cookie: Option<String>,
    pub(super) password: Option<String>,
    pub(super) fail_save: bool,
    pub(super) fail_load_password: bool,
}

impl Storage {
    pub(super) async fn load(&self, entry: Entry) -> Result<Option<String>> {
        #[cfg(not(test))]
        return tokio::task::spawn_blocking(move || crate::local_credentials::load(entry.key()))
            .await
            .map_err(|_| LOAD_WARNING)?
            .map_err(|_| LOAD_WARNING.into());
        #[cfg(test)]
        {
            let fixture = self.fixture.read().unwrap();
            Ok(match entry {
                Entry::Profile => fixture.profile.clone(),
                Entry::LegacyCookie => fixture.cookie.clone(),
                Entry::Password if fixture.fail_load_password => return Err(LOAD_WARNING.into()),
                Entry::Password => fixture.password.clone(),
            })
        }
    }

    pub(super) async fn clear(&self, entry: Entry) -> Result<()> {
        #[cfg(not(test))]
        return tokio::task::spawn_blocking(move || crate::local_credentials::clear(entry.key()))
            .await
            .map_err(|_| CLEAR_WARNING)?
            .map_err(|_| CLEAR_WARNING.into());
        #[cfg(test)]
        {
            let mut fixture = self.fixture.write().unwrap();
            match entry {
                Entry::Profile => fixture.profile = None,
                Entry::LegacyCookie => fixture.cookie = None,
                Entry::Password => fixture.password = None,
            }
            Ok(())
        }
    }

    pub(super) async fn save_password(&self, snapshot: PasswordSnapshot) -> Result<()> {
        let value = serde_json::to_string(&snapshot).map_err(|_| SAVE_WARNING)?;
        self.save(Entry::Password, value).await
    }

    pub(super) async fn save(&self, entry: Entry, value: String) -> Result<()> {
        #[cfg(not(test))]
        return tokio::task::spawn_blocking(move || {
            crate::local_credentials::save(entry.key(), &value)
        })
        .await
        .map_err(|_| SAVE_WARNING)?
        .map_err(|_| SAVE_WARNING.into());
        #[cfg(test)]
        {
            let mut fixture = self.fixture.write().unwrap();
            if fixture.fail_save {
                return Err(SAVE_WARNING.into());
            }
            match entry {
                Entry::Password => fixture.password = Some(value),
                Entry::Profile => fixture.profile = Some(value),
                Entry::LegacyCookie => return Err(SAVE_WARNING.into()),
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remembered_user_and_connection_require_a_fresh_catalog() {
        let site = root_url("https://fixture.invalid").unwrap();
        let cookie = Cookie::parse("session=test; Path=/; Secure", &site).unwrap();
        let conn = Connection {
            id: "one".into(),
            name: "Example".into(),
            driver: "mysql".into(),
        };
        let saved = serde_json::json!({
            "root": site.as_str(),
            "cookies": [cookie],
            "username": "user@example.invalid",
            "allowed": [conn.clone()],
            "default_id": conn.id,
            "password": "ignored legacy field",
        });
        let saved = saved.to_string();
        let mut session = Jar::restore(&saved).unwrap();
        assert!(session.status.remembered && !session.status.password_remembered);
        assert!(session.password.is_none());
        assert_eq!(
            session.status.username.as_deref(),
            Some("user@example.invalid")
        );
        assert!(session.status.selected_id.is_none());
        session.update_connections(vec![conn.clone()]).unwrap();
        assert_eq!(session.status.selected_id.as_deref(), Some("one"));
        for visible in [
            vec![],
            vec![Connection {
                driver: "postgres".into(),
                ..conn.clone()
            }],
        ] {
            let mut session = Jar::restore(&saved).unwrap();
            session.update_connections(visible).unwrap();
            assert!(session.status.selected_id.is_none());
        }
    }

    #[test]
    fn migrates_legacy_single_grant_and_revalidates_multi_db_snapshots() {
        let root = root_url("https://fixture.invalid").unwrap();
        let cookie = Cookie::parse("session=test; Path=/; Secure", &root).unwrap();
        let catalog: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|id| Connection {
                id: id.into(),
                name: id.into(),
                driver: "mysql".into(),
            })
            .collect();
        let snapshot = serde_json::json!({
            "root": root.as_str(),
            "cookies": [cookie],
            "allowed": catalog,
            "default_id": "b",
        });
        let mut old = snapshot.clone();
        let map = old.as_object_mut().unwrap();
        map.remove("allowed");
        map.remove("default_id");
        map.insert(
            "connection".into(),
            serde_json::to_value(&catalog[0]).unwrap(),
        );
        let mut legacy = Jar::restore(&old.to_string()).unwrap();
        assert!(legacy.status.allowed_ids.is_empty());
        legacy.update_connections(catalog.clone()).unwrap();
        assert_eq!(legacy.status.allowed_ids, ["a"]);
        assert_eq!(legacy.status.selected_id.as_deref(), Some("a"));
        let mut multi = Jar::restore(&snapshot.to_string()).unwrap();
        assert!(multi.status.allowed_ids.is_empty());
        multi.update_connections(catalog.clone()).unwrap();
        assert_eq!(multi.status.allowed_ids, ["a", "b"]);
        assert_eq!(multi.status.selected_id.as_deref(), Some("b"));
        multi.update_connections(vec![catalog[0].clone()]).unwrap();
        assert_eq!(multi.status.allowed_ids, ["a"]);
        assert!(multi.status.selected_id.is_none());
    }

    #[test]
    fn password_cannot_restore_an_expired_sqlpad_session() {
        let root = root_url("https://fixture.invalid").unwrap();
        let expired = Cookie::parse("session=stale; Max-Age=0", &root).unwrap();
        let value = serde_json::json!({
            "root": root.as_str(),
            "cookies": [expired],
            "password": "legacy fixture",
        });
        assert!(matches!(Jar::restore(&value.to_string()), Err(e) if e == AUTH_REQUIRED));
    }

    #[test]
    fn restores_original_cookie_scope_without_reviving_expired_cookies() {
        let root = root_url("https://fixture.invalid").unwrap();
        let cookie = Cookie::parse("session=fixture; Path=/api; Secure; HttpOnly", &root).unwrap();
        let expired = Cookie::parse("expired=no; Path=/; Max-Age=0", &root).unwrap();
        let value = serde_json::json!({
            "root": root.as_str(),
            "cookies": [cookie, expired],
        })
        .to_string();
        let session = Jar::restore(&value).unwrap();
        assert!(session.status.username.is_none() && session.pending_connections.is_empty());
        let (site, restored) = (session.root, session.jar);
        assert_eq!(site, root);
        assert!(restored.cookies(&site).is_none());
        assert_eq!(
            restored
                .cookies(&site.join("api/connections/").unwrap())
                .unwrap(),
            "session=fixture"
        );
        assert!(restored
            .cookies(&Url::parse("https://other.invalid/api").unwrap())
            .is_none());
        assert!(Jar::restore(&value.replace("https://", "http://")).is_err());
    }
}
