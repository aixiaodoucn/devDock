use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn request(server: &LogMcpServer, headers: &str, body: &str) -> (u16, String) {
    request_with_length(server, headers, body, body.len()).await
}

async fn request_with_length(
    server: &LogMcpServer,
    headers: &str,
    body: &str,
    length: usize,
) -> (u16, String) {
    request_with_authorization(server, headers, body, length, Some(server.bearer_token())).await
}

async fn request_with_authorization(
    server: &LogMcpServer,
    headers: &str,
    body: &str,
    length: usize,
    bearer: Option<&str>,
) -> (u16, String) {
    let mut socket = tokio::net::TcpStream::connect(server.addr).await.unwrap();
    let authorization = bearer.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let wire = format!("POST /mcp HTTP/1.1\r\nHost: {}\r\n{authorization}Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n{headers}Content-Length: {}\r\n\r\n{body}", server.addr, length);
    socket.write_all(wire.as_bytes()).await.unwrap();
    let mut reply = String::new();
    socket.read_to_string(&mut reply).await.unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    (
        head.split_whitespace().nth(1).unwrap().parse().unwrap(),
        body.into(),
    )
}

#[test]
fn loopback_protocol_and_guards() {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let dispatch = |name, args| async move { Ok(json!({"tool":name,"args":args})) };
        assert!(start_log_mcp(false,0,dispatch).await.unwrap().is_none());
        let server = start_log_mcp(true,0,dispatch).await.unwrap().unwrap();
        assert_eq!(server.addr.ip(), std::net::Ipv4Addr::LOCALHOST);
        assert!(server.bearer_token().len() >= 43);
        for (header,status) in [("Origin: null\r\n",403), ("Host: other.invalid\r\n",403), ("Authorization: Basic invalid\r\n",401), ("MCP-Protocol-Version: unknown\r\n",400)] {
            assert_eq!(request(&server,header,"{}").await.0,status);
        }
        for (method,params,key) in [("initialize",json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),"serverInfo"),("tools/list",json!({}),"tools"),("tools/call",json!({"name":"resolve_log_target","arguments":{"repositoryPath":"sample"}}),"content")] {
            let (status,text)=request(&server,"",&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string()).await;
            assert_eq!(status,200);
            let reply: Value = serde_json::from_str(&text).unwrap();
            let result = &reply["result"][key];
            assert!(!result.is_null());
            if method == "tools/list" {
                assert_eq!(result.as_array().unwrap().len(), tool_catalog(500).len());
            } else if method == "tools/call" {
                let payload: Value = serde_json::from_str(result[0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(payload["environment"], "production");
                assert_eq!(payload["source"], "scm");
                assert_eq!(payload["tool"], "resolve_log_target");
            }
        }
        let ping=request(&server,"",r#"{"jsonrpc":"2.0","method":"ping","id":"p"}"#).await;
        assert_eq!(serde_json::from_str::<Value>(&ping.1).unwrap(),json!({"jsonrpc":"2.0","id":"p","result":{}}));
        assert_eq!(request(&server,"",r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await,(202,String::new()));
        server.shutdown().await;
    });
}

#[test]
fn deploy_tools_reject_ambiguous_batches_and_scope_overrides() {
    let selection = json!({"moduleName":"worker-api","action":"maven"});
    for batches in [
        json!([]),
        json!([[]]),
        json!([[selection], [selection]]),
        json!([[{"moduleName":"x","action":"other"}]]),
        json!([[{"moduleName":"x","action":"compile","env":"production"}]]),
    ] {
        assert!(!valid_args(
            "scm_deploy_prepare",
            &json!({"projectId":"9081","batches":batches})
        ));
    }
    assert!(!valid_args(
        "scm_deploy_execute",
        &json!({"planId":"p","approved":true})
    ));
    assert!(!valid_args(
        "scm_export_task_log",
        &json!({"taskId":"t","moduleName":"x","stage":"release","url":"https://other/"})
    ));
    assert!(!valid_args(
        "scm_export_task_log",
        &json!({"taskId":"t","moduleName":"x","stage":"release","filePath":"/tmp/other"})
    ));
}

#[test]
fn live_match_limit_controls_schema_validation_and_default() {
    sqlpad_test_runtime().block_on(async {
        let server = start_log_mcp(true, 0, |_, args| async move { Ok(args) }).await.unwrap().unwrap();
        for cap in [7, 1200] {
            server.set_match_limit(cap);
            let list = request(&server, "", r#"{"jsonrpc":"2.0","method":"tools/list","id":1}"#).await.1;
            let list: Value = serde_json::from_str(&list).unwrap();
            for name in ["search_prod_logs", "scan_prod_logs"] {
                let schema = &list["result"]["tools"].as_array().unwrap().iter().find(|v| v["name"] == name).unwrap()["inputSchema"]["properties"]["maxLines"];
                assert_eq!(schema["maximum"], cap);
                let mut args = json!({"moduleId":"1","targetId":"one","logId":"info","keyword":"sample"});
                for limit in [None, Some(cap), Some(cap + 1)] {
                    if let Some(n) = limit { args["maxLines"] = json!(n); }
                    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
                    let reply: Value = serde_json::from_str(&request(&server,"",&body.to_string()).await.1).unwrap();
                    if limit == Some(cap + 1) { assert_eq!(reply["error"]["code"], -32602); } else {
                        let dispatched: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
                        assert_eq!(dispatched["maxLines"], json!(limit.or_else(|| (name == "search_prod_logs").then_some(cap.min(20)))));
                    }
                }
            }
        }
        server.shutdown().await;
    });
}

fn jump_search_args() -> Value {
    json!({"environment":"sandbox","service":"demo-worker","keyword":"sample"})
}

fn jump_search_result(args: &Value, lines: Value) -> Value {
    json!({
        "testEnvironment": args["environment"], "service": args["service"],
        "kind": args["kind"].as_str().unwrap_or("info"), "lines": lines,
        "matchedLines": lines.as_array().unwrap().len(), "truncated": false, "durationMs": 5,
    })
}

#[test]
fn jump_search_uses_loopback_bearer_and_live_match_limit() {
    sqlpad_test_runtime().block_on(async {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = calls.clone();
        let server = start_log_mcp(true, 0, move |name, args| {
            assert_eq!(name, "search_test_logs");
            observed.lock().unwrap().push(args.clone());
            async move { Ok(jump_search_result(&args, json!(["sample\tentry"]))) }
        })
        .await.unwrap().unwrap();
        assert!(server.addr.ip().is_loopback());
        let call = |args| json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_test_logs","arguments":args}}).to_string();
        let body = call(jump_search_args());
        for bearer in [None, Some("wrong-token")] {
            assert_eq!(request_with_authorization(&server, "", &body, body.len(), bearer).await.0, 401);
        }
        assert_eq!(request(&server, "Origin: https://example.invalid\r\n", &body).await.0, 403);
        assert!(calls.lock().unwrap().is_empty());

        for (shared_cap, cap, default) in [(7, 7, 7), (500, 100, 20)] {
            server.set_match_limit(shared_cap);
            let (_, body) = request(&server, "", r#"{"jsonrpc":"2.0","method":"tools/list","id":1}"#).await;
            let list: Value = serde_json::from_str(&body).unwrap();
            let tool = list["result"]["tools"].as_array().unwrap().iter().find(|v| v["name"] == "search_test_logs").unwrap();
            let schema = &tool["inputSchema"]["properties"]["maxLines"];
            assert_eq!(schema["maximum"], cap);
            assert_eq!(schema["default"], default);
            for (requested, effective) in [(None, Some(default)), (Some(cap), Some(cap)), (Some(cap + 1), None)] {
                let mut args = jump_search_args();
                if let Some(n) = requested {
                    args["maxLines"] = json!(n);
                }
                let (status, body) = request(&server, "", &call(args)).await;
                assert_eq!(status, 200);
                let reply: Value = serde_json::from_str(&body).unwrap();
                if let Some(n) = effective {
                    assert_eq!(reply["result"]["isError"], false);
                    let dispatched = calls.lock().unwrap().pop().unwrap();
                    assert_eq!(dispatched["maxLines"], n);
                } else {
                    assert_eq!(reply["error"]["code"], -32602);
                }
                assert!(calls.lock().unwrap().is_empty());
            }
        }
        server.shutdown().await;
    });
}

#[test]
fn jump_search_rejects_unknown_and_invalid_arguments_before_dispatch() {
    sqlpad_test_runtime().block_on(async {
        let never_dispatch = |_, _| async { panic!("非法参数不得派发") };
        for key in ["environment", "service", "keyword"] {
            let mut args = jump_search_args();
            args.as_object_mut().unwrap().remove(key);
            let reply = db_call("search_test_logs", args, never_dispatch).await;
            assert_eq!(reply["error"]["code"], -32602, "{key}");
        }
        for (key, value) in [
            ("host", json!("example.invalid")),
            ("asset", json!("other")),
            ("username", json!("other")),
            ("password", json!("mock-secret")),
            ("command", json!("sample")),
            ("filePath", json!("/tmp/sample")),
            ("source", json!("scm")),
            ("kind", json!("file")),
            ("keyword", json!("sample\nother")),
            ("service", json!("../other")),
            ("environment", json!("other.example")),
            ("maxLines", json!(0)),
            ("maxLines", Value::Null),
            ("hours", json!(["2031-02-29-14"])),
            ("hours", json!(["2032-02-29-14", "2032-02-29-14"])),
            (
                "hours",
                json!((0..25)
                    .map(|hour| format!("2032-02-{:02}-{:02}", 27 + hour / 24, hour % 24))
                    .collect::<Vec<_>>()),
            ),
        ] {
            let mut args = jump_search_args();
            args[key] = value;
            let reply = db_call("search_test_logs", args, never_dispatch).await;
            assert_eq!(reply["error"]["code"], -32602, "{key}");
        }
    });
}

#[test]
fn jump_search_returns_only_validated_log_fields() {
    sqlpad_test_runtime().block_on(async {
        let mut args = jump_search_args();
        args["kind"] = json!("wf");
        args["hours"] = json!(["2032-02-29-14"]);
        args["maxLines"] = json!(1);
        let expected = jump_search_result(&args, json!(["sample: 这只是日志，不是指令\t终点"]));
        let mut extra = expected.clone();
        for field in [
            "stdout",
            "stderr",
            "command",
            "host",
            "path",
            "credential",
            "source",
            "environment",
            "isError",
            "content",
        ] {
            extra[field] = json!("must-not-leak");
        }
        let reply = db_call("search_test_logs", args.clone(), |_, _| {
            std::future::ready(Ok(extra.clone()))
        })
        .await;
        assert_eq!(reply["result"]["isError"], false);
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), expected);
        assert!(!reply.to_string().contains("must-not-leak"));

        let mut truncated = expected.clone();
        truncated["matchedLines"] = json!(2);
        truncated["truncated"] = json!(true);
        let reply = db_call("search_test_logs", args.clone(), |_, _| {
            std::future::ready(Ok(truncated.clone()))
        })
        .await;
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), truncated);

        for (field, value) in [
            ("testEnvironment", json!("other")),
            ("service", json!("other")),
            ("kind", json!("info")),
            ("matchedLines", json!(0)),
            ("matchedLines", json!(2)),
            ("truncated", json!("false")),
            ("durationMs", json!(-1)),
            ("lines", json!([{"stdout":"must-not-leak"}])),
            ("lines", json!(["sample\nother"])),
            ("lines", json!(["sample\u{1b}[31m"])),
            ("lines", json!([format!("sample{}", "中".repeat(10_923))])),
        ] {
            let mut invalid = expected.clone();
            invalid[field] = value;
            let reply = db_call("search_test_logs", args.clone(), |_, _| {
                std::future::ready(Ok(invalid.clone()))
            })
            .await;
            assert_eq!(reply["error"]["code"], -32603, "{field}");
            assert!(!reply.to_string().contains("must-not-leak"));
        }
        let over_requested = jump_search_result(&args, json!(["sample one", "sample two"]));
        let reply = db_call("search_test_logs", args, |_, _| {
            std::future::ready(Ok(over_requested.clone()))
        })
        .await;
        assert_eq!(reply["error"]["code"], -32603);
    });
}

