use crate::scm::prodlog::{DEFAULT_MATCH_LIMIT, MAX_MATCHES};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use tempfile::NamedTempFile;

const FILE_NAME: &str = "log-access-preferences.json";
const MAX_BYTES: u64 = 1024;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preferences {
    #[serde(default = "default_match_limit")]
    pub(super) match_limit: usize,
    #[serde(default)]
    pub(super) resume_service: bool,
    pub(super) scan_all: bool,
    // 兼容旧偏好：读取时接受身份指纹，写回时不再保留。
    #[serde(rename = "raw_subject", skip_serializing)]
    legacy_raw_subject: Option<String>,
}

fn default_match_limit() -> usize {
    DEFAULT_MATCH_LIMIT
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            match_limit: DEFAULT_MATCH_LIMIT,
            resume_service: false,
            scan_all: true,
            legacy_raw_subject: None,
        }
    }
}

impl Preferences {
    pub(super) fn set_resume(dir: &Path, enabled: bool) -> Result<(), String> {
        let mut prefs = Self::load(dir)?;
        if prefs.resume_service != enabled {
            prefs.resume_service = enabled;
            prefs.save(dir)?;
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_MATCHES).contains(&self.match_limit) {
            return Err(format!("匹配行数上限必须在 1 至 {MAX_MATCHES} 之间"));
        }
        if let Some(value) = &self.legacy_raw_subject {
            if value.len() != 64
                || !value
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err("日志偏好中的身份指纹无效".into());
            }
        }
        Ok(())
    }

    pub(super) fn load(dir: &Path) -> Result<Self, String> {
        let file = match File::open(dir.join(FILE_NAME)) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(format!("读取日志偏好失败：{err}")),
        };
        let mut data = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(|err| format!("读取日志偏好失败：{err}"))?;
        if data.len() as u64 > MAX_BYTES {
            return Err("日志偏好文件过大".into());
        }
        let prefs: Self = serde_json::from_slice(&data).map_err(|_| "日志偏好格式无效")?;
        prefs.validate()?;
        Ok(prefs)
    }

    pub(super) fn save(&self, dir: &Path) -> Result<(), String> {
        self.validate()?;
        let data = serde_json::to_vec(self).map_err(|_| "日志偏好序列化失败")?;
        fs::create_dir_all(dir).map_err(|err| format!("创建日志偏好目录失败：{err}"))?;
        // 同目录临时文件写完并同步后再原子替换，读者只能看见完整版本。
        let mut temp =
            NamedTempFile::new_in(dir).map_err(|err| format!("创建日志偏好文件失败：{err}"))?;
        temp.write_all(&data)
            .and_then(|_| temp.as_file().sync_all())
            .map_err(|err| format!("写入日志偏好失败：{err}"))?;
        temp.persist(dir.join(FILE_NAME))
            .map_err(|err| format!("替换日志偏好失败：{}", err.error))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_install_scans_all_but_preserves_an_explicit_first_instance() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        assert!(Preferences::load(dir).unwrap().scan_all);
        // 旧版按账号保存的原文授权不再生效，但其他偏好必须保留。
        fs::write(
            dir.join(FILE_NAME),
            r#"{"scan_all":false,"match_limit":600,"resume_service":true,"raw_subject":null}"#,
        )
        .unwrap();
        let prefs = Preferences::load(dir).unwrap();
        assert!(!prefs.scan_all && prefs.resume_service);
        assert_eq!(prefs.match_limit, 600);
        prefs.save(dir).unwrap();
        let disk: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join(FILE_NAME)).unwrap()).unwrap();
        assert_eq!(
            disk,
            serde_json::json!({"match_limit":600,"resume_service":true,"scan_all":false})
        );
    }

    #[test]
    fn match_limit_migrates_and_validates_changes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE_NAME), r#"{"scan_all":true}"#).unwrap();
        let mut prefs = Preferences::load(dir.path()).unwrap();
        assert_eq!(prefs.match_limit, 500);
        prefs.match_limit = 1200;
        prefs.save(dir.path()).unwrap();
        for invalid in [0, 10_001] {
            prefs.match_limit = invalid;
            assert!(prefs.save(dir.path()).is_err());
        }
        assert_eq!(Preferences::load(dir.path()).unwrap().match_limit, 1200);
    }

    #[test]
    fn resume_requires_explicit_enable_and_survives_restart_until_disabled() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE_NAME), r#"{"scan_all":true}"#).unwrap();
        assert!(!Preferences::load(dir.path()).unwrap().resume_service);
        Preferences::set_resume(dir.path(), true).unwrap();
        assert!(Preferences::load(dir.path()).unwrap().resume_service);
        Preferences::set_resume(dir.path(), false).unwrap();
        let prefs = Preferences::load(dir.path()).unwrap();
        assert!(!prefs.resume_service && prefs.scan_all);
    }

    #[test]
    fn rejects_malformed_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        for document in [
            "{",
            "{}",
            r#"{"scan_all":1}"#,
            r#"{"scan_all":true,"unknown":null}"#,
            r#"{"scan_all":true,"raw_subject":"plaintext"}"#,
        ] {
            fs::write(&path, document).unwrap();
            assert!(Preferences::load(dir.path()).is_err());
        }
        let mut data = serde_json::to_vec(&Preferences::default()).unwrap();
        data.resize(MAX_BYTES as usize, b' ');
        fs::write(&path, &data).unwrap();
        assert_eq!(
            Preferences::load(dir.path()).unwrap(),
            Preferences::default()
        );
        data.push(b' ');
        fs::write(path, data).unwrap();
        assert!(Preferences::load(dir.path()).is_err());
    }
}
