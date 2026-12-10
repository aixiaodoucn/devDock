//! 本机凭据独立于工作台配置与备份；桌面进程和 stdio 桥使用同一套路径规则。
use crate::config::Result;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const UNAVAILABLE: &str = "无法访问本机私有凭据文件";
const MAX_BYTES: usize = 1024 * 1024;

fn app_root(base: &Path, development: bool) -> PathBuf {
    base.join(if development {
        crate::app_identity::DEVELOPMENT_ID
    } else {
        crate::app_identity::PRODUCTION_ID
    })
}

fn root() -> Result<PathBuf> {
    let base = dirs::data_local_dir()
        .filter(|p| p.is_absolute())
        .ok_or(UNAVAILABLE)?;
    Ok(app_root(&base, cfg!(debug_assertions)))
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // 也拒绝 Windows 目录联接等重解析点。
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !is_link(&meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(UNAVAILABLE.into()),
    }
}

fn directory(path: &Path, create: bool, private: bool) -> Result<bool> {
    if metadata(path)?.is_none() {
        if !create {
            return Ok(false);
        }
        let mut options = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            options.mode(0o700);
        }
        // 应用首次运行时，系统用户数据目录可能尚未创建。
        options
            .recursive(true)
            .create(path)
            .map_err(|_| UNAVAILABLE)?;
    }
    let meta = metadata(path)?.ok_or(UNAVAILABLE)?;
    if !meta.is_dir() {
        return Err(UNAVAILABLE.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // 普通应用目录允许其他用户读取但不能写；凭据子目录必须仅当前用户可访问。
        if meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & (if private { 0o077 } else { 0o022 }) != 0
        {
            return Err(UNAVAILABLE.into());
        }
    }
    #[cfg(not(unix))]
    let _ = private; // Windows 使用当前用户 LocalAppData 的继承权限。
    Ok(true)
}

fn file_path(root: &Path, key: &str, create: bool) -> Result<Option<PathBuf>> {
    if !matches!(
        key,
        "scm"
            | "scm-prodlog"
            | "sqlpad"
            | "mcp-bridge"
            | "scm-profile"
            | "scm-prodlog-profile"
            | "sqlpad-profile"
            | "scm-password"
            | "scm-prodlog-password"
            | "sqlpad-password"
            | "mysql-direct-passwords"
            | "jump-log-password"
    ) {
        return Err(UNAVAILABLE.into());
    }
    let dir = root.join("private-credentials");
    if !directory(root, create, false)? || !directory(&dir, create, true)? {
        return Ok(None);
    }
    Ok(Some(dir.join(format!("{key}.json"))))
}

fn read_at(root: &Path, key: &str) -> Result<Option<String>> {
    let Some(path) = file_path(root, key, false)? else {
        return Ok(None);
    };
    let Some(meta) = metadata(&path)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(UNAVAILABLE.into());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNAVAILABLE.into()),
    };
    let meta = file.metadata().map_err(|_| UNAVAILABLE)?;
    if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
        return Err(UNAVAILABLE.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
            return Err(UNAVAILABLE.into());
        }
    }
    let mut data = String::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_string(&mut data)
        .map_err(|_| UNAVAILABLE)?;
    if data.len() > MAX_BYTES {
        return Err(UNAVAILABLE.into());
    }
    Ok(Some(data))
}

fn write_at(root: &Path, key: &str, value: &str) -> Result<()> {
    if value.len() > MAX_BYTES {
        return Err(UNAVAILABLE.into());
    }
    let path = file_path(root, key, true)?.ok_or(UNAVAILABLE)?;
    if metadata(&path)?.is_some_and(|m| !m.is_file()) {
        return Err(UNAVAILABLE.into());
    }
    // 同目录私有临时文件原子替换，不让 stdio 进程读到写了一半的令牌。
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().ok_or(UNAVAILABLE)?)
        .map_err(|_| UNAVAILABLE)?;
    tmp.write_all(value.as_bytes())
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| UNAVAILABLE)?;
    tmp.persist(path).map_err(|_| UNAVAILABLE)?;
    Ok(())
}

fn clear_at(root: &Path, key: &str) -> Result<()> {
    let Some(path) = file_path(root, key, false)? else {
        return Ok(());
    };
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(UNAVAILABLE.into()),
    }
}

const SQLPAD: &str = "sqlpad";
const LEGACY_PROTECTED_PREFIX: &str = "sqlpad-protected-v1:";

// 普通会话文件只支持 Cookie 快照，拒绝任何含密码字段的旧文件或新写入。
fn validate_sqlpad_snapshot(value: &str) -> Result<()> {
    let fields = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(value)
        .map_err(|_| UNAVAILABLE)?;
    if fields.contains_key("password") {
        return Err(UNAVAILABLE.into());
    }
    Ok(())
}

fn load_sqlpad_at(root: &Path) -> Result<Option<String>> {
    let Some(value) = read_at(root, SQLPAD)? else {
        return Ok(None);
    };
    // 旧钥匙串标记及 DPAPI 密文都不可恢复，不调用任何系统凭据接口。
    if value.starts_with(LEGACY_PROTECTED_PREFIX) {
        return Ok(None);
    }
    validate_sqlpad_snapshot(&value)?;
    Ok(Some(value))
}