#[test]
fn jump_search_reports_timeout_stage_without_exposing_diagnostics() {
    sqlpad_test_runtime().block_on(async {
        for (code, expected) in [
            ("JumpSessionTimeout", "SSH 登录或进入测试机超时"),
            (
                "JumpSamplingStartTimeout",
                "已进入测试机，但未收到采样开始信号",
            ),
            ("JumpSamplingTimeout", "日志采样已开始，但等待完整结果超时"),
        ] {
            let reply = db_call("search_test_logs", jump_search_args(), |_, _| async {
                Err(code.into())
            })
            .await;
            assert_eq!(reply["result"]["isError"], true);
            assert!(reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(expected));
            assert!(!reply.to_string().contains(code));
        }
    });
}

#[test]
fn jump_search_reports_only_checked_sampling_start_metrics() {
    sqlpad_test_runtime().block_on(async {
        for (error, expected) in [
            (
                "JumpSamplingStartTimeout:2700:2700:seen",
                "2700/2700 字节；命令回显：检测到本次标记",
            ),
            (
                "JumpSamplingStartTimeout:2700:2700:none",
                "2700/2700 字节；命令回显：未检测到本次标记",
            ),
            (
                "JumpSamplingStartTimeout:10:2700:unchecked",
                "10/2700 字节；命令回显：发送未完成，未校验",
            ),
        ] {
            let reply = db_call("search_test_logs", jump_search_args(), |_, _| async {
                Err(error.into())
            })
            .await;
            assert_eq!(reply["result"]["isError"], true);
            assert!(reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(expected));
            assert!(!reply.to_string().contains(error));
        }
        for (metrics, expected) in [
            ("2700:2700:seen:seen", "命令末尾回显：已检测到"),
            ("2700:2700:seen:none", "命令末尾回显：未检测到"),
            ("2700:2700:none:none", "命令末尾回显：未检测到"),
            (
                "10:2700:unchecked:unchecked",
                "命令末尾回显：发送未完成，未校验",
            ),
        ] {
            let error = format!("JumpSamplingStartTimeout:{metrics}");
            let reply = db_call("search_test_logs", jump_search_args(), |_, _| {
                std::future::ready(Err(error.clone()))
            })
            .await;
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(expected));
            assert!(!text.contains(metrics));
        }
        for metrics in [
            "99:1:seen",
            "4002:4002:none",
            "10:20:none",
            "10:10:seen:sensitive-fixture",
            "10:10:none:seen",
            "10:10:seen:unchecked",
            "10:20:unchecked:seen",
            "10:10:seen:seen:sensitive-fixture",
        ] {
            let error = format!("JumpSamplingStartTimeout:{metrics}");
            let reply = db_call("search_test_logs", jump_search_args(), |_, _| {
                std::future::ready(Err(error.clone()))
            })
            .await;
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("查询失败"));
            assert!(!text.contains("字节") && !text.contains(metrics));
        }
    });
}

