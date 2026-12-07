use super::*;
use futures_util::TryStreamExt;
use sqlx::{
    mysql::{MySqlConnectOptions, MySqlDatabaseError, MySqlRow, MySqlSslMode},
    Column, Connection, Executor, MySqlConnection, Row, Statement, TypeInfo, ValueRef,
};
use std::time::Duration;
const SQL_ERR: &str =
    "只允许单条 SELECT、INSERT、UPDATE 或 DELETE；不支持注释、反斜杠转义或文件操作";
const DB_ERR: &str = "MySQL 执行失败，请检查权限、SQL 或字段类型";
const CONNECT_TIMEOUT: &str = "MySQL 连接超时";
const TEST_CONNECT_ERR: &str = "MySQL 连接失败，请检查服务器地址、端口和网络";
const TEST_TLS_ERR: &str = "MySQL TLS 握手失败，请检查服务器 TLS 配置、证书和主机名";
const SIZE_ERR: &str = "MySQL 结果超过大小限制，请缩小查询范围";
const MAX_ROWS: usize = 500;
const MAX_BYTES: usize = 512 * 1024;
const MAX_CELL: usize = 32 * 1024;

// 保守词法子集：反斜杠随 sql_mode 改变含义，直接拒绝；引号仅接受 SQL 标准双写。
// 实际执行另走 COM_STMT_PREPARE 的单语句协议，不使用支持多语句的文本查询。
pub(super) fn statement(sql: &str) -> R<bool> {
    let s = sql.trim().as_bytes();
    if s.is_empty()
        || s.len() > 32 * 1024
        || s.contains(&b'\\')
        || s.iter()
            .any(|&c| c < 32 && !matches!(c, b'\t' | b'\r' | b'\n'))
    {
        return Err(SQL_ERR.into());
    }
    let end = s
        .iter()
        .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        .unwrap_or(s.len());
    let first = &s[..end];
    let read = first.eq_ignore_ascii_case(b"select");
    if !read
        && ![b"insert".as_slice(), b"update", b"delete"]
            .iter()
            .any(|w| first.eq_ignore_ascii_case(w))
    {
        return Err(SQL_ERR.into());
    }
    let mut i = end;
    while i < s.len() {
        let b = s[i];
        match b {
            b'\'' | b'"' | b'`' => {
                i += 1;
                let content = i;
                loop {
                    if i == s.len() {
                        return Err(SQL_ERR.into());
                    }
                    let ch = s[i];
                    i += 1;
                    if ch == b {
                        if s.get(i) == Some(&b) {
                            i += 1
                        } else {
                            break;
                        }
                    }
                }
                if s[content..i - 1].eq_ignore_ascii_case(b"load_file")
                    && s[i..].iter().copied().find(|c| !c.is_ascii_whitespace()) == Some(b'(')
                {
                    return Err(SQL_ERR.into());
                }
            }
            b';' => {
                if s[i + 1..].iter().any(|b| !b.is_ascii_whitespace()) {
                    return Err(SQL_ERR.into());
                }
                break;
            }
            b'#' => return Err(SQL_ERR.into()),
            b'/' if s.get(i + 1) == Some(&b'*') => return Err(SQL_ERR.into()),
            b'-' if s.get(i + 1) == Some(&b'-') => return Err(SQL_ERR.into()),
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let start = i;
                i += 1;
                while i < s.len() && (s[i].is_ascii_alphanumeric() || s[i] == b'_') {
                    i += 1
                }
                let word = &s[start..i];
                if [
                    b"outfile".as_slice(),
                    b"dumpfile",
                    b"load_file",
                    b"returning",
                    b"procedure",
                ]
                .iter()
                .any(|w| word.eq_ignore_ascii_case(w))
                    || (read && word.eq_ignore_ascii_case(b"into"))
                {
                    return Err(SQL_ERR.into());
                }
            }
            _ => i += 1,
        }
    }
    Ok(read)
}
pub(super) fn connect_options(
    p: &Profile,
    password: &str,
    database: Option<&str>,
) -> MySqlConnectOptions {
    // 只按该连接的显式模式选择 TLS，不接受驱动默认降级；密码独立传入驱动。
    let ssl_mode = match p.tls_mode {
        store::TlsMode::VerifyIdentity => MySqlSslMode::VerifyIdentity,
        store::TlsMode::Required => MySqlSslMode::Required,
        store::TlsMode::Disabled => MySqlSslMode::Disabled,
    };
    let options = MySqlConnectOptions::new()
        .host(&p.host)
        .port(p.port)
        .username(&p.username)
        .password(password)
        .charset("utf8mb4")
        .ssl_mode(ssl_mode);
    match database {
        Some(database) => options.database(database),
        None => options,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error as IoError, ErrorKind};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    // 本地模拟 MySQL v10 握手，不宣告 CLIENT_SSL。
    const GREETING: &[u8] = b"\x0a8.0.0\0\x01\0\0\0abcdefgh\0\
        \x09\x82\x2d\x02\0\x08\0\x15\0\0\0\0\0\0\0\0\0\0\
        ijklmnopqrst\0mysql_native_password\0";

    fn append_packet(bytes: &mut Vec<u8>, seq: u8, data: &[u8]) {
        let len = (data.len() as u32).to_le_bytes();
        bytes.extend_from_slice(&[len[0], len[1], len[2], seq]);
        bytes.extend_from_slice(data);
    }

    async fn read_packet(stream: &mut TcpStream, seq: u8) -> Vec<u8> {
        let mut header = [0; 4];
        stream.read_exact(&mut header).await.unwrap();
        assert_eq!(header[3], seq);
        header[3] = 0;
        let mut data = vec![0; u32::from_le_bytes(header) as usize];
        stream.read_exact(&mut data).await.unwrap();
        data
    }

    async fn mock_database_discovery(names: Vec<String>, selection: Value) -> R<Value> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut response = Vec::new();
            append_packet(&mut response, 0, GREETING);
            stream.write_all(&response).await.unwrap();
            let auth = read_packet(&mut stream, 1).await;
            assert_eq!(auth[0] & 0x08, 0, "不发送 CLIENT_CONNECT_WITH_DB");
            assert!(auth[32..].starts_with(b"test_user\0"));
            const OK: &[u8] = b"\0\0\0\x02\0\0\0";
            response.clear();
            append_packet(&mut response, 2, OK);
            stream.write_all(&response).await.unwrap();
            assert!(read_packet(&mut stream, 0).await.starts_with(b"\x03SET "));
            response.clear();
            append_packet(&mut response, 1, OK);
            stream.write_all(&response).await.unwrap();
            assert_eq!(read_packet(&mut stream, 0).await, b"\x03SHOW DATABASES");
            response.clear();
            const COLUMN: &[u8] = b"\x03def\0\0\0\x08Database\0\x0c\x2d\0\0\x01\0\0\xfd\0\0\0\0\0";
            const EOF: &[u8] = b"\xfe\0\0\x02\0";
            append_packet(&mut response, 1, &[1]);
            append_packet(&mut response, 2, COLUMN);
            append_packet(&mut response, 3, EOF);
            let mut seq = 4u8;
            for name in names {
                let mut row = vec![name.len().try_into().unwrap()];
                row.extend_from_slice(name.as_bytes());
                append_packet(&mut response, seq, &row);
                seq = seq.wrapping_add(1);
            }
            append_packet(&mut response, seq, EOF);
            stream.write_all(&response).await.unwrap();
        });
        let input: Input = serde_json::from_value(json!({
            "name":"mock","host":"127.0.0.1","port":port,"username":"test_user",
            "databases":selection,"enabled":false,"tlsMode":"disabled"
        }))
        .unwrap();
        let profile = input.profile("mock-id".into(), true).unwrap();
        let result = test_connection(&profile, "").await;
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
        result
    }

    #[test]
    fn discovers_multiple_databases_without_a_default_and_rejects_overflow() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                for selection in [json!([]), json!(["stale"])] {
                    assert_eq!(
                        mock_database_discovery(vec!["App".into(), "业务库".into()], selection)
                            .await
                            .unwrap(),
                        json!({"databases":["App", "业务库"]})
                    );
                }
                let names: Vec<_> = (0..501).map(|i| format!("db{i}")).collect();
                assert_eq!(
                    mock_database_discovery(names.clone(), json!([]))
                        .await
                        .unwrap(),
                    json!({"databases": names})
                );
                let names = (0..=store::MAX_DISCOVERED_DATABASES)
                    .map(|i| format!("db{i}"))
                    .collect();
                assert_eq!(
                    mock_database_discovery(names, json!([])).await.unwrap_err(),
                    SIZE_ERR
                );
            });
    }

    #[test]
    fn connection_test_exposes_only_fixed_messages() {
        for (error, expected) in [
            (
                sqlx::Error::Tls("server does not support TLS".into()),
                "MySQL 服务器不支持 TLS",
            ),
            (
                sqlx::Error::Tls("server does not support TLS: private-host".into()),
                "MySQL TLS 握手失败，请检查服务器 TLS 配置、证书和主机名",
            ),
            (
                IoError::new(ErrorKind::InvalidData, "private-certificate").into(),
                "MySQL TLS 握手失败，请检查服务器 TLS 配置、证书和主机名",
            ),
            (
                IoError::new(ErrorKind::ConnectionRefused, "private-host:3306").into(),
                "MySQL 连接失败，请检查服务器地址、端口和网络",
            ),
            (
                sqlx::Error::Protocol("private-server-response".into()),
                "MySQL 连接失败，请检查服务器地址、端口和网络",
            ),
            (
                IoError::new(ErrorKind::TimedOut, "private-host:3306").into(),
                "MySQL 连接超时",
            ),
        ] {
            assert_eq!(test_connection_error(error), expected);
        }
        assert_eq!(CONNECT_TIMEOUT, "MySQL 连接超时");
    }

    #[test]
    fn only_disabled_reaches_auth_on_server_without_tls() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                for (mode, expected, enters_auth) in [
                    (None, "MySQL 服务器不支持 TLS", false),
                    (Some("required"), "MySQL 服务器不支持 TLS", false),
                    (Some("disabled"), "MySQL 认证失败，请检查用户名和密码", true),
                ] {
                    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                        .await
                        .unwrap();
                    let port = listener.local_addr().unwrap().port();
                    let server = tokio::spawn(async move {
                        let (mut stream, _) = listener.accept().await.unwrap();
                        stream.write_all(&[GREETING.len() as u8, 0, 0, 0]).await.unwrap();
                        stream.write_all(GREETING).await.unwrap();
                        let mut header = [0; 4];
                        if stream.read_exact(&mut header).await.is_err() {
                            return false;
                        }
                        assert_eq!(&header[1..], &[0, 0, 1]);
                        let mut response = vec![0; header[0] as usize];
                        stream.read_exact(&mut response).await.unwrap();
                        assert!(response[32..].starts_with(b"test_user\0"));
                        // 拒绝虚构的客户端；同时验证服务端原始错误不向调用方泄漏。
                        const AUTH_ERROR: &[u8] = b"\xff\x15\x04#28000private-server-response";
                        stream.write_all(&[AUTH_ERROR.len() as u8, 0, 0, 2]).await.unwrap();
                        stream.write_all(AUTH_ERROR).await.unwrap();
                        true
                    });
                    let mut draft = json!({"name":"mock","host":"127.0.0.1","port":port,"username":"test_user","database":"test_db","enabled":false});
                    if let Some(mode) = mode {
                        draft["tlsMode"] = json!(mode);
                    }
                    let input: Input = serde_json::from_value(draft).unwrap();
                    let profile = input.profile("mock-id".into(), false).unwrap();
                    assert_eq!(test_connection(&profile, "").await.unwrap_err(), expected, "{mode:?}");
                    assert_eq!(tokio::time::timeout(Duration::from_secs(2), server).await.unwrap().unwrap(), enters_auth);
                }
            });
    }

    #[test]
    fn connection_test_uses_mysql_error_numbers() {
        assert_eq!(
            mysql_test_error(Some(1045)),
            "MySQL 认证失败，请检查用户名和密码"
        );
        assert_eq!(
            mysql_test_error(Some(1049)),
            "MySQL 数据库不存在，请检查数据库名称"
        );
        for number in [Some(1044), Some(1105), None] {
            assert_eq!(
                mysql_test_error(number),
                "MySQL 连接失败，请检查服务器地址、端口和网络"
            );
        }
    }
}

