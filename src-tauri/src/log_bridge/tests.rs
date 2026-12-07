use super::*;
use crate::log_mcp::start_log_mcp;
use serde_json::{json, Value};
use std::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[derive(Default)]
struct Memory(Mutex<Option<String>>);
impl Store for Memory {
    fn save(&self, value: &Record) -> Result<()> {
        *self.0.lock().unwrap() = Some(serde_json::to_string(value).unwrap());
        Ok(())
    }
    fn load(&self) -> Result<Record> {
        self.0
            .lock()
            .unwrap()
            .as_deref()
            .map(|s| serde_json::from_str(s).unwrap())
            .ok_or_else(|| OFFLINE.into())
    }
    fn clear(&self) -> Result<()> {
        self.0.lock().unwrap().take();
        Ok(())
    }
}

#[test]
fn jsonl_and_notifications_use_only_mock_credentials() {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
    let server = start_log_mcp(true, 0, |_, _| async { Ok(Value::Null) }).await.unwrap().unwrap();
    let store = Memory::default();
    store.save(&Record::from_server(&server)).unwrap();
    let result = tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        let input = b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\r\n";
        relay(&store, &input[..], &mut out).unwrap();
        store.clear().unwrap();
        assert!(relay(&store, &input[..], &mut out).is_err());
        out
    }).await.unwrap();
    assert_eq!(result.iter().filter(|x| **x == b'\n').count(), 1);
    assert_eq!(serde_json::from_slice::<Value>(&result).unwrap(), json!({"jsonrpc":"2.0","id":1,"result":{}}));
    server.shutdown().await;
    });
}

#[test]
fn reused_port_gets_neither_bearer_nor_request() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let server = start_log_mcp(true, 0, |_, _| async { Ok(Value::Null) })
                .await
                .unwrap()
                .unwrap();
            let record = Record::from_server(&server);
            server.shutdown().await;
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, record.port))
                .await
                .unwrap();
            let receiver = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut peer = BufReader::new(socket);
                let mut wire = String::new();
                while !wire.ends_with("\r\n\r\n") {
                    assert_ne!(peer.read_line(&mut wire).await.unwrap(), 0);
                }
                peer.get_mut()
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\n\r\n00000000000000000000000000000000")
                    .await
                    .unwrap();
                peer.read_to_string(&mut wire).await.unwrap();
                wire
            });
            assert!(forward(&record, b"private request".to_vec()).await.is_err());
            let wire = tokio::time::timeout(Duration::from_secs(3), receiver)
                .await
                .unwrap()
                .unwrap();
            for secret in [
                &record.token[..],
                &record.identity.marker,
                "private request",
                "authorization:",
            ] {
                assert!(!wire.to_ascii_lowercase().contains(secret));
            }
        });
}

#[test]
fn mysql_calls_cross_the_authenticated_bridge_with_unchanged_arguments() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            // 用替身模拟 mysql_direct::call 的契约，不连接数据库。
            let connections = json!([
                {"id":"db","name":"Single","database":"sales","databases":["sales"]},
                {"id":"multi","name":"Multi","databases":["sales"," reporting"]}
            ]);
            let mock_connections = connections.clone();
            let server = start_log_mcp(true, 0, move |tool, args| {
                let mock_connections = mock_connections.clone();
                async move {
                    if tool == "mysql_list_connections" {
                        assert_eq!(args, json!({}));
                        return Ok(json!({"connections":mock_connections}));
                    }
                    let database = args["database"].as_str().unwrap_or("sales");
                    Ok(json!({"tool":tool,"args":args,"database":database}))
                }
            }).await.unwrap().unwrap();
            let record = Record::from_server(&server);
            for (name, args, database) in [
                ("mysql_list_connections", None, None),
                ("mysql_list_connections", Some(json!({})), None),
                ("mysql_list_tables", Some(json!({"connectionId":"db"})), Some("sales")),
                ("mysql_list_tables", Some(json!({"connectionId":"multi","database":" reporting"})), Some(" reporting")),
                ("mysql_describe_table", Some(json!({"connectionId":"db","table":"orders"})), Some("sales")),
                ("mysql_describe_table", Some(json!({"connectionId":"multi","database":" reporting","table":"orders"})), Some(" reporting")),
                ("mysql_execute", Some(json!({"connectionId":"db","sql":"SELECT 1"})), Some("sales")),
                ("mysql_execute", Some(json!({"connectionId":"db","sql":"INSERT INTO t VALUES (1)"})), Some("sales")),
                ("mysql_execute", Some(json!({"connectionId":"multi","database":" reporting","sql":"INSERT INTO t VALUES (1)"})), Some(" reporting")),
            ] {
                let mut params = json!({"name":name});
                if let Some(args) = &args {
                    params["arguments"] = args.clone();
                }
                let msg = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params});
                let reply = forward(&record, serde_json::to_vec(&msg).unwrap()).await.unwrap().unwrap();
                assert_eq!(reply["result"]["isError"], false, "{name}: {reply}");
                let value: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(value["source"], "mysql-direct");
                assert_eq!(value["environment"], "configured");
                if let Some(database) = database {
                    assert_eq!(value["tool"], name);
                    assert_eq!(value["args"], args.unwrap());
                    assert_eq!(value["database"], database);
                } else {
                    assert_eq!(value["connections"], connections);
                }
            }
            server.shutdown().await;
        });
}