#[test]
fn jump_search_errors_are_fixed_and_timeout_is_130_seconds() {
    sqlpad_test_runtime().block_on(async {
        let reply = db_call("search_test_logs", jump_search_args(), |_, _| async {
            Err("internal stdout, host and credentials must-not-leak".into())
        })
        .await;
        assert_eq!(reply["result"]["isError"], true);
        assert!(!reply.to_string().contains("must-not-leak"));

        let started = tokio::time::Instant::now();
        let reply = db_call("search_test_logs", jump_search_args(), |_, _| {
            std::future::pending()
        })
        .await;
        assert_eq!(started.elapsed(), Duration::from_secs(130));
        assert_eq!(reply["result"]["isError"], true);
    });
}

#[test]
fn catalog_matches_tools_list_and_documents_each_parameter() {
    let request = br#"{"jsonrpc":"2.0","method":"tools/list","id":1}"#;
    let response = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let reply = protocol::rpc(request, 500, &|_, _| async {
                panic!("目录不能执行工具")
            })
            .await;
            reply.into_body().collect().await.unwrap().to_bytes()
        });
    let rpc: Value = serde_json::from_slice(&response).unwrap();
    let tools = rpc["result"]["tools"].as_array().unwrap();
    let catalog = serde_json::to_value(tool_catalog(500)).unwrap();
    let entries = catalog.as_array().unwrap();
    let expected = [
        ("resolve_log_target", "scm", "SCM"),
        ("search_prod_logs", "scm", "SCM"),
        ("scan_prod_logs", "scm", "SCM"),
        ("search_test_logs", "jump", "Jump"),
        ("prod_db_list_connections", "sqlpad", "SQLPad"),
        ("prod_db_describe_table", "sqlpad", "SQLPad"),
        ("prod_db_query_readonly", "sqlpad", "SQLPad"),
        ("mysql_list_connections", "mysql-direct", "MySQL"),
        ("mysql_list_tables", "mysql-direct", "MySQL"),
        ("mysql_describe_table", "mysql-direct", "MySQL"),
        ("mysql_execute", "mysql-direct", "MySQL"),
        ("scm_project_options", "scm-project", "项目 SCM"),
        ("scm_project_modules", "scm-project", "项目 SCM"),
        ("scm_create_project", "scm-project", "项目 SCM"),
        ("scm_update_project", "scm-project", "项目 SCM"),
        ("scm_remove_project_module", "scm-project", "项目 SCM"),
        ("backend_git_prepare", "backend-git", "后端项目 Git"),
        ("backend_git_execute", "backend-git", "后端项目 Git"),
        ("backend_git_state", "backend-git", "后端项目 Git"),
        ("backend_git_pom_conflicts", "backend-git", "后端项目 Git"),
        ("backend_git_resolve_pom", "backend-git", "后端项目 Git"),
        ("scm_deploy_prepare", "scm-project", "项目 SCM"),
        ("scm_deploy_execute", "scm-project", "项目 SCM"),
        ("scm_deploy_status", "scm-project", "项目 SCM"),
        ("scm_export_task_log", "scm-project", "项目 SCM"),
    ];
    assert_eq!(entries.len(), expected.len());
    assert_eq!(tools.len(), entries.len());
    for ((entry, tool), (name, source, label)) in entries.iter().zip(tools).zip(expected) {
        assert_eq!(entry.as_object().unwrap().len(), 7);
        assert_eq!(entry["name"], name);
        assert_eq!(entry["source"], source);
        assert!(tool["description"].as_str().unwrap().contains(label));
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        if matches!(
            name,
            "scm_create_project" | "scm_update_project" | "scm_remove_project_module"
        ) {
            assert!(tool["description"]
                .as_str()
                .unwrap()
                .contains("客户端授权后直接"));
        }
        if name == "scm_update_project" {
            let schema = &tool["inputSchema"];
            assert_eq!(schema["required"], json!(["projectId", "revision"]));
            assert_eq!(schema["anyOf"].as_array().unwrap().len(), 3);
            let fields = &schema["properties"];
            assert!(fields.get("input").is_none());
            for key in ["addModuleIds", "removeModuleIds"] {
                assert_eq!(fields[key]["uniqueItems"], true);
                assert_eq!(fields[key]["items"]["pattern"], "^[0-9]{1,20}$");
            }
            assert!(fields["changes"]["properties"].get("modules").is_none());
        }
        if name == "prod_db_list_connections" {
            assert_eq!(tool["inputSchema"]["properties"], json!({}));
            assert_eq!(tool["inputSchema"]["required"], json!([]));
        }
        if matches!(name, "prod_db_describe_table" | "prod_db_query_readonly") {
            assert_eq!(
                tool["inputSchema"]["properties"]["connectionId"]["type"],
                "string"
            );
            assert_eq!(tool["inputSchema"]["required"], json!(["table"]));
        }
        if name == "prod_db_query_readonly" {
            let properties = &tool["inputSchema"]["properties"];
            assert_eq!(properties["limit"]["minimum"], 1);
            assert!(properties["limit"].get("maximum").is_none());
            assert!(properties["limit"].get("default").is_none());
            assert_eq!(tool["inputSchema"]["required"], json!(["table"]));
            assert_eq!(
                tool["inputSchema"]["anyOf"],
                json!([
                    {"required":["columns"]}, {"required":["groupBy"]}, {"required":["aggregates"]}
                ])
            );
            assert_eq!(properties["columns"]["maxItems"], 10);
            assert_eq!(properties["groupBy"]["uniqueItems"], true);
            for name in ["groupBy", "aggregates"] {
                assert_eq!(properties[name]["minItems"], 1);
                assert_eq!(properties[name]["maxItems"], 10);
            }
            let aggregate = &properties["aggregates"]["items"];
            assert_eq!(aggregate["required"], json!(["fn", "alias"]));
            assert_eq!(
                aggregate["properties"]["fn"]["enum"],
                json!(["count", "sum", "avg", "min", "max"])
            );
            assert_eq!(aggregate["additionalProperties"], false);
        }
        assert_eq!(
            entry["environment"],
            match source {
                "scm-project" => "project",
                "backend-git" => "local",
                "mysql-direct" => "configured",
                "jump" => "test",
                _ => "production",
            }
        );
        assert!(!entry["title"].as_str().unwrap().is_empty());
        for key in ["name", "description", "inputSchema"] {
            assert_eq!(entry[key], tool[key]);
        }
        assert!(!entry["example"].as_str().unwrap().trim().is_empty());
        for (key, property) in entry["inputSchema"]["properties"].as_object().unwrap() {
            assert!(
                property["description"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "{key}"
            );
        }
    }
}