fn connection_error(error: sqlx::Error) -> &'static str {
    // rustls 的握手校验错误也可能由 SQLx 封装为 InvalidData。
    match error {
        sqlx::Error::Tls(_) => "MySQL TLS 连接失败，请检查服务器 TLS 配置和证书",
        sqlx::Error::Io(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            "MySQL TLS 握手或协议校验失败，请检查服务器 TLS 配置、证书和主机名"
        }
        _ => "MySQL 连接失败，请检查地址、凭据和 TLS 配置",
    }
}

fn mysql_test_error(number: Option<u16>) -> &'static str {
    match number {
        Some(1045) => "MySQL 认证失败，请检查用户名和密码",
        Some(1049) => "MySQL 数据库不存在，请检查数据库名称",
        _ => TEST_CONNECT_ERR,
    }
}

fn test_connection_error(error: sqlx::Error) -> &'static str {
    use std::io::ErrorKind;

    // SQLx 0.8 在服务器未宣告 TLS 能力时返回这条固定消息。
    match error {
        sqlx::Error::Tls(error) if error.to_string() == "server does not support TLS" => {
            "MySQL 服务器不支持 TLS"
        }
        sqlx::Error::Tls(_) => TEST_TLS_ERR,
        sqlx::Error::Io(error) if error.kind() == ErrorKind::InvalidData => TEST_TLS_ERR,
        sqlx::Error::Io(error) if error.kind() == ErrorKind::TimedOut => CONNECT_TIMEOUT,
        // DatabaseError::code 返回 SQLSTATE，MySQL 数字错误码由 number 提供。
        sqlx::Error::Database(error) => mysql_test_error(
            error
                .try_downcast_ref::<MySqlDatabaseError>()
                .map(MySqlDatabaseError::number),
        ),
        _ => TEST_CONNECT_ERR,
    }
}

