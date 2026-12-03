use super::*;
use scraper::Element;

// 按原站 deleteMode 的行级参数构造请求，不接受客户端传入的 mode 或 URL。
pub(super) fn unlink_payload(
    html: &str,
    project: &str,
    module: &str,
    revision: &str,
    account: &str,
) -> Result<(Value, String, Option<String>)> {
    let form = parse_edit(html, project, account)?;
    unlink_form_payload(form, html, project, module, revision)
}

fn unlink_form_payload(
    mut form: EditForm,
    html: &str,
    project: &str,
    module: &str,
    revision: &str,
) -> Result<(Value, String, Option<String>)> {
    if form.data.revision != revision {
        return Err("Conflict: 项目已变化，请重新读取编辑选项".into());
    }
    if !numeric_id(module)
        || form
            .data
            .existing_modules
            .iter()
            .filter(|m| *m == module)
            .count()
            != 1
    {
        return Err("InvalidInput: 目标模块不是该项目的唯一关联项".into());
    }
    let doc = Html::parse_document(html);
    let button = doc
        .select(&selector(".del_mode[git_pid]:not([disabled])"))
        .find(|e| e.value().attr("git_pid") == Some(module))
        .ok_or(FORM_ERROR)?;
    let row = button
        .parent_element()
        .and_then(|p| p.parent_element())
        .ok_or(FORM_ERROR)?;
    if row.select(&selector(".del_mode[git_pid]")).count() != 1 {
        return Err(FORM_ERROR.into());
    }
    let id: u64 = project.parse().map_err(|_| FORM_ERROR)?;
    let mut param = json!({"id":id,"git_pid":module});
    // jQuery 对空选择器返回 undefined，JSON.stringify 会省略 mode。
    if let Some(select) = row.select(&selector("select")).next() {
        if select.value().attr("multiple").is_some() {
            return Err(FORM_ERROR.into());
        }
        let available = selector("option:not([disabled])");
        let mut options = select.select(&available);
        if let Some(item) = options
            .clone()
            .find(|o| o.value().attr("selected").is_some())
            .or_else(|| options.next())
        {
            param["mode"] = json!(item
                .value()
                .attr("value")
                .map(str::to_owned)
                .unwrap_or_else(|| text(item)));
        } else {
            param["mode"] = Value::Null;
        }
    }
    // 只移除本次命中的关联，不吸收并发编辑产生的其他状态。
    form.data.existing_modules.retain(|id| id != module);
    let next = project_revision(
        &form.original,
        &form.data.input,
        &form.data.authors,
        &form.data.existing_modules,
    )?;
    Ok((param, next, form.data.module_name(module)))
}

impl Runtime {
    pub(crate) async fn remove_module_audited(
        &self,
        project_id: String,
        module_id: String,
        revision: String,
        audit: &mut ProjectAudit,
    ) -> Result<String> {
        *audit = ProjectAudit::default();
        if !numeric_id(&project_id) || !numeric_id(&module_id) {
            return Err("InvalidInput: 项目和模块 ID 必须是数字".into());
        }
        self.project_form_session(async |session| {
            let html = session
                .get("/kpi/project/modify", &[("id", &project_id)])
                .await?;
            let form = parse_edit(&html, &project_id, &session.username)?;
            audit.project_name = Some(form.data.input.name.clone());
            let (param, next, name) =
                unlink_form_payload(form, &html, &project_id, &module_id, &revision)?;
            audit.module_name = name;
            let body = session
                .submit_form("/kpi/project/deleteMode", param.to_string(), "解除模块关联")
                .await?;
            write_response(&body, "解除模块关联").map(|_| next)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> String {
        super::super::tests::page().replace("<i class=\"del_mode\" git_pid=\"1\"></i>", "<div><span><button class='del_mode' git_pid='1'></button></span><select><option value='99'>other</option><option selected value='1'>existing</option></select></div>")
    }

    #[test]
    fn unlinks_only_the_selected_association_in_the_current_revision() {
        let html = fixture();
        let revision = parse_edit(&html, "11", "a").unwrap().data.revision;
        let (param, next, name) = unlink_payload(&html, "11", "1", &revision, "a").unwrap();
        let after = html.replace(" git_pid='1'", "");
        assert_eq!(next, parse_edit(&after, "11", "a").unwrap().data.revision);
        assert_ne!(next, revision);
        assert_eq!(name.as_deref(), Some("旧模块"));
        assert_eq!(param, json!({"id":11,"git_pid":"1","mode":"1"}));
        for (project, module, version) in [
            ("12", "1", revision.as_str()),
            ("11", "2", revision.as_str()),
            ("11", "1", "old"),
        ] {
            assert!(unlink_payload(&html, project, module, version, "a").is_err());
        }
        assert!(unlink_payload(
            &html.replace("git_pid='1'", "disabled git_pid='1'"),
            "11",
            "1",
            &revision,
            "a"
        )
        .is_err());
    }
}