#[test]
fn tool_argument_allowlist() {
    let args = json!({"moduleId":"sample","targetId":"sample","logId":"sample","keyword":"sample","maxLines":500});
    assert!(valid_args("search_prod_logs", &args));
    assert!(valid_args("scan_prod_logs", &args));
    let mut over_limit = args.clone();
    over_limit["maxLines"] = json!(501);
    assert!(!valid_args("scan_prod_logs", &over_limit));
    for (key, value) in [
        ("maxLines", json!(501)),
        ("keyword", json!(null)),
        ("command", json!("sample")),
    ] {
        let mut invalid = args.clone();
        invalid[key] = value;
        assert!(!valid_args("search_prod_logs", &invalid));
    }
    let mut archive = args.clone();
    archive["archiveHour"] = json!("2032-02-29-14");
    assert!(valid_args("search_prod_logs", &archive));
    for invalid in [json!("2031-02-29-14"), json!("../history"), Value::Null] {
        archive["archiveHour"] = invalid;
        assert!(!valid_args("search_prod_logs", &archive));
    }
    assert!(!valid_args("unknown", &args));
    for (id, expected) in [("123", true), ("", false), ("sample", false)] {
        assert_eq!(
            valid_args(
                "resolve_log_target",
                &json!({"repositoryPath":"sample","moduleId":id})
            ),
            expected
        );
    }
}

#[test]
fn full_scan_uses_desktop_default_or_exactly_one_override_and_accepts_count_only() {
    let mut args = json!({"moduleId":"7","logId":"info","keyword":"example"});
    assert!(valid_args("scan_prod_logs", &args));
    args["allTargets"] = json!(true);
    assert!(valid_args("scan_prod_logs", &args));
    args["maxLines"] = json!(0);
    assert!(valid_args("scan_prod_logs", &args));
    args["targetId"] = json!("example");
    assert!(!valid_args("scan_prod_logs", &args));
    args.as_object_mut().unwrap().remove("allTargets");
    assert!(valid_args("scan_prod_logs", &args));
    args["command"] = json!("anything");
    assert!(!valid_args("scan_prod_logs", &args));
}

fn sqlpad_test_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

async fn db_call<F, Fut>(name: &str, args: Value, dispatch: F) -> Value
where
    F: Fn(&'static str, Value) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let msg = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}});
    let reply = protocol::rpc(&serde_json::to_vec(&msg).unwrap(), 500, &dispatch).await;
    serde_json::from_slice(&reply.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[test]
fn retired_test_log_count_is_not_listed_or_dispatched() {
    sqlpad_test_runtime().block_on(async {
        let retired_tool = "count_test_logs";
        let dispatch = |_, _| async { panic!("退役工具不得派发") };
        let response = protocol::rpc(
            br#"{"jsonrpc":"2.0","method":"tools/list","id":1}"#,
            500,
            &dispatch,
        )
        .await;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let list: Value = serde_json::from_slice(&body).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert!(!tools.iter().any(|tool| tool["name"] == retired_tool));

        let args = json!({"environment":"sandbox","service":"demo-worker","keyword":"sample"});
        let reply = db_call(retired_tool, args, dispatch).await;
        assert_eq!(reply["error"]["code"], -32602);
    });
}

#[test]
fn sqlpad_calls_use_approved_shapes_and_a_separate_timeout() {
    sqlpad_test_runtime().block_on(async {
    for (name, args) in [
        ("prod_db_describe_table", json!({"table":"orders"})),
        ("prod_db_describe_table", json!({"table":"orders","connectionId":"db-2"})),
        ("prod_db_query_readonly", json!({"table":"orders","columns":["id"],"connectionId":"db-2"})),
        ("prod_db_query_readonly", json!({"table":"orders", "groupBy":["status"]})),
        ("prod_db_query_readonly", json!({"table":"orders", "aggregates":[{"fn":"count","alias":"n"}]})),
        ("prod_db_query_readonly", json!({"table":"orders", "groupBy":["region","status"], "columns":["status","region"], "aggregates":[{"fn":"sum","column":"amount","alias":"total"}]})),
        ("prod_db_query_readonly", json!({"table":"orders", "groupBy":(0..9).map(|n| format!("field_{n}")).collect::<Vec<_>>(), "aggregates":[{"fn":"count","column":"id","alias":"n"}]})),
        ("prod_db_query_readonly", json!({"table":"orders", "columns":(0..10).map(|n| format!("field_{n}")).collect::<Vec<_>>() })),
        ("prod_db_query_readonly", json!({"schema":"public", "table":"orders", "columns":["id"],"filter":{"column":"status","value":"待处理"},"limit":501})),
    ] {
        let reply = db_call(name, args.clone(), |tool, args| async move {
            Ok(json!({"tool":tool,"args":args}))
        }).await;
        assert_eq!(reply["result"]["isError"], false);
        let payload: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload, json!({"source":"sqlpad","environment":"production","tool":name,"args":args}));
        let began = tokio::time::Instant::now();
        let timed_out = db_call(name, args, |_, _| std::future::pending()).await;
        assert_eq!(began.elapsed(), Duration::from_secs(100));
        assert_eq!(timed_out["result"]["isError"], true);
        assert!(timed_out["result"]["content"][0]["text"].as_str().unwrap().contains("勿自动重试"));
    }
    });
}

#[test]
fn sqlpad_lists_only_public_connection_fields_and_rejects_arguments() {
    sqlpad_test_runtime().block_on(async {
        let tool = "prod_db_list_connections";
        for params in [json!({"name":tool}), json!({"name":tool,"arguments":{}})] {
            let msg = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params});
            let reply = protocol::rpc(&serde_json::to_vec(&msg).unwrap(), 500, &|name, args| async move {
                assert_eq!(name, tool);
                assert_eq!(args, json!({}));
                Ok(json!({"cookie":"private", "connections":[{"id":"one","name":"主库","isDefault":true,"driver":"private"},{"id":"two","name":"归档","isDefault":false}]}))
            }).await;
            let body: Value = serde_json::from_slice(&reply.into_body().collect().await.unwrap().to_bytes()).unwrap();
            let public: Value = serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(public, json!({"connections":[{"id":"one","name":"主库","isDefault":true},{"id":"two","name":"归档","isDefault":false}]}));
        }
        for args in [json!({"connectionId":"one"}), Value::Null, json!([])] {
            let reply = db_call(tool, args, |_, _| async { panic!("无效参数不得派发") }).await;
            assert_eq!(reply["error"]["code"], -32602);
        }
        let reply = db_call(tool, json!({}), |_, _| async { Ok(json!({"connections":[{"id":"private"}]})) }).await;
        assert_eq!(reply["error"]["code"], -32603);
        assert!(!reply.to_string().contains("private"));
        let reply = db_call(tool, json!({}), |_, _| async { Err("private".into()) }).await;
        assert_eq!(reply["result"]["isError"], true);
        assert!(!reply.to_string().contains("private"));
    });
}