async fn connect_with_error(
    p: &Profile,
    password: &str,
    database: Option<&str>,
    message_for: fn(sqlx::Error) -> &'static str,
) -> R<MySqlConnection> {
    let opts = connect_options(p, password, database);
    tokio::time::timeout(Duration::from_secs(8), MySqlConnection::connect_with(&opts))
        .await
        .map_err(|_| CONNECT_TIMEOUT)?
        .map_err(|error| message_for(error).into())
}

pub(super) async fn connect(p: &Profile, password: &str, database: &str) -> R<MySqlConnection> {
    connect_with_error(p, password, Some(database), connection_error).await
}

pub(super) async fn test_connection(p: &Profile, password: &str) -> R<Value> {
    // 发现不依赖当前勾选项，也不查询任何业务表；MySQL 按账号权限返回可见库。
    let mut conn = connect_with_error(p, password, None, test_connection_error).await?;
    let databases = tokio::time::timeout(Duration::from_secs(8), discover_databases(&mut conn))
        .await
        .map_err(|_| "MySQL 查询数据库列表超时")??;
    Ok(json!({"databases":databases}))
}

async fn discover_databases(conn: &mut MySqlConnection) -> R<Vec<String>> {
    const DISCOVERY_ERR: &str = "MySQL 无法查询数据库列表，请检查账号权限";
    let mut rows = conn.fetch("SHOW DATABASES");
    let mut databases = Vec::new();
    while let Some(row) = rows.try_next().await.map_err(|_| DISCOVERY_ERR)? {
        let name: &str = row.try_get_unchecked(0).map_err(|_| DISCOVERY_ERR)?;
        // 数量和单项长度双重约束；超限时不把不完整列表交给选库界面。
        if databases.len() == store::MAX_DISCOVERED_DATABASES
            || name.len() > store::MAX_DATABASE_NAME_BYTES
        {
            return Err(SIZE_ERR.into());
        }
        if !store::valid_database_name(name) {
            return Err(DISCOVERY_ERR.into());
        }
        databases.push(name.to_owned());
    }
    Ok(databases)
}
fn cell(row: &MySqlRow, i: usize) -> R<Value> {
    let raw = row.try_get_raw(i).map_err(|_| DB_ERR)?;
    if raw.is_null() {
        // sqlx 将零日期也标为 NULL；原始值仍存在时显式保留区别。
        if row.try_get_unchecked::<&[u8], _>(i).is_ok() {
            return Ok(json!(if row.columns()[i].type_info().name() == "DATE" {
                "0000-00-00"
            } else {
                "0000-00-00 00:00:00"
            }));
        }
        return Ok(Value::Null);
    }
    macro_rules! get {
        ($ty:ty) => {
            row.try_get_unchecked::<$ty, _>(i).map_err(|_| DB_ERR)?
        };
    }
    let bytes = get!(&[u8]);
    if bytes.len() > MAX_CELL {
        return Err(SIZE_ERR.into());
    }
    let ty = row.columns()[i].type_info().name();
    Ok(match ty {
        "BOOLEAN" => {
            let n = get!(u8);
            match n {
                0 => json!(false),
                1 => json!(true),
                _ if <u8 as sqlx::Type<sqlx::MySql>>::compatible(row.columns()[i].type_info()) => {
                    json!(n)
                }
                _ => json!(get!(i8)),
            }
        }
        "BIGINT" => json!(get!(i64).to_string()),
        "BIGINT UNSIGNED" => json!(get!(u64).to_string()),
        "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" => json!(get!(i64)),
        "TINYINT UNSIGNED" | "SMALLINT UNSIGNED" | "MEDIUMINT UNSIGNED" | "INT UNSIGNED"
        | "YEAR" => json!(get!(u64)),
        "FLOAT" => json!(get!(f32)),
        "DOUBLE" => json!(get!(f64)),
        "DATE" => json!(get!(sqlx::types::chrono::NaiveDate).to_string()),
        "TIMESTAMP" | "DATETIME" => json!(get!(sqlx::types::chrono::NaiveDateTime).to_string()),
        "TIME" => json!(get!(sqlx::mysql::types::MySqlTime).to_string()),
        "BINARY" | "VARBINARY" | "TINYBLOB" | "BLOB" | "MEDIUMBLOB" | "LONGBLOB" | "BIT"
        | "GEOMETRY" => {
            const HEX: &[u8] = b"0123456789abcdef";
            let mut out = String::with_capacity(bytes.len() * 2);
            for b in bytes {
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 15) as usize] as char)
            }
            json!({"hex":out})
        }
        "JSON" | "DECIMAL" | "ENUM" | "SET" | "CHAR" | "VARCHAR" | "TEXT" | "TINYTEXT"
        | "MEDIUMTEXT" | "LONGTEXT" => json!(std::str::from_utf8(bytes).map_err(|_| DB_ERR)?),
        _ => return Err("不支持此 MySQL 列类型，请显式 CAST".into()),
    })
}
async fn rows(conn: &mut MySqlConnection, sql: &str, param: Option<&str>) -> R<Value> {
    let stmt = conn.prepare(sql).await.map_err(|_| DB_ERR)?;
    if stmt.columns().len() > 128 {
        return Err(SIZE_ERR.into());
    }
    let columns: Vec<_> = stmt
        .columns()
        .iter()
        .map(|c| json!({"name":c.name(),"type":c.type_info().name()}))
        .collect();
    let mut size = serde_json::to_vec(&columns).map_err(|_| DB_ERR)?.len() + 64;
    if size > MAX_BYTES {
        return Err(SIZE_ERR.into());
    }
    let mut query = stmt.query();
    if let Some(p) = param {
        query = query.bind(p)
    }
    let mut stream = query.fetch(conn);
    let mut rows = Vec::new();
    let mut truncated = false;
    while let Some(row) = stream.try_next().await.map_err(|_| DB_ERR)? {
        if rows.len() == MAX_ROWS {
            truncated = true;
            break;
        }
        let mut values = Vec::new();
        for i in 0..row.len() {
            let value = cell(&row, i)?;
            size += serde_json::to_vec(&value).map_err(|_| DB_ERR)?.len() + 1;
            if size > MAX_BYTES {
                return Err(SIZE_ERR.into());
            }
            values.push(value)
        }
        size += 2;
        rows.push(values)
    }
    Ok(json!({"columns":columns,"rows":rows,"truncated":truncated}))
}
pub(super) async fn run(conn: &mut MySqlConnection, name: &str, arg: &str) -> R<Value> {
    const TABLES: &str = "SELECT TABLE_NAME AS tableName, TABLE_TYPE AS tableType FROM information_schema.TABLES WHERE TABLE_SCHEMA=DATABASE() ORDER BY TABLE_NAME";
    const COLUMNS: &str = "SELECT COLUMN_NAME AS columnName, COLUMN_TYPE AS columnType, IS_NULLABLE AS isNullable, COLUMN_KEY AS columnKey, COLUMN_DEFAULT AS columnDefault, EXTRA AS extra FROM information_schema.COLUMNS WHERE TABLE_SCHEMA=DATABASE() AND TABLE_NAME=? ORDER BY ORDINAL_POSITION";
    match name {
        "mysql_list_tables" => rows(conn, TABLES, None).await,
        "mysql_describe_table" => rows(conn, COLUMNS, Some(arg)).await,
        "mysql_execute" if statement(arg)? => {
            // 独占短连接在返回后销毁，连同只读事务一起释放。
            conn.execute("START TRANSACTION READ ONLY")
                .await
                .map_err(|_| DB_ERR)?;
            rows(conn, arg, None).await
        }
        "mysql_execute" => {
            let result = sqlx::query(arg).execute(conn).await.map_err(|e| match e {
                sqlx::Error::Database(_) => DB_ERR,
                _ => "MySQL 写入未收到可靠确认，结果未知；请查询数据，不要直接重试",
            })?;
            Ok(
                json!({"affectedRows":result.rows_affected(), "lastInsertId":result.last_insert_id().to_string()}),
            )
        }
        _ => Err("未知 MySQL 工具".into()),
    }
}