fn save_sqlpad_at(root: &Path, value: &str) -> Result<()> {
    validate_sqlpad_snapshot(value)?;
    // 如有旧标记，只原子替换本机文件，不接触系统凭据。
    write_at(root, SQLPAD, value)
}

pub(crate) fn load(key: &str) -> Result<Option<String>> {
    let root = root()?;
    if key == SQLPAD {
        load_sqlpad_at(&root)
    } else {
        read_at(&root, key)
    }
}
pub(crate) fn save(key: &str, value: &str) -> Result<()> {
    let root = root()?;
    if key == SQLPAD {
        save_sqlpad_at(&root, value)
    } else {
        write_at(&root, key, value)
    }
}
pub(crate) fn clear(key: &str) -> Result<()> {
    clear_at(&root()?, key)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolates_builds_and_entries_and_only_creates_on_write() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = app_root(tmp.path(), true);
        let prod = app_root(tmp.path(), false);
        assert_eq!(read_at(&dev, "sqlpad").unwrap(), None);
        clear_at(&dev, "mcp-bridge").unwrap();
        assert!(!dev.exists());
        for key in [
            "scm",
            "scm-prodlog",
            "sqlpad",
            "mcp-bridge",
            "scm-password",
            "scm-prodlog-password",
            "sqlpad-password",
            "mysql-direct-passwords",
        ] {
            write_at(&dev, key, key).unwrap();
            assert_eq!(read_at(&dev, key).unwrap().as_deref(), Some(key));
            assert_eq!(read_at(&prod, key).unwrap(), None);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let file = file_path(&dev, key, false).unwrap().unwrap();
                assert_eq!(
                    fs::metadata(file).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
        write_at(&dev, "mcp-bridge", "rotated").unwrap();
        assert_eq!(
            read_at(&dev, "mcp-bridge").unwrap().as_deref(),
            Some("rotated")
        );
        assert_eq!(read_at(&prod, "scm").unwrap(), None);
        assert!(write_at(&dev, "../config", "no").is_err());
        clear_at(&dev, "mcp-bridge").unwrap();
        assert_eq!(read_at(&dev, "mcp-bridge").unwrap(), None);
        assert_eq!(read_at(&dev, "scm").unwrap().as_deref(), Some("scm"));
    }
    #[test]
    fn jump_credentials_load_on_first_open_and_can_be_saved_or_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        let key = "jump-log-password";
        assert_eq!(read_at(&root, key).unwrap(), None);
        assert!(!root.exists());
        write_at(&root, key, "fixture").unwrap();
        assert_eq!(read_at(&root, key).unwrap().as_deref(), Some("fixture"));
        clear_at(&root, key).unwrap();
        assert_eq!(read_at(&root, key).unwrap(), None);
    }

    #[test]
    fn sqlpad_skips_legacy_protected_files_and_only_replaces_or_removes_the_marker() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        let ordinary = r#"{"cookies":[]}"#;
        assert_eq!(load_sqlpad_at(&root).unwrap(), None);
        for marker in [LEGACY_PROTECTED_PREFIX, "sqlpad-protected-v1:[1,2,3]"] {
            write_at(&root, SQLPAD, marker).unwrap();
            assert_eq!(load_sqlpad_at(&root).unwrap(), None);
            assert_eq!(read_at(&root, SQLPAD).unwrap().as_deref(), Some(marker));
            save_sqlpad_at(&root, ordinary).unwrap();
            assert_eq!(load_sqlpad_at(&root).unwrap().as_deref(), Some(ordinary));

            write_at(&root, SQLPAD, marker).unwrap();
            clear_at(&root, SQLPAD).unwrap();
            assert_eq!(read_at(&root, SQLPAD).unwrap(), None);
        }
    }

    #[test]
    fn sqlpad_rejects_any_password_field_on_read_and_write() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        let ordinary = r#"{"cookies":[]}"#;
        for untrusted in [
            r#"{"password":"private fixture","cookies":[]}"#,
            r#"{"password":null,"cookies":[]}"#,
        ] {
            save_sqlpad_at(&root, ordinary).unwrap();
            assert!(save_sqlpad_at(&root, untrusted).is_err());
            assert_eq!(read_at(&root, SQLPAD).unwrap().as_deref(), Some(ordinary));

            write_at(&root, SQLPAD, untrusted).unwrap();
            assert!(load_sqlpad_at(&root).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn owner_only_files_and_no_symlink_following() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("app");
        write_at(&root, "scm", "fixture").unwrap();
        let dir = root.join("private-credentials");
        let file = dir.join("scm.json");
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        symlink(&file, dir.join("sqlpad.json")).unwrap();
        assert!(read_at(&root, "sqlpad").is_err());
        assert!(write_at(&root, "sqlpad", "other").is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_at(&root, "scm").is_err());
    }
}
