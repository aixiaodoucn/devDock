//! SQLPad 仅兼容读取旧版私有会话文件，不再写入 Cookie、连接授权或密码。
use super::*;
use cookie_store::{Cookie, CookieStore};
use reqwest::cookie::CookieStore as HttpCookies;
use std::sync::RwLock;

pub(super) const WARNING: &str = "本机私有会话存储不可用，SQLPad 登录仅在本次运行有效";
pub(super) const CLEAR_WARNING: &str = "无法删除本机已记住的 SQLPad 会话";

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

const KEY: &str = "sqlpad";

pub(super) async fn load() -> Result<Option<String>> {
    tokio::task::spawn_blocking(|| crate::local_credentials::load(KEY))
        .await
        .map_err(|_| WARNING)?
        .map_err(|_| WARNING.into())
}
pub(super) async fn clear() -> Result<()> {
    tokio::task::spawn_blocking(|| crate::local_credentials::clear(KEY))
        .await
        .map_err(|_| CLEAR_WARNING)?
        .map_err(|_| CLEAR_WARNING.into())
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
        assert!(!session.status.auto_approve);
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
        assert!(!multi.status.auto_approve);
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
