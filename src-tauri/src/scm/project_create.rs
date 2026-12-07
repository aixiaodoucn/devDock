use super::*;

#[path = "project_edit.rs"]
pub mod edit;
use serde_json::{json, Value};

#[derive(Serialize)]
pub struct Choice {
    value: String,
    label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateOptions {
    users: Vec<Choice>,
    modules: Vec<Choice>,
    types: Vec<Choice>,
    default_user: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateInput {
    name: String,
    branch_suffix: String,
    project_type: String,
    user: String,
    details: String,
    modules: Vec<String>,
}

impl CreateInput {
    pub(crate) fn module_count(&self) -> usize {
        self.modules.len()
    }
}

struct Form {
    options: CreateOptions,
    level: String,
    test_level: String,
}

fn select_choices(doc: &Html, id: &str) -> Result<(Vec<Choice>, String)> {
    let element = doc
        .select(&selector(id))
        .next()
        .ok_or_else(|| "Parse: SCM 表单缺少预期字段".to_string())?;
    let mut choices = Vec::new();
    let mut selected = None;
    for option in element.select(&selector("option[value]:not([disabled])")) {
        let value = option.value().attr("value").unwrap_or_default();
        if value.is_empty() {
            continue;
        }
        if option.value().attr("selected").is_some() {
            selected = Some(value.to_owned());
        }
        choices.push(Choice {
            value: value.into(),
            label: text(option),
        });
    }
    let default = selected
        .or_else(|| choices.first().map(|c| c.value.clone()))
        .unwrap_or_default();
    Ok((choices, default))
}

fn parse_form(html: &str, username: &str) -> Result<Form> {
    check_html(html)?;
    let doc = Html::parse_document(html);
    let select = |id| select_choices(&doc, id);
    let (users, _) = select("select#user")?;
    let default_user = users
        .iter()
        .find(|u| u.value.eq_ignore_ascii_case(username))
        .map(|u| u.value.clone())
        .unwrap_or_default();
    Ok(Form {
        options: CreateOptions {
            users,
            default_user,
            modules: select("select#mode")?.0,
            types: select("select#project_type")?.0,
        },
        level: select("select#level")?.1,
        test_level: select("select#test-level")?.1,
    })
}

fn unique(values: &[String]) -> bool {
    values.iter().collect::<HashSet<_>>().len() == values.len()
}

impl CreateOptions {
    fn validate_authors(
        &self,
        input: &CreateInput,
        authors: &[String],
        existing: &[String],
    ) -> Result<()> {
        if !authors.contains(&input.user)
            || !unique(authors)
            || authors.iter().any(|u| {
                u.trim().is_empty()
                    || !(existing.contains(u) || self.users.iter().any(|c| c.value == *u))
            })
        {
            return Err("InvalidInput: 负责人不在可选范围内或重复".into());
        }
        Ok(())
    }

    fn validate(&self, input: &CreateInput) -> Result<()> {
        let has = |choices: &[Choice], v: &str| choices.iter().any(|c| c.value == v);
        if input.name.trim().is_empty()
            || !input
                .branch_suffix
                .trim()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.".contains(&b))
        {
            return Err(
                "InvalidInput: 项目名称不能为空，分支后缀仅支持字母、数字、下划线和点".into(),
            );
        }
        if !has(&self.types, &input.project_type)
            || !unique(&input.modules)
            || input.modules.iter().any(|id| !has(&self.modules, id))
        {
            return Err("InvalidInput: SCM 选项已变更，请重新打开表单".into());
        }
        Ok(())
    }
}

impl Form {
    fn payload(&self, input: &CreateInput, authors: &[String]) -> Result<Value> {
        self.options.validate(input)?;
        self.options.validate_authors(input, authors, &[])?;
        // 原站将多选模块作为一组加入 mode，而负责人直接传数组。
        let mode = if input.modules.is_empty() {
            json!([])
        } else {
            json!([input.modules])
        };
        Ok(
            json!({"name":input.name.trim(),"name_en":input.branch_suffix.trim(),"author":authors,"description":input.details.trim(),"mode":mode,"project_type":input.project_type,"level":self.level,"test_level":self.test_level,"dev_start_time":"","dev_end_time":"","union_start_time":"","union_end_time":"","qa_start_time":"","qa_end_time":"","plan_release_time":""}),
        )
    }
}

fn write_response(body: &str, action: &str) -> Result<Value> {
    let unknown = || format!("SCM {action}结果未确认，请先刷新项目列表核对，不要重复提交");
    let res: Value = serde_json::from_str(body).map_err(|_| unknown())?;
    let code = &res["status"]["status_code"];
    if !code.is_string() && !code.is_number() {
        return Err(unknown());
    }
    if code.as_i64() != Some(0) && code.as_str() != Some("0") {
        return Err(format!(
            "SCM {action}失败：{}",
            res["status"]["status_reason"]
                .as_str()
                .unwrap_or("请核对项目信息")
        ));
    }
    Ok(res)
}

fn confirmed_creation(
    body: &str,
    submitted_name: &str,
    audit: &mut edit::ProjectAudit,
) -> Result<String> {
    let res = write_response(body, "创建")?;
    // 旧站点可确认创建却不返回 pid；名称取自这次实际提交的载荷。
    audit.project_name = Some(submitted_name.trim().to_owned());
    let id = res["pid"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| res["pid"].as_u64().map(|n| n.to_string()))
        .unwrap_or_default();
    Ok(if numeric_id(&id) { id } else { String::new() })
}

// 旧版 SCM 未回传 pid 时，只认同一负责人、同名列表里唯一新增的 ID。
fn newly_created_id(before: &HashSet<String>, after: &HashSet<String>) -> Option<String> {
    let mut added = after.difference(before);
    match (added.next(), added.next()) {
        (Some(id), None) => Some(id.clone()),
        _ => None,
    }
}

impl Session {
    async fn submit_form(&self, path: &str, param: String, action: &str) -> Result<String> {
        let url = self.base.join(path).map_err(|_| "SCM 地址无效")?;
        let response = self
            .client
            .post(url)
            .form(&[("param", param)])
            .send()
            .await
            .map_err(|_| format!("SCM {action}结果未确认，请先刷新项目列表核对，不要重复提交"))?;
        response_html(response, true).await.map_err(|e| {
            if e == SESSION_EXPIRED {
                e
            } else {
                format!("{e}；{action}结果未确认，请先刷新项目列表核对")
            }
        })
    }
    async fn create_form(&self) -> Result<Form> {
        parse_form(&self.get("/kpi/project/add", &[]).await?, &self.username)
    }
    async fn matching_projects(&self, input: &CreateInput) -> Result<HashSet<String>> {
        let html = self
            .get(
                "/kpi/project/list",
                &[
                    ("author", input.user.as_str()),
                    ("show", "1"),
                    ("project_name", input.name.trim()),
                ],
            )
            .await?;
        Ok(parse_projects(&html)?
            .into_iter()
            .filter(|p| p.name == input.name.trim())
            .map(|p| p.id)
            .collect())
    }
    async fn create_project(
        &self,
        input: &CreateInput,
        authors: Option<&[String]>,
        audit: &mut edit::ProjectAudit,
    ) -> Result<String> {
        let authors = authors.unwrap_or_else(|| std::slice::from_ref(&input.user));
        let param = self
            .create_form()
            .await?
            .payload(input, authors)?
            .to_string();
        // 旧版响应可能没有 pid。只匹配本次提交后唯一新增的同负责人、同名项目。
        let before = self.matching_projects(input).await?;
        let body = self
            .submit_form("/kpi/project/addSmt", param, "创建")
            .await?;
        let id = confirmed_creation(&body, &input.name, audit)?;
        if !id.is_empty() {
            return Ok(id);
        }
        match self.matching_projects(input).await {
            Ok(after) => Ok(newly_created_id(&before, &after).unwrap_or_default()),
            Err(error) if error == SESSION_EXPIRED => Err(error),
            Err(_) => Ok(String::new()),
        }
    }
}

// Jar 区分每次登录；指纹检测同一 Jar 中的会话轮换，两者均不对外返回。
#[derive(Clone)]
pub(crate) struct SessionBinding {
    pub site: String,
    pub account: String,
    jar: std::sync::Weak<Jar>,
    fingerprint: Option<[u8; 32]>,
}
impl SessionBinding {
    fn fingerprint(session: &Session) -> Option<[u8; 32]> {
        use sha2::{Digest, Sha256};
        session
            .cookie()
            .map(|cookie| Sha256::digest(cookie.as_bytes()).into())
    }
    pub(super) fn check(&self, session: &Session) -> Result<()> {
        if self.site == session.base.as_str()
            && self.account == session.username
            && self.jar.ptr_eq(&Arc::downgrade(&session.jar))
            && self.fingerprint == Self::fingerprint(session)
        {
            Ok(())
        } else {
            Err("项目 SCM 会话已变更，请重新发起操作".into())
        }
    }
}

impl Runtime {
    pub(crate) async fn session_binding(&self) -> Result<SessionBinding> {
        let mut state = self.state.lock().await;
        self.restore(&mut state).await?;
        let session = state.session.as_ref().ok_or(SESSION_EXPIRED)?;
        Ok(SessionBinding {
            site: session.base.to_string(),
            account: session.username.clone(),
            jar: Arc::downgrade(&session.jar),
            fingerprint: SessionBinding::fingerprint(session),
        })
    }

    pub(crate) async fn ensure_binding(&self, binding: &SessionBinding) -> Result<()> {
        let state = self.state.lock().await;
        binding.check(state.session.as_ref().ok_or(SESSION_EXPIRED)?)
    }

    pub(super) async fn project_form_session<T>(
        &self,
        f: impl AsyncFnOnce(&Session) -> Result<T>,
    ) -> Result<T> {
        self.with_session(f).await
    }
    pub async fn create_options(&self) -> Result<CreateOptions> {
        self.project_form_session(async |session| Ok(session.create_form().await?.options))
            .await
    }
    pub(crate) async fn create_audited(
        &self,
        input: CreateInput,
        authors: Option<Vec<String>>,
        audit: &mut edit::ProjectAudit,
    ) -> Result<String> {
        *audit = Default::default();
        let result = self
            .project_form_session(async |session| {
                session
                    .create_project(&input, authors.as_deref(), audit)
                    .await
            })
            .await;
        match result {
            // 创建已确认；回查 ID 遇到过期时处理会话，但仍报告创建成功以免重复提交。
            Err(error)
                if audit.project_name.is_some()
                    && matches!(error.as_str(), SESSION_EXPIRED | SESSION_RESTORED) =>
            {
                Ok(String::new())
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) const FORM: &str = r#"<select id='user' multiple><option value='a'>甲</option><option value='b'>乙</option></select><select id='mode' multiple><option value='9'>模块</option></select><select id='project_type'><option value='1'>修复</option></select><select id='level'><option value='D'>D</option><option selected value='C'>C</option></select><select id='test-level'><option value='2'>正常</option></select>"#;
    #[test]
    fn session_binding_checks_login_instance_not_just_account_and_site() {
        let session = || {
            new_session(
                LoginPage::Projects,
                validate_base("https://example.invalid").unwrap(),
                "user".into(),
            )
            .unwrap()
        };
        let first = session();
        let binding = SessionBinding {
            site: first.base.to_string(),
            account: first.username.clone(),
            jar: Arc::downgrade(&first.jar),
            fingerprint: SessionBinding::fingerprint(&first),
        };
        assert!(binding.check(&first).is_ok());
        assert!(binding.check(&session()).is_err());
        first
            .jar
            .add_cookie_str("PHPSESSID=rotated; Path=/; Secure", &first.base);
        assert!(binding.check(&first).is_err());
    }

    #[test]
    fn builds_same_payload_as_the_scm_page() {
        let form = parse_form(FORM, "b").unwrap();
        assert_eq!(form.options.default_user, "b");
        let mut input = CreateInput {
            name: " 项目 ".into(),
            branch_suffix: String::new(),
            project_type: "1".into(),
            user: "b".into(),
            details: String::new(),
            modules: vec!["9".into()],
        };
        let payload = form
            .payload(&input, std::slice::from_ref(&input.user))
            .unwrap();
        assert_eq!(payload["author"], json!(["b"]));
        assert_eq!(payload["mode"], json!([["9"]]));
        assert_eq!(payload["level"], "C");
        assert_eq!(payload["test_level"], "2");
        assert_eq!(payload["name"], "项目");
        // 除主负责人外也需逐项校验，不能静默截断数组或接受陌生账号。
        let both = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(
            form.payload(&input, &both).unwrap()["author"],
            json!(["a", "b"])
        );
        for invalid in [
            vec![],
            vec!["a"],
            vec!["b", "b"],
            vec!["b", "unknown"],
            vec!["b", ""],
        ] {
            let invalid = invalid.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(form.payload(&input, &invalid).is_err());
        }
        for id in ["9", "unknown"] {
            input.modules.push(id.into());
            assert!(form.payload(&input, &both).is_err());
            input.modules.pop();
        }
        input.modules.clear();
        assert_eq!(
            form.payload(&input, std::slice::from_ref(&input.user))
                .unwrap()["mode"],
            json!([])
        );
        input.branch_suffix = "a/b".into();
        assert!(form
            .payload(&input, std::slice::from_ref(&input.user))
            .is_err());
    }
    #[test]
    fn fallback_only_returns_a_unique_new_project() {
        let ids = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
        let before = ids(&["10", "20"]);
        assert_eq!(
            newly_created_id(&before, &ids(&["10", "20", "30"])).as_deref(),
            Some("30")
        );
        assert_eq!(newly_created_id(&before, &before), None);
        assert_eq!(newly_created_id(&before, &ids(&["20", "30", "40"])), None);
    }
    #[test]
    fn requires_confirmed_success_and_valid_project_id() {
        for (body, expected_id) in [
            (r#"{"status":{"status_code":"0"},"pid":123}"#, "123"),
            (r#"{"status":{"status_code":0}}"#, ""),
        ] {
            let mut audit = edit::ProjectAudit::default();
            assert_eq!(
                confirmed_creation(body, " 项目 ", &mut audit).unwrap(),
                expected_id
            );
            assert_eq!(audit.project_name.as_deref(), Some("项目"));
        }
        for (body, reason) in [
            (
                r#"{"status":{"status_code":1,"status_reason":"名称重复"}}"#,
                "名称重复",
            ),
            ("{}", "结果未确认"),
        ] {
            let mut audit = edit::ProjectAudit::default();
            assert!(confirmed_creation(body, "未创建的名字", &mut audit)
                .unwrap_err()
                .contains(reason));
            assert!(audit.project_name.is_none());
        }
    }
}