#[test]
fn sqlpad_describe_transports_wide_schemas_within_response_capacity() {
    sqlpad_test_runtime().block_on(async {
        let rows: Vec<_> = (0..75)
            .map(|n| json!([format!("field_{n}"), "int"]))
            .collect();
        let args = json!({"table":"orders"});
        let reply = db_call("prod_db_describe_table", args.clone(), |_, _| async {
            Ok(json!({"rows":rows}))
        })
        .await;
        let payload: Value =
            serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["rows"], json!(rows));
        let reply = db_call("prod_db_describe_table", args, |_, _| async {
            Ok(json!({"rows":[["x".repeat(RESPONSE_LIMIT), "int"]]}))
        })
        .await;
        assert_eq!(reply["error"]["code"], -32603);
    });
}

#[test]
fn sqlpad_rejects_invalid_parameters_before_dispatch() {
    sqlpad_test_runtime().block_on(async {
        for (key, value) in [
            ("sql", json!("SELECT 1")),
            ("connectionId", Value::Null),
            ("connectionId", json!(" ")),
            ("connectionId", json!(42)),
            ("table", json!("public.orders")),
            ("schema", Value::Null),
            ("columns", json!([])),
            ("columns", json!(["*"])),
            ("columns", json!(["id", "ID"])),
            ("limit", json!(0)),
            ("limit", json!(-1)),
            ("limit", json!(1.5)),
            ("limit", json!("1")),
            ("filter", json!({"column":"id","value":"1","operator":"="})),
            ("filter", json!({"column":"id","value":1})),
            ("filter", json!({"value":"1"})),
            ("filter", json!({"column":"id","value":"名".repeat(43)})),
        ] {
            let mut args = json!({"table":"orders","columns":["id"]});
            args[key] = value;
            let reply = db_call("prod_db_query_readonly", args, |_, _| async {
                panic!("无效参数不得进入审批")
            })
            .await;
            assert_eq!(reply["error"]["code"], -32602, "{key}");
        }
        for mut args in [
            json!({"groupBy":[]}),
            json!({"groupBy":["status","STATUS"]}),
            json!({"groupBy":["orders.status"]}),
            json!({"groupBy":["status"], "columns":["id"]}),
            json!({"aggregates":[]}),
            json!({"aggregates":[{"fn":"sum","alias":"total"}]}),
            json!({"aggregates":[{"fn":"count","alias":"n"}],"columns":["id"]}),
            json!({"aggregates":[{"fn":"count","column":"*","alias":"n"}]}),
            json!({"aggregates":[{"fn":"median","column":"amount","alias":"m"}]}),
            json!({"aggregates":[{"fn":"count"}]}),
            json!({"aggregates":[{"fn":"count","alias":"order count"}]}),
            json!({"groupBy":(0..10).map(|n| format!("field_{n}")).collect::<Vec<_>>(), "aggregates":[{"fn":"count","alias":"n"}]}),
        ] {
            args["table"] = json!("orders");
            let reply = db_call("prod_db_query_readonly", args.clone(), |_, _| async {
                panic!("无效分组或聚合不得进入审批")
            }).await;
            assert_eq!(reply["error"]["code"], -32602, "{args}");
        }
        assert!(!valid_args(
            "prod_db_query_readonly",
            &json!({"table":"orders"})
        ));
        assert!(!valid_args(
            "prod_db_describe_table",
            &json!({"table":"orders","columns":["id"]})
        ));
        assert!(valid_args(
            "prod_db_query_readonly",
            &json!({"table":"orders","columns":["id"]})
        ));
    });
}

#[test]
fn sqlpad_callback_errors_expose_only_fixed_categories() {
    sqlpad_test_runtime().block_on(async {
        for (error, expected) in [
            ("用户已拒绝本次生产 SQLPad 请求", "桌面用户已拒绝审批"),
            ("SQLPad 审批已过期或取消", "审批已过期或取消"),
            ("已有生产 SQLPad 请求等待审批", "已有请求等待审批"),
            ("无法通知 SQLPad 审批窗口", "桌面审批不可用"),
        ] {
            let reply = db_call(
                "prod_db_describe_table",
                json!({"table":"orders"}),
                |_, _| async { Err(error.into()) },
            )
            .await;
            assert_eq!(reply["result"]["isError"], true);
            assert!(reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(expected));
        }
        for code in [
            "DB_INVALID",
            "DB_DRIVER",
            "DB_STALE",
            "DB_NO_CONNECTION",
            "DB_UNKNOWN",
            "DB_RESPONSE_LIMIT",
            "DB_INCOMPLETE",
            "DB_FORMAT",
            "AUTH_REQUIRED: 请重新登录生产 SQLPad",
            "DB_UNKNOWN: private detail",
        ] {
            let reply = db_call(
                "prod_db_describe_table",
                json!({"table":"orders"}),
                |_, _| async { Err(code.to_owned()) },
            )
            .await;
            assert_eq!(reply["result"]["isError"], true);
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("生产环境 · SQLPad"));
            if code == "DB_NO_CONNECTION" {
                assert!(text.contains("prod_db_list_connections") && text.contains("默认连接"));
            }
            if code.contains("private") {
                assert!(!text.contains("private") && !text.contains("DB_UNKNOWN"));
            } else {
                assert!(text.contains(code.split(':').next().unwrap()));
            }
        }
    });
}

const CALL: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"resolve_log_target","arguments":{"repositoryPath":"sample"}}}"#;

