use crate::{
    config::{self, AppConfig, Project, Result, Settings},
    jump, mysql_direct, scm, sqlpad,
};
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};
use tauri::AppHandle;

// 连接仅存在于可移植备份，不写入工作台 config.json。缺失的模块永远不修改本机数据。
#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Connections {
    #[serde(skip_serializing_if = "Option::is_none")]
    mysql_direct: Option<mysql_direct::backup::Backup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    jump: Option<jump::backup::Backup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scm: Option<scm::backup::Backup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sqlpad: Option<sqlpad::backup::Backup>,
}

impl Connections {
    pub(crate) async fn collect(app: &AppHandle) -> Result<Self> {
        Ok(Self {
            mysql_direct: Some(mysql_direct::backup::export(app)?),
            jump: Some(jump::backup::export(app)?),
            scm: Some(scm::backup::export(app).await?),
            sqlpad: Some(sqlpad::backup::export(app).await?),
        })
    }

    fn validate(&self) -> Result<()> {
        if let Some(value) = &self.mysql_direct {
            mysql_direct::backup::validate(value)?;
        }
        if let Some(value) = &self.jump {
            jump::backup::validate(value)?;
        }
        if let Some(value) = &self.scm {
            scm::backup::validate(value)?;
        }
        if let Some(value) = &self.sqlpad {
            sqlpad::backup::validate(value)?;
        }
        Ok(())
    }

    pub(crate) async fn restore(&self, app: &AppHandle, replace: bool) -> Result<()> {
        // 所有模块先校验，再改动磁盘；模块写入失败时明确报告已应用范围。
        self.validate()?;
        let mut applied = Vec::new();
        let mut apply = |name, result: Result<()>| {
            result.map_err(|error| {
                format!(
                    "导入{name}失败：{error}；此前已处理：{}",
                    if applied.is_empty() {
                        "无".into()
                    } else {
                        applied.join("、")
                    }
                )
            })?;
            applied.push(name);
            Ok::<_, String>(())
        };
        if let Some(value) = &self.mysql_direct {
            apply("MySQL", mysql_direct::backup::restore(app, value, replace))?;
        }
        if let Some(value) = &self.jump {
            apply("跳板机", jump::backup::restore(app, value, replace))?;
        }
        if let Some(value) = &self.scm {
            apply("SCM", scm::backup::restore(app, value, replace).await)?;
        }
        if let Some(value) = &self.sqlpad {
            apply("SQLPad", sqlpad::backup::restore(app, value, replace).await)?;
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Document {
    schema_version: u32,
    projects: Vec<Project>,
    settings: Settings,
    #[serde(skip_serializing_if = "Option::is_none")]
    connections: Option<Connections>,
}

impl Document {
    fn new(config: AppConfig, connections: Option<Connections>) -> Result<Self> {
        let config = config.validate()?;
        if let Some(value) = &connections {
            value.validate()?;
        }
        Ok(Self {
            schema_version: config.schema_version,
            projects: config.projects,
            settings: config.settings,
            connections,
        })
    }

    fn into_parts(self) -> (AppConfig, Option<Connections>) {
        (
            AppConfig {
                schema_version: self.schema_version,
                projects: self.projects,
                settings: self.settings,
            },
            self.connections,
        )
    }

    pub(crate) fn read(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let document: Self = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let (config, connections) = document.into_parts();
        Self::new(config, connections)
    }

    pub(crate) fn write(
        path: &Path,
        config: AppConfig,
        connections: Option<Connections>,
    ) -> Result<()> {
        if !path.is_absolute() {
            return Err("备份需使用绝对路径".into());
        }
        let document = Self::new(config, connections)?;
        let text = serde_json::to_string_pretty(&document).map_err(|e| e.to_string())?;
        config::atomic_write_private(path, &text)
    }

    #[cfg(test)]
    pub(crate) fn into_config(self) -> AppConfig {
        self.into_parts().0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn connection_backup_keeps_workbench_and_legacy_data_separate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.json");
        Document::write(&path, AppConfig::default(), None).unwrap();
        let (workbench, sections) = Document::read(&path).unwrap().into_parts();
        assert!(sections.is_none());
        let sections = Connections {
            mysql_direct: Some(Default::default()),
            jump: Some(Default::default()),
            ..Default::default()
        };
        Document::write(&path, workbench, Some(sections)).unwrap();
        let (workbench, sections) = Document::read(&path).unwrap().into_parts();
        let sections = sections.unwrap();
        assert!(sections.mysql_direct.is_some() && sections.jump.is_some());
        assert!(sections.scm.is_none() && sections.sqlpad.is_none());
        assert!(!config::serialize(&workbench)
            .unwrap()
            .contains("\"connections\""));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
        }
    }

    #[test]
    fn connection_backup_roundtrips_all_five_connections() {
        use serde_json::json;
        let sections = json!({
            "mysqlDirect": {"connections":[{"id":"db", "name":"示例", "host":"db.example", "port":3306, "username":"reader", "databases":["work"], "enabled":true, "tlsMode":"verifyIdentity"}]},
            "jump": {"config":{"host":"jump.example", "port":2222, "username":"reader", "legacyRsa":false, "environments":[{"name":"test", "asset":"app", "systemUser":"reader"}], "restrictLogRoot":true}},
            "scm": {"project":{"baseUrl":"https://scm.example/", "username":"dev"}, "log":{"baseUrl":"https://logs.example/", "username":"ops"}},
            "sqlpad": {"profile":{"baseUrl":"https://sql.example/", "username":"reader", "allowed":[{"id":"db", "name":"示例", "driver":"mysql"}], "defaultId":"db"}}
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.json");
        Document::write(
            &path,
            AppConfig::default(),
            Some(serde_json::from_value(sections.clone()).unwrap()),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(Document::read(&path).unwrap()).unwrap()["connections"],
            sections
        );
    }

    #[test]
    fn connection_backup_roundtrip_rejects_unknown_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.json");
        Document::write(&path, AppConfig::default(), Some(Connections::default())).unwrap();
        let mut value = serde_json::to_value(Document::read(&path).unwrap()).unwrap();
        assert_eq!(value["connections"], serde_json::json!({}));
        value["connections"]["password"] = "secret".into();
        fs::write(&path, value.to_string()).unwrap();
        assert!(Document::read(&path).is_err());
    }
}