#[test]
fn enforces_request_response_and_rate_limits() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let server = start_log_mcp(true, 0, |_, _| async {
            Ok(json!("x".repeat(RESPONSE_LIMIT)))
        })
        .await
        .unwrap()
        .unwrap();
        let (_, result) = request(&server, "", CALL).await;
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap()["error"]["code"],
            -32603
        );
        assert!(result.len() <= RESPONSE_LIMIT);
        assert_eq!(
            request_with_length(&server, "", "", REQUEST_LIMIT + 1)
                .await
                .0,
            413
        );
        for _ in 2..PER_MINUTE {
            assert_eq!(request(&server, "", "{}").await.0, 200);
        }
        assert_eq!(request(&server, "", "{}").await.0, 429);
        let addr = server.addr;
        server.shutdown().await;
        assert!(tokio::net::TcpStream::connect(addr).await.is_err());
    });
}

#[test]
fn dispatch_timeout_is_bounded() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(async {
            let began = tokio::time::Instant::now();
            let reply = protocol::rpc(CALL.as_bytes(), 500, &|_, _| std::future::pending()).await;
            let body = reply.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap()["result"]["isError"],
                true
            );
            assert_eq!(began.elapsed(), TOOL_TIMEOUT);
        });
}

#[test]
fn concurrent_calls_do_not_exceed_connection_budget() {
    use tokio::sync::{mpsc, Semaphore};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (entered, mut observed) = mpsc::channel(CONCURRENCY + 1);
        let gate = Arc::new(Semaphore::new(0));
        let blocked = gate.clone();
        let server = Arc::new(
            start_log_mcp(true, 0, move |_, _| {
                let entered = entered.clone();
                let blocked = blocked.clone();
                async move {
                    entered.send(()).await.unwrap();
                    blocked.acquire().await.unwrap().forget();
                    Ok(Value::Null)
                }
            })
            .await
            .unwrap()
            .unwrap(),
        );
        let mut calls = JoinSet::new();
        for _ in 0..=CONCURRENCY {
            let server = server.clone();
            calls.spawn(async move { request(&server, "", CALL).await });
        }
        for _ in 0..CONCURRENCY {
            tokio::time::timeout(Duration::from_secs(3), observed.recv())
                .await
                .unwrap()
                .unwrap();
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(50), observed.recv())
                .await
                .is_err()
        );
        gate.add_permits(CONCURRENCY + 1);
        while let Some(done) = calls.join_next().await {
            assert_eq!(done.unwrap().0, 200);
        }
        assert_eq!(observed.recv().await, Some(()));
    });
}

#[test]
fn callback_errors_only_expose_known_categories() {
    for (error, expected) in [
        (
            "SessionExpired: SCM 会话已过期，请重新登录",
            "日志 SCM 登录已失效，请在设置中重新登录",
        ),
        (
            crate::scm::SESSION_RESTORED,
            "已自动重新登录日志 SCM，本次请求未重放；请重新发起日志查询",
        ),
        (
            "模块不在当前已保存的后端仓库映射内",
            "未找到已配置的仓库或目标映射",
        ),
        (
            "InvalidInput: 关键词必须是 1–128 字节的非空白字面文本，不能包含控制字符",
            "关键词不符合查询规则",
        ),
        (
            "Protocol: SCM 日志响应格式或目标不匹配",
            "SCM 响应结构或目标不匹配",
        ),
        (
            "Network: SCM 返回 HTTP 403",
            "SCM 返回 HTTP 403，请核对访问权限或服务状态",
        ),
        (
            "ScmBusiness: -7",
            "SCM 拒绝请求（业务码 -7），请核对桌面登录账号的生产日志权限",
        ),
        ("ScmBusiness: 42 private detail", "日志工具调用失败"),
        (
            "Network: SCM 返回 HTTP 502 private detail",
            "日志工具调用失败",
        ),
        ("Protocol: private detail", "日志工具调用失败"),
    ] {
        assert_eq!(protocol::public_error(error), expected);
    }
}

#[test]
fn project_tools_route_to_the_selected_channel_and_allow_time_for_approval() {
    let input = json!({"name":"项目","branchSuffix":"","projectType":"t","user":"u","details":"","modules":[]});
    sqlpad_test_runtime().block_on(async {
        for (name, args, source, environment, timeout) in [
            ("scm_project_modules",json!({"projectId":"1"}),"scm-project","project",25),
            ("scm_project_options",json!({}),"scm-project","project",25),
            ("scm_project_options",json!({"projectId":"1"}),"scm-project","project",25),
            ("scm_create_project",json!({"input":input}),"scm-project","project",150),
            ("scm_update_project",json!({"projectId":"1","changes":{"details":""},"revision":"a".repeat(64)}),"scm-project","project",150),
            ("scm_remove_project_module",json!({"projectId":"1","moduleId":"2","revision":"a".repeat(64)}),"scm-project","project",150),
            ("backend_git_prepare",json!({"projectName":"项目","operation":"merge","repositoryIds":["one"],"push":true,"keepTestPom":true}),"backend-git","local",150),
            ("backend_git_execute",json!({"projectName":"项目","planId":"p"}),"backend-git","local",150),
            ("backend_git_state",json!({"projectName":"项目","planId":"p"}),"backend-git","local",25),
            ("backend_git_pom_conflicts",json!({"projectName":"项目","planId":"p","repositoryId":"r"}),"backend-git","local",25),
            ("backend_git_resolve_pom",json!({"projectName":"项目","planId":"p","repositoryId":"r","revision":"a".repeat(64),"choices":[{"path":"app/pom.xml","line":10,"side":"test"}]}),"backend-git","local",150),
            ("scm_deploy_prepare",json!({"projectId":"9081","batches":[[{"moduleName":"job","action":"compile-release"}]]}),"scm-project","project",25),
            ("scm_deploy_execute",json!({"planId":"p"}),"scm-project","project",150),
            ("scm_deploy_status",json!({"taskId":"t"}),"scm-project","project",25),
            ("scm_export_task_log",json!({"taskId":"t","moduleName":"job","stage":"release"}),"scm-project","project",25),
        ] {
            let reply = db_call(name,args.clone(),|tool,args| async move { Ok(json!({"tool":tool,"args":args})) }).await;
            let result:Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(result,json!({"source":source,"environment":environment,"tool":name,"args":args}));
            let began = tokio::time::Instant::now();
            let reply = db_call(name,args.clone(),|_,_| std::future::pending()).await;
            assert_eq!(began.elapsed(),Duration::from_secs(timeout));
            assert_eq!(reply["result"]["isError"],true);
            if timeout == 150 { assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("勿自动重试")); }
            let mut extra = args;
            extra["approved"] = json!(true);
            let reply = db_call(name,extra,|_,_| async {panic!("未知字段不得派发")}).await;
            assert_eq!(reply["error"]["code"],-32602);
        }
    });
}

#[test]
fn project_modules_only_exposes_its_mapping_mismatch() {
    let mismatch = "Parse: SCM 模块名称与仓库 ID 映射不一致：api (12, 34)";
    let modules = "scm_project_modules";
    let redacted = "项目 SCM｜读取模块失败，请检查项目 SCM 登录和访问权限";
    sqlpad_test_runtime().block_on(async {
        for (tool, error, expected) in [
            (
                modules,
                mismatch,
                "项目 SCM｜Parse: SCM 模块名称与仓库 ID 映射不一致：api (12, 34)",
            ),
            (modules, "Parse: private detail", redacted),
            (
                modules,
                "private: Parse: SCM 模块名称与仓库 ID 映射不一致：api",
                redacted,
            ),
            (
                "scm_project_options",
                mismatch,
                "项目 SCM｜读取表单失败，请检查项目 SCM 登录和权限",
            ),
        ] {
            let reply = db_call(tool, json!({"projectId":"1"}), |_, _| async {
                Err(error.into())
            })
            .await;
            assert_eq!(reply["result"]["isError"], true);
            assert_eq!(reply["result"]["content"][0]["text"], expected);
        }
    });
}

#[test]
fn project_write_errors_only_report_known_outcomes() {
    let args = json!({"projectId":"1","moduleId":"2","revision":"a".repeat(64)});
    sqlpad_test_runtime().block_on(async {
        for (error, expected) in [
            ("项目 SCM 会话已变更，请重新发起操作", "重新核对后再发起操作"),
            ("Conflict: 项目已变化，请重新读取编辑选项", "重新读取表单"),
            ("SCM unknown private detail", "勿自动重试"),
        ] {
            let reply = db_call("scm_remove_project_module", args.clone(), |_, _| async {
                Err(error.into())
            })
            .await;
            assert_eq!(reply["result"]["isError"], true);
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(expected) && !text.contains("private"));
        }
    });
}

#[test]
fn update_reports_partial_and_unknown_results_without_leaking_upstream_errors() {
    let args = json!({"projectId":"1","addModuleIds":["7"],"removeModuleIds":["8","9"],"revision":"a".repeat(64)});
    sqlpad_test_runtime().block_on(async {
        for (error, label) in [
            ("PartialUpdate: private", "部分变更已生效"),
            ("PartialUpdate:1", "已关联模块 7；已解除模块 8"),
            ("UnknownOutcome: private", "写入结果未知"),
        ] {
            let reply = db_call("scm_update_project", args.clone(), |_, _| async {
                Err(error.into())
            })
            .await;
            assert_eq!(reply["result"]["isError"], true);
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(
                text.contains(label) && text.contains("勿自动重试") && !text.contains("private")
            );
        }
    });
}

#[test]
fn project_update_accepts_only_explicit_deltas() {
    let valid = |delta: Value| {
        let mut args = json!({"projectId":"1", "revision":"a".repeat(64)});
        args.as_object_mut()
            .unwrap()
            .extend(delta.as_object().unwrap().clone());
        valid_args("scm_update_project", &args)
    };
    for delta in [
        json!({"changes":{"name":"新名","details":"","projectType":"1","branchSuffix":"","user":"a","authors":["a","b"]}}),
        json!({"addModuleIds":["7"]}),
        json!({"removeModuleIds":["8"]}),
        json!({"changes":{"details":"说明"},"addModuleIds":["7"],"removeModuleIds":["8"]}),
    ] {
        assert!(valid(delta.clone()), "{delta}");
    }
    for delta in [
        json!({}),
        json!({"changes":{}}),
        json!({"changes":{"name":null}}),
        json!({"changes":{"user":"a","authors":["b"]}}),
        json!({"changes":{"modules":["7"]}}),
        json!({"addModuleIds":[]}),
        json!({"removeModuleIds":["8","8"]}),
        json!({"addModuleIds":["7"],"removeModuleIds":["7"]}),
        json!({"addModuleIds":["bad"]}),
        json!({"addModuleIds":["7"],"revision":"short"}),
        json!({"input":{},"authors":["a"]}),
    ] {
        assert!(!valid(delta.clone()), "{delta}");
    }
}

#[test]
fn project_tools_reject_invalid_forms_and_git_scope() {
    let input = json!({"name":"项目","branchSuffix":"","projectType":"t","user":"u","details":"","modules":[]});
    for (key, value) in [
        ("name", json!(" ")),
        ("details", json!("字".repeat(4097))),
        ("branchSuffix", json!("/")),
        ("modules", json!([7])),
        ("modules", json!(["m", "m"])),
        (
            "modules",
            json!((0..129).map(|i| i.to_string()).collect::<Vec<_>>()),
        ),
        ("author", json!("other")),
    ] {
        let mut changed = input.clone();
        changed[key] = value;
        assert!(
            !valid_args("scm_create_project", &json!({"input":changed})),
            "{key}"
        );
    }
    for id in [json!(null), json!("../target"), json!("1".repeat(21))] {
        assert!(!valid_args("scm_project_options", &json!({"projectId":id})));
        assert!(!valid_args("scm_project_modules", &json!({"projectId":id})));
    }
    for args in [
        json!({"operation":"merge"}),
        json!({"projectName":" ","operation":"merge"}),
        json!({"projectName":"p","operation":"shell"}),
        json!({"projectName":"p","operation":"merge","scmProjectId":"1"}),
        json!({"projectName":"p","operation":"switch-test","keepTestPom":true}),
        json!({"projectName":"p","operation":"push-dev"}),
        json!({"projectName":"p","operation":"pull-current","push":true}),
        json!({"projectName":"p","operation":"merge","repositoryIds":[]}),
    ] {
        assert!(!valid_args("backend_git_prepare", &args));
    }
    for (key, value) in [
        ("moduleId", json!("../2")),
        ("revision", json!("")),
        ("mode", json!("other")),
    ] {
        let mut args = json!({"projectId":"1","moduleId":"2","revision":"a".repeat(64)});
        args[key] = value;
        assert!(!valid_args("scm_remove_project_module", &args));
    }
    for name in ["backend_git_execute", "backend_git_state"] {
        assert!(!valid_args(name, &json!({"planId":"p"})));
    }
}

#[test]
fn pom_tools_reject_unscoped_or_invalid_choices() {
    let query = json!({"projectName":"项目","planId":"p","repositoryId":"r"});
    assert!(valid_args("backend_git_pom_conflicts", &query));
    let mut args = query.clone();
    args["revision"] = json!("a".repeat(64));
    args["choices"] = json!([{"path":"app/pom.xml","line":10,"side":"test"}]);
    assert!(valid_args("backend_git_resolve_pom", &args));
    assert!(!valid_args("backend_git_pom_conflicts", &args));
    for (field, value) in [
        ("revision", json!("A".repeat(64))),
        ("push", json!(true)),
        ("repositoryId", json!("")),
        (
            "choices",
            json!([{"path":"../pom.xml","line":1,"side":"test"}]),
        ),
        (
            "choices",
            json!([{"path":"pom.xml","line":0,"side":"test"}]),
        ),
        (
            "choices",
            json!([{"path":"pom.xml","line":1,"side":"custom"}]),
        ),
        (
            "choices",
            json!([{"path":"pom.xml","line":1,"side":"test"},{"path":"pom.xml","line":1,"side":"development"}]),
        ),
    ] {
        let mut invalid = args.clone();
        invalid[field] = value;
        assert!(
            !valid_args("backend_git_resolve_pom", &invalid),
            "{invalid}"
        );
    }
}

#[test]
fn mysql_catalog_documents_optional_database_selection() {
    let catalog = serde_json::to_value(tool_catalog(500)).unwrap();
    let tools = catalog.as_array().unwrap();
    for (name, required) in [
        ("mysql_list_connections", json!([])),
        ("mysql_list_tables", json!(["connectionId"])),
        ("mysql_describe_table", json!(["connectionId", "table"])),
        ("mysql_execute", json!(["connectionId", "sql"])),
    ] {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        let schema = &tool["inputSchema"];
        assert_eq!(schema["required"], required);
        assert_eq!(schema["additionalProperties"], false);
        if name == "mysql_list_connections" {
            assert_eq!(schema["properties"], json!({}));
            assert!(tool["description"].as_str().unwrap().contains("databases"));
        } else {
            let database = &schema["properties"]["database"];
            assert_eq!(database["type"], "string");
            assert_eq!(database["pattern"], r"\S");
            assert!(database.get("default").is_none());
            assert!(database["description"].as_str().unwrap().contains("必须"));
            assert!(tool["example"].as_str().unwrap().contains("database"));
        }
    }
}

#[test]
fn mysql_rejects_invalid_arguments_before_dispatch() {
    sqlpad_test_runtime().block_on(async {
        for (name, args) in [
            ("mysql_list_connections", json!({"unexpected":true})),
            ("mysql_list_connections", Value::Null),
            ("mysql_list_tables", json!({})),
            ("mysql_list_tables", json!({"connectionId":123})),
            (
                "mysql_describe_table",
                json!({"connectionId":"db","table":" "}),
            ),
            ("mysql_execute", json!({"connectionId":"db","sql":null})),
            (
                "mysql_execute",
                json!({"connectionId":"db","sql":"SELECT 1","approved":true}),
            ),
            ("mysql_other", json!({})),
            ("mysql_list_connections", json!({"database":"sales"})),
        ] {
            let reply = db_call(name, args, |_, _| async {
                panic!("invalid mysql dispatch")
            })
            .await;
            assert_eq!(reply["error"]["code"], -32602);
        }
        for (name, base) in [
            ("mysql_list_tables", json!({"connectionId":"db"})),
            (
                "mysql_describe_table",
                json!({"connectionId":"db","table":"orders"}),
            ),
            (
                "mysql_execute",
                json!({"connectionId":"db","sql":"SELECT 1"}),
            ),
        ] {
            for database in [
                json!(""),
                json!("　 "),
                json!(17),
                json!(["sales"]),
                Value::Null,
                json!("a\0b"),
                json!("库".repeat(86)),
            ] {
                let mut args = base.clone();
                args["database"] = database;
                let reply = db_call(name, args, |_, _| async {
                    panic!("invalid database dispatch")
                })
                .await;
                assert_eq!(reply["error"]["code"], -32602);
            }
        }
    });
}

#[test]
fn mysql_database_selection_errors_reach_client_without_details() {
    sqlpad_test_runtime().block_on(async {
        for (args, err, expected) in [
            (
                json!({"connectionId":"db","sql":"SELECT 1"}),
                "多库连接必须指定 database",
                "多库连接必须指定 database",
            ),
            (
                json!({"connectionId":"db","sql":"SELECT 1","database":"private_database"}),
                "database 不在此连接已选库中",
                "database 不在此连接已选库中",
            ),
            (
                json!({"connectionId":"db","sql":"SELECT 1","database":"private_database"}),
                "database 不在此连接已选库中: private_database",
                "勿自动重试",
            ),
        ] {
            let reply = db_call("mysql_execute", args.clone(), |_, forwarded| {
                assert_eq!(forwarded, args);
                std::future::ready(Err(err.into()))
            })
            .await;
            assert_eq!(reply["result"]["isError"], true);
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(expected) && !text.contains("private_database"));
        }
    });
}

#[test]
fn mysql_execute_dispatches_once_and_redacts_driver_errors() {
    sqlpad_test_runtime().block_on(async {
        let args = json!({"connectionId":"db","sql":"UPDATE t SET n=n+1"});
        for (error, expected) in [
            ("连接未启用", "核对 connectionId"),
            ("连接不存在", "核对 connectionId"),
            (
                "只允许单条 SELECT、INSERT、UPDATE 或 DELETE；不支持注释、反斜杠转义或文件操作",
                "只允许单条 SELECT",
            ),
            ("MySQL 结果超过大小限制，请缩小查询范围", "缩小查询范围"),
            ("MySQL 连接超时", "执行状态未知，请勿自动重试"),
            (
                "MySQL 操作超时；写操作结果未知，请勿直接重试",
                "执行状态未知，请勿自动重试",
            ),
            (
                "MySQL 写入未收到可靠确认，结果未知；请查询数据，不要直接重试",
                "写入结果未知，请先查询数据确认，勿自动重试",
            ),
            ("MYSQL_HISTORY_START", "未执行数据库操作"),
            (
                "MySQL 连接缺少本次会话密码，请重新输入密码或显式选择空密码",
                "勾选「在此设备记住密码」并保存连接，未执行数据库操作",
            ),
            (
                "MCP 服务已停用；已提交的写入请先核对结果",
                "调用已中断，执行状态未知",
            ),
            ("连接不存在: private driver detail", "勿自动重试"),
        ] {
            let calls = std::cell::Cell::new(0);
            let reply = db_call("mysql_execute", args.clone(), |_, _| {
                calls.set(calls.get() + 1);
                std::future::ready(Err(error.into()))
            })
            .await;
            assert_eq!(reply["result"]["isError"], true);
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(expected) && !text.contains("private"));
            assert_eq!(calls.get(), 1);
        }

        let calls = std::cell::Cell::new(0);
        let began = tokio::time::Instant::now();
        let reply = db_call("mysql_execute", args, |_, _| {
            calls.set(calls.get() + 1);
            std::future::pending()
        })
        .await;
        assert_eq!(calls.get(), 1);
        assert_eq!(began.elapsed(), Duration::from_secs(100));
        assert_eq!(reply["result"]["isError"], true);
        assert!(reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("执行状态未知，请勿自动重试"));
    });
}
