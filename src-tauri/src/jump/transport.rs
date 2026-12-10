use std::sync::{atomic::AtomicBool, Arc};

#[derive(Default)]
pub(super) struct SessionCache {
    #[cfg(unix)]
    inner: unix::Cache,
}

impl SessionCache {
    pub(super) fn clear(&self) {
        #[cfg(unix)]
        self.inner.clear();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct LogSample {
    pub(super) matched_lines: u64,
    pub(super) lines: Vec<String>,
    pub(super) truncated: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn search(
    cache: &SessionCache,
    host: &str,
    port: u16,
    user: &str,
    password: &str,
    legacy_rsa: bool,
    asset: &str,
    system_user: &str,
    restrict_log_root: bool,
    paths: &[String],
    keyword: &str,
    max_lines: usize,
    cancelled: Arc<AtomicBool>,
    on_command: impl FnOnce(&str),
) -> Result<LogSample, String> {
    #[cfg(unix)]
    return unix::search(
        &cache.inner,
        host,
        port,
        user,
        password,
        legacy_rsa,
        asset,
        system_user,
        restrict_log_root,
        paths,
        keyword,
        max_lines,
        cancelled,
        on_command,
    );
    #[cfg(not(unix))]
    {
        let _ = (
            cache,
            host,
            port,
            user,
            password,
            legacy_rsa,
            asset,
            system_user,
            restrict_log_root,
            paths,
            keyword,
            max_lines,
            cancelled,
            on_command,
        );
        Err("跳板机日志查询需要 Unix 和系统 OpenSSH。".into())
    }
}

#[cfg(unix)]
pub(super) fn assets(
    host: &str,
    port: u16,
    user: &str,
    password: &str,
    legacy_rsa: bool,
) -> Result<Vec<String>, String> {
    unix::assets(host, port, user, password, legacy_rsa)
}

#[cfg(not(unix))]
pub(super) fn assets(_: &str, _: u16, _: &str, _: &str, _: bool) -> Result<Vec<String>, String> {
    Err("跳板机日志查询需要 Unix 和系统 OpenSSH。".into())
}

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::{atomic::Ordering, Condvar, LazyLock, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;

    use super::{Arc, AtomicBool, LogSample};

    const SSH: &str = "/usr/bin/ssh";
    const SFTP: &str = "/usr/bin/sftp";
    const SESSION_TIMEOUT: Duration = Duration::from_secs(40);
    const SAMPLING_TIMEOUT: Duration = Duration::from_secs(85);
    const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
    const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
    const PROMPT_TIMEOUT: Duration = Duration::from_millis(350);
    const MAX_OUTPUT: usize = 256 * 1024;
    const MAX_COMMAND: usize = 4000;
    const SAMPLE_WRITE_CHUNK: usize = 256;
    const SAMPLE_WRITE_INTERVAL: Duration = Duration::from_millis(8);
    const PTY_CLOSED: libc::c_short = libc::POLLHUP | libc::POLLERR | libc::POLLNVAL;
    const MAX_FILES: usize = 48;
    const MAX_SAMPLE_LINES: usize = 100;
    const MAX_SAMPLE_LINE: usize = 2048;
    const MAX_SAMPLE_BYTES: usize = 32 * 1024;
    const CANCEL_POLL: Duration = Duration::from_millis(100);
    const CANCELLED_ERROR: &str = "跳板机日志采样已取消。";
    const SAMPLE_FILE_ERROR: &str =
        "至少一个指定日志文件不在允许范围内、不可读或读取失败，未返回部分采样。";
    const HANDSHAKE_ERROR: &str = "JumpHandshake";
    const TIMEOUT_ERROR: &str = "JumpTimeout";
    const SESSION_TIMEOUT_ERROR: &str = "JumpSessionTimeout";
    const SAMPLING_START_TIMEOUT_ERROR: &str = "JumpSamplingStartTimeout";
    const SAMPLING_TIMEOUT_ERROR: &str = "JumpSamplingTimeout";
    const AUTHENTICATION_ERROR: &str = "JumpAuthentication";
    const OUTPUT_LIMIT_ERROR: &str = "跳板机终端输出超过限制，已关闭连接。";
    const SFTP_ASSETS_ERROR: &str = "JumpSftpAssets";
    const OUTPUT_ERROR: &str = "跳板机返回了无法核对的响应。";
    const TARGET_ERROR: &str = "未能核对跳板机资产的主机名和系统用户，已停止。";

    fn identifier(value: &str, max: usize, extra: &[u8]) -> bool {
        !value.is_empty()
            && value.len() <= max
            && value.as_bytes()[0].is_ascii_alphanumeric()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
    }

    fn hostname(value: &str) -> bool {
        identifier(value, 253, b".-_")
            && !value.contains("..")
            && value
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_alphanumeric)
    }

    fn asset_host(asset: &str) -> Option<&str> {
        if hostname(asset) {
            return Some(asset);
        }
        if asset.len() > 384 {
            return None;
        }
        // SFTP 中保留组织后缀，绝不把不同组织中的同名主机合并。
        let (host, org) = asset.strip_suffix(')')?.split_once('(')?;
        let host = host.strip_suffix(' ').unwrap_or(host);
        (hostname(host)
            && !org.trim().is_empty()
            && org == org.trim()
            && org
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.')))
        .then_some(host)
    }

    fn openssh(
        host: &str,
        port: u16,
        user: &str,
        password: &str,
        legacy_rsa: bool,
        sftp: bool,
    ) -> Result<(Command, String), String> {
        let ipv6 = host.parse::<std::net::Ipv6Addr>().is_ok();
        if (!hostname(host) && !ipv6)
            || port == 0
            || !identifier(user, 128, b"._-@")
            || password.is_empty()
            || password.len() > 512
            || password.chars().any(char::is_control)
        {
            return Err("跳板机连接参数无效。".into());
        }
        let host = host.to_ascii_lowercase();
        let mut command = Command::new(if sftp { SFTP } else { SSH });
        if sftp {
            command.args(["-S", SSH, "-P"]);
        } else {
            command.args(["-tt", "-p"]);
        }
        command.arg(port.to_string()).args(["-F", "/dev/null"]);
        // 隔离用户的代理、转发和复用配置，同时使用 OpenSSH 默认的 known_hosts。
        for option in [
            "StrictHostKeyChecking=yes",
            "UpdateHostKeys=no",
            "VerifyHostKeyDNS=no",
            "ControlMaster=no",
            "ControlPath=none",
            "ForwardAgent=no",
            "ForwardX11=no",
            "ClearAllForwardings=yes",
            "PermitLocalCommand=no",
            "GSSAPIAuthentication=no",
            "PubkeyAuthentication=no",
            "KbdInteractiveAuthentication=yes",
            "PasswordAuthentication=yes",
            "PreferredAuthentications=password,keyboard-interactive",
            "NumberOfPasswordPrompts=1",
            "IdentityAgent=none",
            "ConnectTimeout=10",
            "ConnectionAttempts=1",
            "EscapeChar=none",
        ] {
            command.args(["-o", option]);
        }
        if legacy_rsa {
            command.args(["-o", "HostKeyAlgorithms=+ssh-rsa"]);
        }
        command
            .args(["-o", &format!("User={user}"), "--"])
            .arg(if sftp && ipv6 {
                format!("[{host}]")
            } else {
                host.clone()
            })
            .env("LC_ALL", "en_US.UTF-8")
            // 交互 Bash 需要终端光标能力，避免在宽 PTY 中重绘长输入时阻塞。
            .env("TERM", if sftp { "dumb" } else { "xterm" })
            .env_remove("SSH_ASKPASS")
            .env("SSH_ASKPASS_REQUIRE", "never")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY");
        Ok((command, format!("{user}@{host}'s password:")))
    }

    pub(super) fn assets(
        host: &str,
        port: u16,
        user: &str,
        password: &str,
        legacy_rsa: bool,
    ) -> Result<Vec<String>, String> {
        let (command, prompt) = openssh(host, port, user, password, legacy_rsa, true)?;
        list_assets(&mut Pty::spawn(command)?, &prompt, password)
    }

    fn list_assets(pty: &mut Pty, prompt: &str, password: &str) -> Result<Vec<String>, String> {
        authenticate(pty, prompt, password, "sftp>", true)?;
        pty.send_line("ls -1 /").map_err(|_| SFTP_ASSETS_ERROR)?;
        pty.receive(ReceivePhase::SftpAssets, |data| {
            if terminal_tail(data) == Some("sftp>") {
                parse_assets(data).map(Some)
            } else {
                Ok(None)
            }
        })
    }

    fn parse_assets(data: &[u8]) -> Result<Vec<String>, String> {
        let text = std::str::from_utf8(data).map_err(|_| SFTP_ASSETS_ERROR)?;
        let (lines, _) = text.rsplit_once('\n').unwrap_or(("", text));
        let mut names = Vec::new();
        // 去掉提示符所在行后，最后一个资产的 CR 可能不再与 LF 成对出现。
        let entries = lines
            .lines()
            .map(|line| line.strip_suffix('\r').unwrap_or(line));
        for (index, line) in entries.filter(|s| !s.is_empty()).enumerate() {
            if index == 0 && matches!(line, "ls -1 /" | "sftp> ls -1 /") {
                continue;
            }
            let name = line.strip_prefix('/').unwrap_or(line);
            if matches!(name, "." | "..") {
                continue;
            }
            if asset_host(name).is_none() {
                return Err(SFTP_ASSETS_ERROR.into());
            }
            names.push(name.to_owned());
        }
        names.sort_unstable();
        names.dedup();
        Ok(names)
    }

    #[derive(Clone)]
    struct SessionKey {
        host: String,
        port: u16,
        user: String,
        legacy_rsa: bool,
        asset: String,
        system_user: String,
        credential: [u8; 32],
    }

    impl SessionKey {
        fn new(
            host: &str,
            port: u16,
            user: &str,
            password: &str,
            legacy_rsa: bool,
            asset: &str,
            system_user: &str,
        ) -> Self {
            static PROCESS_KEY: LazyLock<[u8; 32]> = LazyLock::new(|| {
                let mut key = [0; 32];
                key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
                key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
                key
            });
            // 只保留使用进程随机密钥和固定长度摘要算出的凭据指纹。
            let credential = Sha256::new()
                .chain_update(*PROCESS_KEY)
                .chain_update(Sha256::digest(password.as_bytes()))
                .finalize()
                .into();
            Self {
                host: host.into(),
                port,
                user: user.into(),
                legacy_rsa,
                asset: asset.into(),
                system_user: system_user.into(),
                credential,
            }
        }
    }

    impl PartialEq for SessionKey {
        fn eq(&self, other: &Self) -> bool {
            self.host == other.host
                && self.port == other.port
                && self.user == other.user
                && self.legacy_rsa == other.legacy_rsa
                && self.asset == other.asset
                && self.system_user == other.system_user
                && bool::from(self.credential.ct_eq(&other.credential))
        }
    }

    #[derive(Default)]
    pub(super) struct Cache {
        idle: Arc<(Mutex<CacheState>, Condvar)>,
    }

    #[derive(Default)]
    struct CacheState {
        target: Option<SessionKey>,
        generation: u64,
        pty: Option<(Pty, Instant)>,
        timer_running: bool,
    }

    impl Cache {
        pub(super) fn clear(&self) {
            let (state, changed) = &*self.idle;
            let mut state = state.lock().unwrap();
            state.target = None;
            state.generation = state.generation.wrapping_add(1);
            let old = state.pty.take();
            changed.notify_one();
            drop(state);
            drop(old);
        }

        fn take(&self, key: &SessionKey) -> (u64, Option<Pty>) {
            let (state, changed) = &*self.idle;
            let mut state = state.lock().unwrap();
            let same_target = state.target.as_ref() == Some(key);
            if !same_target {
                state.target = Some(key.clone());
                state.generation = state.generation.wrapping_add(1);
            }
            let generation = state.generation;
            let cached = state.pty.take();
            changed.notify_one();
            drop(state);
            let pty = cached.and_then(|(pty, expires)| {
                (same_target && expires > Instant::now()).then_some(pty)
            });
            (generation, pty)
        }

        fn store(&self, generation: u64, mut pty: Pty, idle_timeout: Duration) {
            let (state, changed) = &*self.idle;
            let mut state = state.lock().unwrap();
            if state.generation != generation || pty.is_cancelled() {
                return;
            }
            // 请求结束时取消标志会被调用方置位。空闲会话不持有旧请求的状态。
            pty.cancelled = None;
            let old = state.pty.replace((pty, Instant::now() + idle_timeout));
            let start_timer = !state.timer_running;
            state.timer_running = true;
            changed.notify_one();
            drop(state);
            drop(old);
            if start_timer {
                let idle = Arc::clone(&self.idle);
                if thread::Builder::new()
                    .name("jump-idle-session".into())
                    .spawn(move || Self::expire_idle(&idle))
                    .is_err()
                {
                    let mut state = self.idle.0.lock().unwrap();
                    state.timer_running = false;
                    let old = state.pty.take();
                    drop(state);
                    drop(old);
                }
            }
        }

        fn expire_idle(idle: &(Mutex<CacheState>, Condvar)) {
            let (state, changed) = idle;
            let mut cache = state.lock().unwrap();
            loop {
                let Some((_, expires)) = cache.pty.as_ref() else {
                    cache.timer_running = false;
                    return;
                };
                let remaining = expires.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    let expired = cache.pty.take();
                    drop(cache);
                    // PTY 的子进程回收在锁外进行。
                    drop(expired);
                    cache = state.lock().unwrap();
                } else {
                    (cache, _) = changed.wait_timeout(cache, remaining).unwrap();
                }
            }
        }
    }

    impl Drop for Cache {
        fn drop(&mut self) {
            self.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn search(
        cache: &Cache,
        host: &str,
        port: u16,
        user: &str,
        password: &str,
        legacy_rsa: bool,
        asset: &str,
        system_user: &str,
        restrict_log_root: bool,
        paths: &[String],
        keyword: &str,
        max_lines: usize,
        cancelled: Arc<AtomicBool>,
        on_command: impl FnOnce(&str),
    ) -> Result<LogSample, String> {
        if cancelled.load(Ordering::Acquire) {
            return Err(CANCELLED_ERROR.into());
        }
        let marker = uuid::Uuid::new_v4().simple().to_string();
        let command_line = build_sample_command(
            asset,
            system_user,
            restrict_log_root,
            paths,
            keyword,
            max_lines,
            &marker,
        )?;
        let (command, prompt) = openssh(host, port, user, password, legacy_rsa, false)?;
        let key = SessionKey::new(host, port, user, password, legacy_rsa, asset, system_user);
        let request = SampleRequest {
            command_line: &command_line,
            marker: &marker,
            file_count: paths.len(),
            max_lines,
        };
        search_shell(
            cache,
            &key,
            cancelled,
            request,
            |cancelled| {
                let mut pty = Pty::spawn(command)?;
                pty.cancelled = Some(cancelled);
                open_shell(&mut pty, &prompt, password, asset, system_user)?;
                Ok(pty)
            },
            on_command,
        )
    }

    struct SampleRequest<'a> {
        command_line: &'a str,
        marker: &'a str,
        file_count: usize,
        max_lines: usize,
    }

    fn search_shell(
        cache: &Cache,
        key: &SessionKey,
        cancelled: Arc<AtomicBool>,
        request: SampleRequest<'_>,
        open: impl FnOnce(Arc<AtomicBool>) -> Result<Pty, String>,
        on_command: impl FnOnce(&str),
    ) -> Result<LogSample, String> {
        let (generation, cached) = cache.take(key);
        let reused = cached.and_then(|mut pty| {
            pty.cancelled = Some(Arc::clone(&cancelled));
            pty.output = 0;
            probe_shell(&mut pty, key).ok().map(|()| pty)
        });
        let mut pty = match reused {
            Some(pty) => pty,
            None if cancelled.load(Ordering::Acquire) => return Err(CANCELLED_ERROR.into()),
            None => open(cancelled)?,
        };
        if pty.is_cancelled() {
            return Err(CANCELLED_ERROR.into());
        }
        on_command(request.command_line);
        // 查询一旦尝试写入，任何错误都直接返回，避免重跑结果不明的命令。
        let (sample, tail) = sample_shell_with_timeout(
            &mut pty,
            request.command_line,
            request.marker,
            request.file_count,
            request.max_lines,
            SAMPLING_TIMEOUT,
        )?;
        let ready = wait_for_prompt(&mut pty, tail, key);
        if pty.is_cancelled() {
            return Err(CANCELLED_ERROR.into());
        }
        if ready {
            cache.store(generation, pty, IDLE_TIMEOUT);
        }
        Ok(sample)
    }

    fn probe_shell(pty: &mut Pty, key: &SessionKey) -> Result<(), String> {
        pty.deadline = Instant::now() + PROBE_TIMEOUT;
        pty.timeout_error = SESSION_TIMEOUT_ERROR;
        // 空闲期间有输出时舍弃连接，避免向已退回的菜单或占用 stdin 的进程发送命令。
        if !pty.is_quiet() {
            return Err(TARGET_ERROR.into());
        }
        let marker = uuid::Uuid::new_v4().simple().to_string();
        let probe = format!(
            "/bin/sh -c 'PATH=/usr/bin:/bin; export PATH; printf \"\\nDEV_DOCK_%s_READY %s %s\\n\" \
             \"$1\" \"$(command hostname)\" \"$(command id -un)\"' dev-dock {marker}"
        );
        pty.send_line(&probe)?;
        let prefix = format!("DEV_DOCK_{marker}_READY ");
        let mut offset = 0;
        let mut verified = false;
        pty.receive(ReceivePhase::Session, |data| {
            if !verified {
                for line in data[offset..].split_inclusive(|byte| *byte == b'\n') {
                    let Some(body) = line.strip_suffix(b"\n") else {
                        break;
                    };
                    offset += line.len();
                    let body = body.strip_suffix(b"\r").unwrap_or(body);
                    let Some(identity) = body.strip_prefix(prefix.as_bytes()) else {
                        continue;
                    };
                    let (host, user) = std::str::from_utf8(identity)
                        .ok()
                        .and_then(|identity| identity.split_once(' '))
                        .ok_or(TARGET_ERROR)?;
                    let short_host = host.split_once('.').map(|(short, _)| short);
                    if !hostname(host)
                        || (host != key.asset && short_host != Some(&key.asset))
                        || user != key.system_user
                    {
                        return Err(TARGET_ERROR.into());
                    }
                    verified = true;
                    break;
                }
            }
            if verified {
                shell_prompt(&data[offset..], key)
            } else {
                Ok(None)
            }
        })
    }

    fn shell_prompt(data: &[u8], key: &SessionKey) -> Result<Option<()>, String> {
        // 只接受对应帧之后的新提示符。多出一行表示流尚未同步。
        if data.contains(&b'\n') || data.contains(&b'\r') {
            return Err(TARGET_ERROR.into());
        }
        match prompt_tail(data).as_deref().map(str::trim_end) {
            Some("Opt>") => Err(TARGET_ERROR.into()),
            Some(tail) => match shell_identity(tail) {
                Some((user, host)) if user == key.system_user && host == key.asset => Ok(Some(())),
                Some(_) => Err(TARGET_ERROR.into()),
                None => Ok(None),
            },
            None => Ok(None),
        }
    }

    fn wait_for_prompt(pty: &mut Pty, tail: Vec<u8>, key: &SessionKey) -> bool {
        match shell_prompt(&tail, key) {
            Ok(Some(())) => true,
            Err(_) => false,
            Ok(None) => {
                pty.deadline = Instant::now() + PROMPT_TIMEOUT;
                pty.receive_from(ReceivePhase::Session, tail, |data| shell_prompt(data, key))
                    .is_ok()
            }
        }
    }

    fn sample_shell_with_timeout(
        pty: &mut Pty,
        command_line: &str,
        marker: &str,
        file_count: usize,
        max_lines: usize,
        timeout: Duration,
    ) -> Result<(LogSample, Vec<u8>), String> {
        // Shell 身份核对已通过，命令发送和采样共用独立的时间预算。
        pty.deadline = Instant::now() + timeout;
        pty.timeout_error = SAMPLING_START_TIMEOUT_ERROR;
        let total = command_line.len() + 1;
        let mut early = Vec::new();
        let sent = pty
            .send_sample_line(command_line, &mut early)
            .map_err(|(error, sent)| {
                if error == SAMPLING_START_TIMEOUT_ERROR {
                    sampling_start_timeout(sent, total, "unchecked", "unchecked")
                } else {
                    error.into()
                }
            })?;
        let mut echo = CommandEcho::new(command_line, marker);
        let mut frames = SampleFrames::new(marker, file_count, max_lines);
        let result = pty.receive_from(ReceivePhase::Session, early, |data| {
            let sample = frames.parse(data)?;
            if !frames.started {
                echo.observe(data);
            }
            Ok(sample.map(|sample| {
                let end = frames.finished.expect("complete sample frame");
                (sample, data[end..].to_vec())
            }))
        });
        result.map_err(|error| match error.as_str() {
            SAMPLING_START_TIMEOUT_ERROR if frames.started => SAMPLING_TIMEOUT_ERROR.into(),
            SAMPLING_START_TIMEOUT_ERROR => sampling_start_timeout(
                sent,
                total,
                if echo.marker_seen { "seen" } else { "none" },
                if echo.tail_seen { "seen" } else { "none" },
            ),
            _ => error,
        })
    }

    struct CommandEcho<'a> {
        quoted_marker: String,
        suffix: Option<&'a [u8]>,
        offset: usize,
        marker_seen: bool,
        tail_seen: bool,
    }

    impl<'a> CommandEcho<'a> {
        fn new(command_line: &'a str, marker: &str) -> Self {
            let quoted_marker = shell_quote(marker);
            // nonce 紧随 dev-dock 后的主机名和系统用户（两者都不含空格）。
            let suffix = command_line
                .split_once(" dev-dock ")
                .and_then(|(_, arguments)| arguments.splitn(3, ' ').nth(2))
                .filter(|suffix| suffix.starts_with(&quoted_marker))
                .map(str::as_bytes);
            Self {
                quoted_marker,
                suffix,
                offset: 0,
                marker_seen: false,
                tail_seen: false,
            }
        }

        fn observe(&mut self, data: &[u8]) {
            let marker = self.quoted_marker.as_bytes();
            while !self.tail_seen {
                let Some(relative) = data[self.offset..]
                    .windows(marker.len())
                    .position(|candidate| candidate == marker)
                else {
                    // 复用受限的接收缓冲区，只保留可能跨读取边界的 nonce 起点。
                    self.offset = data.len().saturating_sub(marker.len() - 1);
                    return;
                };
                self.offset += relative;
                self.marker_seen = true;
                let Some(suffix) = self.suffix else {
                    return;
                };
                // nonce 到最后一个参数必须连续出现，不能拼接另外一行的路径。
                let Some(candidate) = data[self.offset..].get(..suffix.len()) else {
                    return;
                };
                self.tail_seen = candidate == suffix;
                self.offset += 1;
            }
        }
    }

    fn sampling_start_timeout(sent: usize, total: usize, echo: &str, tail: &str) -> String {
        format!("{SAMPLING_START_TIMEOUT_ERROR}:{sent}:{total}:{echo}:{tail}")
    }

    fn open_shell(
        pty: &mut Pty,
        prompt: &str,
        password: &str,
        asset: &str,
        system_user: &str,
    ) -> Result<(), String> {
        pty.timeout_error = SESSION_TIMEOUT_ERROR;
        authenticate(pty, prompt, password, "Opt>", false)?;
        pty.send_line(asset)?;
        pty.receive(ReceivePhase::Session, |data| {
            match prompt_tail(data).as_deref().map(str::trim_end) {
                Some("Opt>") => Err(TARGET_ERROR.into()),
                Some(tail) => match shell_identity(tail) {
                    Some((user, host)) if user == system_user && host == asset => Ok(Some(())),
                    Some(_) => Err(TARGET_ERROR.into()),
                    None if tail.ends_with("password:")
                        || tail.ends_with("]$")
                        || tail.ends_with("]#") =>
                    {
                        Err(TARGET_ERROR.into())
                    }
                    None => Ok(None),
                },
                None => Ok(None),
            }
        })
    }

    fn shell_identity(tail: &str) -> Option<(&str, &str)> {
        let body = tail
            .strip_prefix('[')?
            .strip_suffix("]$")
            .or_else(|| tail.strip_prefix('[')?.strip_suffix("]#"))?;
        let (owner, path) = body.split_once(' ')?;
        let (user, host) = owner.split_once('@')?;
        (identifier(user, 128, b"._-")
            && hostname(host)
            && !path.is_empty()
            && !path.contains(']')
            && !path.chars().any(char::is_control))
        .then_some((user, host))
    }

    fn terminal_tail(data: &[u8]) -> Option<&str> {
        let tail = data.rsplit(|b| matches!(*b, b'\n' | b'\r')).next()?;
        std::str::from_utf8(tail)
            .ok()
            .map(|s| s.trim_end_matches([' ', '\t']))
    }

    fn prompt_tail(data: &[u8]) -> Option<std::borrow::Cow<'_, str>> {
        // 只移除不改变提示符文本的颜色、括号粘贴和 xterm Meta 键模式序列。
        static STYLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\x1b\[(?:[0-9;]*m|\?(?:2004|1034)[hl])")
                .expect("terminal prompt regex")
        });
        Some(STYLE.replace_all(terminal_tail(data)?, ""))
    }

    fn authenticate(
        pty: &mut Pty,
        prompt: &str,
        password: &str,
        ready: &str,
        sftp: bool,
    ) -> Result<(), String> {
        let phase = ReceivePhase::Authentication { sftp };
        let is_password = |tail: &str| tail == prompt || tail.eq_ignore_ascii_case("password:");
        pty.receive(phase, |data| {
            Ok(prompt_tail(data)
                .as_deref()
                .map(str::trim_end)
                .filter(|tail| is_password(tail))
                .map(|_| ()))
        })?;
        // OpenSSH 先关闭终端回显再输出本地密码提示；否则绝不写入口令。
        if pty.echo_enabled()? {
            return Err(HANDSHAKE_ERROR.into());
        }
        pty.send_line(password)?;
        pty.receive(phase, |data| {
            match prompt_tail(data).as_deref().map(str::trim_end) {
                Some(tail) if tail == ready => Ok(Some(())),
                Some(tail) if is_password(tail) => Err(AUTHENTICATION_ERROR.into()),
                _ => Ok(None),
            }
        })
    }

    #[derive(Clone, Copy)]
    enum ReceivePhase {
        Authentication { sftp: bool },
        SftpAssets,
        Session,
    }

    impl ReceivePhase {
        fn failure(self, data: &[u8], fallback: &'static str) -> String {
            if matches!(
                fallback,
                CANCELLED_ERROR
                    | SESSION_TIMEOUT_ERROR
                    | SAMPLING_START_TIMEOUT_ERROR
                    | SAMPLING_TIMEOUT_ERROR
            ) {
                return fallback.into();
            }
            match self {
                Self::Authentication { sftp } => {
                    authentication_diagnostic(data, sftp).unwrap_or(fallback)
                }
                Self::SftpAssets => SFTP_ASSETS_ERROR,
                Self::Session => fallback,
            }
            .into()
        }
    }

    fn authentication_diagnostic(data: &[u8], sftp: bool) -> Option<&'static str> {
        // 只在认证或等待 SFTP 启动时识别限定格式，终端内容始终留在本地缓冲区。
        let timeout_error = if sftp {
            TIMEOUT_ERROR
        } else {
            SESSION_TIMEOUT_ERROR
        };
        for line in data.split(|byte| matches!(*byte, b'\r' | b'\n')) {
            let Ok(line) = std::str::from_utf8(line) else {
                continue;
            };
            if line == "Host key verification failed."
                || line == "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @"
                || (line.starts_with("No ")
                    && line.contains(" host key is known for ")
                    && line.ends_with(" and you have requested strict checking."))
            {
                return Some("JumpHostKey");
            }
            if line.starts_with("Unable to negotiate with ")
                && line.ends_with(": no matching host key type found. Their offer: ssh-rsa")
            {
                return Some("JumpLegacyRsa");
            }
            if line == "Permission denied, please try again."
                || line
                    .strip_suffix(").")
                    .and_then(|line| line.split_once(": Permission denied ("))
                    .is_some_and(|(login, methods)| {
                        login.contains('@')
                            && methods.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || b",-_@.".contains(&byte)
                            })
                    })
            {
                return Some(AUTHENTICATION_ERROR);
            }
            if sftp
                && (line
                    .strip_prefix("subsystem request failed on channel ")
                    .is_some_and(is_decimal)
                    || line == "Couldn't initialise connection to server"
                    || line
                        .strip_prefix("Received message too long ")
                        .is_some_and(is_decimal)
                    || line
                        .strip_prefix("Invalid packet back from SSH2_FXP_INIT (type ")
                        .and_then(|kind| kind.strip_suffix(')'))
                        .is_some_and(is_decimal))
            {
                return Some("JumpSftpUnavailable");
            }
            if line == "Connection timed out during banner exchange"
                || (line.starts_with("Connection to ") && line.ends_with(" timed out"))
            {
                return Some(timeout_error);
            }
            if line.starts_with("ssh: Could not resolve hostname ") {
                return Some("JumpNetwork");
            }
            if let Some((_, reason)) = line
                .strip_prefix("ssh: connect to host ")
                .and_then(|line| line.rsplit_once(": "))
            {
                match reason {
                    "Connection timed out" | "Operation timed out" => return Some(timeout_error),
                    "Connection refused"
                    | "No route to host"
                    | "Host is down"
                    | "Network is unreachable"
                    | "Network is down" => return Some("JumpNetwork"),
                    _ => {}
                }
            }
        }
        None
    }

    fn is_decimal(value: &str) -> bool {
        !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
    }

    fn shell_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    const SAMPLE_AWK: &str = concat!(
        "BEGIN {",
        "count=0; for (i=0; i<256; i++) byte[sprintf(\"%c\",i)]=sprintf(\"%02x\",i); ",
        // 只有 EOF 前的最后一行是 grep 状态，任何同形的匹配行仍是日志数据。
        "if ((getline last)!=1) exit 1; while ((status=getline row)>0) {",
        // AWK 的双精度计数在此范围内保持整数精确，非空关键字不可能匹配空行。
        "if (last==\"\" || count==9007199254740991) exit 1; count++; ",
        "if (slots && budget) {",
        "n=length(last); cap=(budget<width ? budget : width); take=(n<cap ? n : cap); ",
        "hex=\"\"; for (i=1; i<=take; i++) hex=hex byte[substr(last,i,1)]; ",
        "out=out sprintf(\"DEV_DOCK_%s_SAMPLE L %d %s\\n\",token,n>take,hex); ",
        "slots--; budget-=take; } last=row; ",
        "} if (status!=0 || length(last)!=1 || last!=(count>0 ? hit : miss)) exit 1; ",
        "printf \"%d %d\\n%sDEV_DOCK_%s_SAMPLE C %.0f\\n\",budget,slots,out,token,count; ",
        "}"
    );

    const SAMPLE_SCRIPT: &str = concat!(
        "PATH=/usr/bin:/bin; LC_ALL=C; export PATH LC_ALL; exec 2>/dev/null; ",
        "target=$1; account=$2; token=$3; slots=$4; budget=$5; width=$6; awk_script=$7; needle=$8; scope=$9; shift 9; ",
        "printf '\\n'; emit() { printf 'DEV_DOCK_%s_SAMPLE %s\\n' \"$token\" \"$1\"; }; ",
        "file_error() { emit FILE; exit 1; }; ",
        "host=$(command hostname) && user=$(command id -un) && ",
        "{ [ \"$host\" = \"$target\" ] || [ \"${host%%.*}\" = \"$target\" ]; } && ",
        "[ \"$user\" = \"$account\" ] || { emit IDENTITY; exit 1; }; ",
        "allowed_path() { ",
        "case $1 in /proc|/proc/*|/sys|/sys/*|/dev|/dev/*|*//*|*/./*|*/../*|*/.|*/..|*/|*[[:cntrl:]]*|*\\\\*) return 1;; esac; ",
        "[ \"${#1}\" -le 512 ] || return 1; ",
        "case $scope:$1 in 0:/*|1:/data/logs/*) return 0;; *) return 1;; esac; ",
        "}; ",
        // 通过哨兵保留命令输出末尾的换行，防止将带换行的文件名误判为另一条路径。
        "nl=$(printf '\\n.'); nl=${nl%.}; end=$nl.; emit BEGIN; ",
        // 按字节扫描，缺少支持二进制输入的 AWK 时拒绝采样。
        "printf 'a\\000b\\n' | command awk 'length($0)==3 {ok=1} END {exit !ok}' || file_error; ",
        // 选不含关键字的单字符状态，防止状态丢失时把最后一条匹配行误认成状态。
        "hit=0; miss=1; fail=2; case $needle in 0|1|2) hit=X; miss=Y; fail=Z;; esac; ",
        "for input do ",
        "allowed_path \"$input\" || file_error; ",
        "resolved=$(command realpath \"$input\" && printf .) || file_error; ",
        "case $resolved in *\"$end\") path=${resolved%\"$end\"};; *) file_error;; esac; ",
        "allowed_path \"$path\" && [ -f \"$path\" ] && [ -r \"$path\" ] || file_error; ",
        // 先打开并核对普通文件，再让 grep 从同一描述符读取。缺少 procfs 时停止。
        "sample=$(exec 3<\"$path\" || exit 1; fd=/proc/self/fd/3; ",
        "opened=$(command readlink \"$fd\" && printf .) || exit 1; ",
        "[ \"$opened\" = \"$path$end\" ] && [ -f \"$fd\" ] || exit 1; ",
        // POSIX 管道只返回 AWK 的退出码，grep 的退出状态用末行送给 AWK 核对。
        "{ GREP_OPTIONS= command grep -aF -e \"$needle\" <&3; rc=$?; ",
        "if [ \"$rc\" = 0 ]; then code=$hit; elif [ \"$rc\" = 1 ]; then code=$miss; else code=$fail; fi; ",
        "printf '%s\\n' \"$code\"; } | ",
        "command awk -v hit=\"$hit\" -v miss=\"$miss\" -v token=\"$token\" -v slots=\"$slots\" ",
        "-v budget=\"$budget\" -v width=\"$width\" \"$awk_script\" 3<&-) || file_error; ",
        "budget=${sample%% *}; rest=${sample#* }; slots=${rest%%\"$nl\"*}; ",
        "printf '%s\\n' \"${rest#*\"$nl\"}\"; done; ",
        "printf 'DEV_DOCK_%s_SAMPLE OK\\n' \"$token\""
    );

    fn build_sample_command(
        asset: &str,
        system_user: &str,
        restrict_log_root: bool,
        paths: &[String],
        keyword: &str,
        max_lines: usize,
        marker: &str,
    ) -> Result<String, String> {
        // 菜单只接受主机名，单字符和纯数字选择可能被识别为菜单命令。
        if !hostname(asset)
            || asset.len() < 2
            || !asset.bytes().any(|b| b.is_ascii_alphabetic())
            || !identifier(system_user, 128, b"._-")
        {
            return Err(TARGET_ERROR.into());
        }
        if paths.is_empty()
            || paths.len() > MAX_FILES
            || keyword.trim().is_empty()
            || keyword.len() > 256
            || keyword.chars().any(char::is_control)
            || !(1..=MAX_SAMPLE_LINES).contains(&max_lines)
        {
            return Err("日志采样参数无效。".into());
        }
        let mut command = format!("/bin/sh -c {} dev-dock", shell_quote(SAMPLE_SCRIPT));
        for value in [
            asset,
            system_user,
            marker,
            &max_lines.to_string(),
            &MAX_SAMPLE_BYTES.to_string(),
            &MAX_SAMPLE_LINE.to_string(),
            SAMPLE_AWK,
            keyword,
            if restrict_log_root { "1" } else { "0" },
        ] {
            command.push(' ');
            command.push_str(&shell_quote(value));
        }
        let mut seen = std::collections::HashSet::new();
        for path in paths {
            if !super::super::valid_log_path(path, restrict_log_root) {
                return Err("日志文件路径无效。".into());
            }
            if !seen.insert(path) {
                return Err("日志文件路径重复。".into());
            }
            command.push(' ');
            command.push_str(&shell_quote(path));
        }
        if command.len() > MAX_COMMAND {
            return Err("日志采样命令超过长度限制。".into());
        }
        Ok(command)
    }

    struct SampleFrames {
        prefix: String,
        expected_files: usize,
        max_lines: usize,
        consumed: usize,
        started: bool,
        finished: Option<usize>,
        files: usize,
        file_lines: u64,
        body_bytes: usize,
        matched_lines: u64,
        lines: Vec<String>,
        truncated: bool,
    }

    impl SampleFrames {
        fn new(marker: &str, expected_files: usize, max_lines: usize) -> Self {
            Self {
                prefix: format!("DEV_DOCK_{marker}_SAMPLE "),
                expected_files,
                max_lines,
                consumed: 0,
                started: false,
                finished: None,
                files: 0,
                file_lines: 0,
                body_bytes: 0,
                matched_lines: 0,
                lines: Vec::new(),
                truncated: false,
            }
        }

        fn parse(&mut self, data: &[u8]) -> Result<Option<LogSample>, String> {
            for line in data[self.consumed..].split_inclusive(|b| *b == b'\n') {
                let Some(body) = line.strip_suffix(b"\n") else {
                    break;
                };
                self.consumed += line.len();
                let body = body.strip_suffix(b"\r").unwrap_or(body);
                let Some(payload) = body.strip_prefix(self.prefix.as_bytes()) else {
                    if self.started && self.finished.is_none() {
                        return Err(OUTPUT_ERROR.into());
                    }
                    continue;
                };
                let payload = std::str::from_utf8(payload).map_err(|_| OUTPUT_ERROR)?;
                match (self.started, self.finished, payload) {
                    (false, None, "BEGIN") => self.started = true,
                    (false, None, "IDENTITY") => return Err(TARGET_ERROR.into()),
                    (true, None, "FILE") => return Err(SAMPLE_FILE_ERROR.into()),
                    (true, None, "OK") if self.files == self.expected_files => {
                        self.finished = Some(self.consumed);
                    }
                    (true, None, _) if self.files < self.expected_files => {
                        if let Some(fields) = payload.strip_prefix("L ") {
                            self.push_line(fields)?;
                        } else if let Some(field) =
                            payload.strip_prefix("C ").filter(|field| is_decimal(field))
                        {
                            let count = field.parse::<u64>().map_err(|_| OUTPUT_ERROR)?;
                            if count < self.file_lines {
                                return Err(OUTPUT_ERROR.into());
                            }
                            self.matched_lines =
                                self.matched_lines.checked_add(count).ok_or(OUTPUT_ERROR)?;
                            self.truncated |= count > self.file_lines;
                            self.files += 1;
                            self.file_lines = 0;
                        } else {
                            return Err(OUTPUT_ERROR.into());
                        }
                    }
                    _ => return Err(OUTPUT_ERROR.into()),
                }
            }
            Ok(self.finished.map(|_| LogSample {
                matched_lines: self.matched_lines,
                lines: std::mem::take(&mut self.lines),
                truncated: self.truncated,
            }))
        }

        fn push_line(&mut self, fields: &str) -> Result<(), String> {
            let (clipped, hex) = fields.split_once(' ').ok_or(OUTPUT_ERROR)?;
            let size = hex.len() / 2;
            let cap = MAX_SAMPLE_LINE.min(MAX_SAMPLE_BYTES - self.body_bytes);
            if hex.is_empty()
                || hex.len() % 2 != 0
                || size > cap
                || self.lines.len() >= self.max_lines
                || (clipped != "0" && !(clipped == "1" && size == cap))
            {
                return Err(OUTPUT_ERROR.into());
            }
            let mut decoded = Vec::with_capacity(size);
            for pair in hex.as_bytes().chunks_exact(2) {
                let hi = hex_nibble(pair[0]).ok_or(OUTPUT_ERROR)?;
                let lo = hex_nibble(pair[1]).ok_or(OUTPUT_ERROR)?;
                decoded.push(hi << 4 | lo);
            }
            let line: String = decoded
                .utf8_chunks()
                .flat_map(|chunk| chunk.valid().chars())
                .filter(|c| *c == '\t' || !c.is_control())
                .collect();
            self.truncated |= clipped == "1" || line.len() != decoded.len();
            self.body_bytes += size;
            self.file_lines += 1;
            self.lines.push(line);
            Ok(())
        }
    }

    fn hex_nibble(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        }
    }

    fn sample_chunks(mut line: &str) -> impl Iterator<Item = &str> {
        std::iter::from_fn(move || {
            if line.is_empty() {
                return None;
            }
            let mut end = line.len().min(SAMPLE_WRITE_CHUNK);
            // 主动分块只在字符边界拆分，系统短写后再按实际字节偏移续写。
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            let (chunk, rest) = line.split_at(end);
            line = rest;
            Some(chunk)
        })
        .chain(std::iter::once("\n"))
    }

    struct Pty {
        // 字段按声明顺序释放；先关闭主端，再等待进程组退出，避免 macOS PTY 退出时互相等待。
        master: File,
        _child: PtyChild,
        deadline: Instant,
        timeout_error: &'static str,
        output: usize,
        cancelled: Option<Arc<AtomicBool>>,
    }

    struct PtyChild(Child);

    impl Pty {
        fn spawn(mut command: Command) -> Result<Self, String> {
            let deadline = Instant::now() + SESSION_TIMEOUT;
            let (mut master, mut slave) = (-1, -1);
            let size = libc::winsize {
                ws_row: 24,
                ws_col: 4096,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // openpty 初始化并归还两个新文件描述符；Rust 随即接管关闭责任。
            if unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &size as *const _ as *mut _,
                )
            } == -1
            {
                return Err("无法创建跳板机本地终端。".into());
            }
            let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
            for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
                if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
                    return Err("无法配置跳板机本地终端。".into());
                }
            }
            let fd = master.as_raw_fd();
            if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
                return Err("无法配置跳板机本地终端。".into());
            }
            // 关闭软件流控和输入转换，确保 UTF-8 和字面密码正常传输。
            let mut mode = terminal_mode(&slave)?;
            mode.c_lflag |= libc::ECHO | libc::ICANON;
            mode.c_iflag &= !(libc::IXON | libc::IXOFF | libc::ISTRIP);
            if unsafe { libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &mode) } == -1 {
                return Err("无法配置跳板机本地终端。".into());
            }
            let clone = || {
                slave
                    .try_clone()
                    .map(Stdio::from)
                    .map_err(|_| "无法配置跳板机本地终端。")
            };
            command.stdin(clone()?).stdout(clone()?).stderr(clone()?);
            // pre_exec 仅调用异步信号安全的系统调用；stdio 此时已安装。
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let child = command
                .spawn()
                .map_err(|_| "无法启动系统 OpenSSH 客户端。")?;
            Ok(Self {
                master,
                _child: PtyChild(child),
                deadline,
                timeout_error: TIMEOUT_ERROR,
                output: 0,
                cancelled: None,
            })
        }

        fn echo_enabled(&self) -> Result<bool, String> {
            Ok(terminal_mode(&self.master)?.c_lflag & libc::ECHO != 0)
        }

        fn poll(
            &self,
            events: libc::c_short,
            wake: Option<Instant>,
        ) -> Result<libc::c_short, &'static str> {
            loop {
                let mut wait = self.check_deadline()?;
                if let Some(wake) = wake {
                    let until_wake = wake.saturating_duration_since(Instant::now());
                    if until_wake.is_zero() {
                        return Ok(0);
                    }
                    wait = wait.min(until_wake);
                }
                if self.cancelled.is_some() {
                    wait = wait.min(CANCEL_POLL);
                }
                let mut fd = libc::pollfd {
                    fd: self.master.as_raw_fd(),
                    events,
                    revents: 0,
                };
                let status = unsafe { libc::poll(&mut fd, 1, wait.as_millis() as libc::c_int + 1) };
                if status > 0 {
                    return self.check_deadline().map(|_| fd.revents);
                }
                if status < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return Err(HANDSHAKE_ERROR);
                }
            }
        }

        fn is_quiet(&self) -> bool {
            let mut fd = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            (unsafe { libc::poll(&mut fd, 1, 0) }) == 0
        }

        fn is_cancelled(&self) -> bool {
            self.cancelled
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
        }

        fn check_deadline(&self) -> Result<Duration, &'static str> {
            if self.is_cancelled() {
                return Err(CANCELLED_ERROR);
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(self.timeout_error);
            }
            Ok(remaining)
        }

        fn send_line(&mut self, line: &str) -> Result<(), String> {
            self.send_line_counted(line)
                .map(|_| ())
                .map_err(|(error, _)| error.into())
        }

        fn send_line_counted(&mut self, line: &str) -> Result<usize, (&'static str, usize)> {
            // 密码和命令不作为子进程参数，也不复制到带换行的临时 String。
            let mut sent = 0;
            for mut bytes in [line.as_bytes(), b"\n"] {
                while !bytes.is_empty() {
                    self.poll(libc::POLLOUT, None)
                        .map_err(|error| (error, sent))?;
                    match self.master.write(bytes) {
                        Ok(n) if n != 0 => {
                            sent += n;
                            bytes = &bytes[n..];
                        }
                        Err(error) if retry(&error) => continue,
                        _ => return Err((HANDSHAKE_ERROR, sent)),
                    }
                }
            }
            Ok(sent)
        }

        fn send_sample_line(
            &mut self,
            line: &str,
            early: &mut Vec<u8>,
        ) -> Result<usize, (&'static str, usize)> {
            self.send_sample_line_with_write_observer(line, early, |_| {})
        }

        fn send_sample_line_with_write_observer(
            &mut self,
            line: &str,
            early: &mut Vec<u8>,
            mut on_write: impl FnMut(usize),
        ) -> Result<usize, (&'static str, usize)> {
            if line.len() <= SAMPLE_WRITE_CHUNK {
                return self.send_line_counted(line);
            }
            let mut sent = 0;
            let mut write_at = Instant::now();
            for chunk in sample_chunks(line) {
                let mut bytes = chunk.as_bytes();
                while !bytes.is_empty() {
                    // 限速期间只等可读事件，写入受背压时同时等待读写，持续收集终端响应。
                    let (events, wake) = if Instant::now() < write_at {
                        (libc::POLLIN, Some(write_at))
                    } else {
                        (libc::POLLIN | libc::POLLOUT, None)
                    };
                    let ready = self.poll(events, wake).map_err(|error| (error, sent))?;
                    if ready & PTY_CLOSED != 0 {
                        return Err((HANDSHAKE_ERROR, sent));
                    }
                    if ready & libc::POLLIN != 0 {
                        self.read_output(early, ready)
                            .map_err(|error| (error, sent))?;
                    }
                    if ready & libc::POLLOUT != 0 {
                        match self.master.write(bytes) {
                            Ok(n) if n != 0 => {
                                sent += n;
                                bytes = &bytes[n..];
                                write_at = Instant::now() + SAMPLE_WRITE_INTERVAL;
                                on_write(sent);
                            }
                            Err(error) if retry(&error) => continue,
                            _ => return Err((HANDSHAKE_ERROR, sent)),
                        }
                    }
                }
            }
            Ok(sent)
        }

        fn read_output(
            &mut self,
            data: &mut Vec<u8>,
            ready: libc::c_short,
        ) -> Result<bool, &'static str> {
            let mut buffer = [0; 4096];
            match self.master.read(&mut buffer) {
                Ok(n) if n != 0 => {
                    self.output += n;
                    if self.output > MAX_OUTPUT {
                        return Err(OUTPUT_LIMIT_ERROR);
                    }
                    data.extend_from_slice(&buffer[..n]);
                    Ok(true)
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(false),
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && ready & PTY_CLOSED == 0 =>
                {
                    Ok(false)
                }
                _ => Err(HANDSHAKE_ERROR),
            }
        }

        fn receive<T>(
            &mut self,
            phase: ReceivePhase,
            parse: impl FnMut(&[u8]) -> Result<Option<T>, String>,
        ) -> Result<T, String> {
            self.receive_from(phase, Vec::new(), parse)
        }

        fn receive_from<T>(
            &mut self,
            phase: ReceivePhase,
            mut data: Vec<u8>,
            mut parse: impl FnMut(&[u8]) -> Result<Option<T>, String>,
        ) -> Result<T, String> {
            // 发送期间的输出已经计入限额，先解析这些字节，完整帧无需等待新输入。
            let mut has_new_output = !data.is_empty();
            loop {
                if has_new_output {
                    self.check_deadline()
                        .map_err(|fallback| phase.failure(&data, fallback))?;
                    if let Some(value) = parse(&data)? {
                        self.check_deadline()
                            .map_err(|fallback| phase.failure(&data, fallback))?;
                        return Ok(value);
                    }
                }
                let ready = self
                    .poll(libc::POLLIN, None)
                    .map_err(|fallback| phase.failure(&data, fallback))?;
                has_new_output = self.read_output(&mut data, ready).map_err(|fallback| {
                    if fallback == OUTPUT_LIMIT_ERROR {
                        let fallback = match phase {
                            ReceivePhase::Authentication { .. } => HANDSHAKE_ERROR,
                            _ => OUTPUT_LIMIT_ERROR,
                        };
                        phase.failure(&[], fallback)
                    } else {
                        phase.failure(&data, fallback)
                    }
                })?;
            }
        }
    }

    impl Drop for PtyChild {
        fn drop(&mut self) {
            // 同时结束 sftp 派生的 ssh，再回收主进程。
            unsafe { libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL) };
            let _ = self.0.wait();
        }
    }

    fn terminal_mode(file: &File) -> Result<libc::termios, String> {
        let mut mode = std::mem::MaybeUninit::uninit();
        if unsafe { libc::tcgetattr(file.as_raw_fd(), mode.as_mut_ptr()) } == -1 {
            return Err(HANDSHAKE_ERROR.into());
        }
        Ok(unsafe { mode.assume_init() })
    }

    fn retry(error: &io::Error) -> bool {
        matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const ASSET: &str = "log-node.test";
        const SYSTEM_USER: &str = "logreader";
        const MARKER: &str = "mock-token";
        const PASSWORD: &str = "fake secret";
        const PROMPT: &str = "tester@jump.example's password:";

        fn files(items: &[&str]) -> Vec<String> {
            items.iter().map(|file| (*file).to_owned()).collect()
        }

        #[test]
        fn openssh_arguments_are_scoped_and_do_not_contain_password() {
            for sftp in [false, true] {
                for legacy in [false, true] {
                    let (command, prompt) =
                        openssh("jump.example", 2222, "tester", PASSWORD, legacy, sftp).unwrap();
                    let args: Vec<_> = command
                        .get_args()
                        .map(|arg| arg.to_str().unwrap())
                        .collect();
                    assert_eq!(prompt, PROMPT);
                    assert_eq!(args.last(), Some(&"jump.example"));
                    if sftp {
                        assert!(args.starts_with(&["-S", SSH, "-P", "2222", "-F", "/dev/null"]));
                    } else {
                        assert!(args.starts_with(&["-tt", "-p", "2222", "-F", "/dev/null"]));
                    }
                    assert!(args.contains(&"StrictHostKeyChecking=yes"));
                    assert!(args.contains(&"ClearAllForwardings=yes"));
                    assert!(args.contains(&"NumberOfPasswordPrompts=1"));
                    assert_eq!(args.contains(&"HostKeyAlgorithms=+ssh-rsa"), legacy);
                    assert!(!args.iter().any(|value| value.contains(PASSWORD)));
                }
            }
            assert!(openssh("-evil.example", 2222, "tester", PASSWORD, false, false).is_err());
            assert!(openssh(
                "jump.example",
                2222,
                "tester",
                "bad\npassword",
                false,
                false
            )
            .is_err());
        }

        #[test]
        fn listing_preserves_organization_and_rejects_unsafe_output() {
            let data = "ls -1 /\r\n/log-node.test (组织 一)\r\n/log-node.test(组织二)\r\n/log-node.test\r\n/log-node.test\r\nsftp> ";
            assert_eq!(
                parse_assets(data.as_bytes()).unwrap(),
                [
                    "log-node.test",
                    "log-node.test (组织 一)",
                    "log-node.test(组织二)"
                ]
            );
            for invalid in [
                &b"ls -1 /\r\n/log-node.test\r\n/../escape\r\nsftp> "[..],
                b"ls -1 /\r\nCouldn't read directory: Permission denied\r\nsftp> ",
                b"ls -1 /\r\n/evil\\nname\r\nsftp> ",
                b"ls -1 /\r\n/\xff\r\nsftp> ",
            ] {
                assert_eq!(parse_assets(invalid), Err("JumpSftpAssets".into()));
            }
            assert_eq!(
                build_sample_command(
                    "log-node.test (Team)",
                    SYSTEM_USER,
                    true,
                    &[],
                    "needle",
                    20,
                    MARKER,
                ),
                Err(TARGET_ERROR.into())
            );
        }

        #[test]
        fn sample_command_checks_target_scope_and_rejects_newlines() {
            let paths = files(&["/data/logs/a'$(printf INJECTED) *.log"]);
            let keyword = "\"'$(printf INJECTED) *";
            let cmd = build_sample_command(ASSET, SYSTEM_USER, true, &paths, keyword, 10, MARKER)
                .unwrap();
            assert!(cmd.ends_with(&format!(" {}", shell_quote(&paths[0]))));
            assert!(cmd.contains(&shell_quote(keyword)));
            for path in ["/data/logs-old/a", "/data/logs/../a", "/data/logs/a\nb"] {
                assert!(build_sample_command(
                    ASSET,
                    SYSTEM_USER,
                    true,
                    &files(&[path]),
                    keyword,
                    10,
                    MARKER
                )
                .is_err());
            }
            let outside = build_sample_command(
                ASSET,
                SYSTEM_USER,
                false,
                &files(&["/srv/app/logs/app.log"]),
                keyword,
                10,
                MARKER,
            )
            .unwrap();
            assert!(outside.ends_with(" '0' '/srv/app/logs/app.log'"));
            assert!(build_sample_command(
                ASSET,
                SYSTEM_USER,
                false,
                &files(&["/proc/self/status"]),
                keyword,
                10,
                MARKER,
            )
            .is_err());
            for (asset, user, needle, limit) in [
                ("log-node.test (Team)", SYSTEM_USER, keyword, 10),
                (ASSET, "user;printf", keyword, 10),
                (ASSET, SYSTEM_USER, "needle\nnext", 10),
                (ASSET, SYSTEM_USER, keyword, 0),
            ] {
                assert!(
                    build_sample_command(asset, user, true, &paths, needle, limit, MARKER).is_err()
                );
            }
        }

        #[test]
        fn sample_frames_require_complete_sequence_and_strip_control_bytes() {
            let open = b"banner with secret\r\ncommand echo DEV_DOCK_mock-token_SAMPLE BEGIN\r\n\x1b[31mDEV_DOCK_mock-token_SAMPLE BEGIN\r\nDEV_DOCK_mock-token_SAMPLE BEGIN\r\n";
            let mut data = open.to_vec();
            data.extend_from_slice(b"DEV_DOCK_mock-token_SAMPLE L 0 48691b5b33316d0009c285e4b8adff\r\nDEV_DOCK_mock-token_SAMPLE C 2\r\nDEV_DOCK_mock-token_SAMPLE O");
            let mut frames = SampleFrames::new(MARKER, 1, 1);
            assert!(frames.parse(&data).unwrap().is_none());
            data.extend_from_slice(b"K\r\n[logreader@log-node.test ~]$ ");
            let result = frames.parse(&data).unwrap().unwrap();
            assert_eq!(result.matched_lines, 2);
            assert_eq!(result.lines, ["Hi[31m\t中"]);
            assert!(result.truncated);
            for payload in [
                "L 0 0\n",
                "L 0 ff\nL 0 ff\n",
                "L 0 00\nC 0\nOK\n",
                "L 0 00\nC 1\nC 1\nOK\n",
                "C 18446744073709551616\n",
                "L 0 00\nraw terminal data\n",
                "C 0\nOK\nOK\n",
            ] {
                let mut data = open.to_vec();
                for line in payload.lines() {
                    if line == "raw terminal data" {
                        data.extend_from_slice(b"raw terminal data\n");
                    } else {
                        data.extend_from_slice(
                            format!("DEV_DOCK_{MARKER}_SAMPLE {line}\n").as_bytes(),
                        );
                    }
                }
                assert_eq!(
                    SampleFrames::new(MARKER, 1, 1).parse(&data),
                    Err(OUTPUT_ERROR.into())
                );
            }
            let overflow = format!("DEV_DOCK_{MARKER}_SAMPLE BEGIN\nDEV_DOCK_{MARKER}_SAMPLE C 18446744073709551615\nDEV_DOCK_{MARKER}_SAMPLE C 1\n");
            assert_eq!(
                SampleFrames::new(MARKER, 2, 1).parse(overflow.as_bytes()),
                Err(OUTPUT_ERROR.into())
            );
            let oversized = format!(
                "DEV_DOCK_{MARKER}_SAMPLE BEGIN\nDEV_DOCK_{MARKER}_SAMPLE L 0 {}\n",
                "41".repeat(MAX_SAMPLE_LINE + 1)
            );
            assert_eq!(
                SampleFrames::new(MARKER, 1, 100).parse(oversized.as_bytes()),
                Err(OUTPUT_ERROR.into())
            );
        }

        #[test]
        fn sample_script_matches_literally_and_limits_across_files() {
            use std::fs;
            use std::os::unix::fs::symlink;

            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap().join("logs");
            let sibling = root.with_extension("old");
            fs::create_dir(&root).unwrap();
            fs::create_dir(&sibling).unwrap();
            let special = root.join("a'$(printf INJECTED) *.log");
            let link = root.join("inside.log");
            let outside = sibling.join("outside.log");
            let escape = root.join("escape.log");
            let newline_target = root.join("line\n");
            let newline_link = root.join("newline.log");
            let keyword = r#"'$(printf INJECTED) *\t"#;
            fs::write(&outside, keyword).unwrap();
            fs::write(&newline_target, keyword).unwrap();
            symlink(&outside, &escape).unwrap();
            symlink(&special, &link).unwrap();
            symlink(&newline_target, &newline_link).unwrap();

            let script = SAMPLE_SCRIPT
                .replace("/data/logs", &shell_quote(root.to_str().unwrap()))
                .replace("command hostname", "printf '%s' log-node.test")
                .replace("command id -un", "printf '%s' logreader");
            // macOS 没有 procfs，且系统 AWK 不支持 NUL。替换探针，保留实际描述符读取。
            let script = if cfg!(target_os = "linux") {
                script
            } else {
                script
                    .replace("length($0)==3", "length($0)>0")
                    .replace("fd=/proc/self/fd/3", "fd=/dev/fd/3")
                    .replace("command readlink \"$fd\"", "printf '%s\\n' \"$path\"")
            };
            let execute_with_scope = |script: &str,
                                      user,
                                      paths: &[&std::path::Path],
                                      max_lines: usize,
                                      scope,
                                      needle: &str| {
                let mut command = Command::new("/bin/sh");
                command
                    .args([
                        "-c",
                        script,
                        "dev-dock",
                        ASSET,
                        user,
                        MARKER,
                        &max_lines.to_string(),
                        &MAX_SAMPLE_BYTES.to_string(),
                        &MAX_SAMPLE_LINE.to_string(),
                        SAMPLE_AWK,
                        needle,
                        scope,
                    ])
                    .args(paths);
                // 使用生产 PTY 的超时和进程组回收，避免夹具脚本阻塞测试套件。
                let mut pty = Pty::spawn(command).unwrap();
                pty.deadline = Instant::now() + Duration::from_secs(5);
                let mut frames = SampleFrames::new(MARKER, paths.len(), max_lines);
                pty.receive(ReceivePhase::Session, |data| {
                    assert!(!data
                        .windows(keyword.len())
                        .any(|window| window == keyword.as_bytes()));
                    frames.parse(data)
                })
                .map(Some)
            };
            let execute = |script: &str, user, paths: &[&std::path::Path], max_lines| {
                execute_with_scope(script, user, paths, max_lines, "1", keyword)
            };
            let binary_prefix = if cfg!(target_os = "linux") { "\0" } else { "" };
            fs::write(
                &special,
                format!("INJECTED x\n{binary_prefix}{keyword}\x1b\t\n{keyword}"),
            )
            .unwrap();
            let result = execute(&script, SYSTEM_USER, &[&special, &link], 3)
                .unwrap()
                .unwrap();
            assert_eq!(result.matched_lines, 4);
            assert_eq!(
                result.lines,
                [
                    format!("{keyword}\t"),
                    keyword.into(),
                    format!("{keyword}\t")
                ]
            );
            assert!(result.truncated);
            for invalid in [&escape, &outside, &newline_link, &root] {
                assert_eq!(
                    execute(&script, SYSTEM_USER, &[&special, invalid], 10),
                    Err(SAMPLE_FILE_ERROR.into())
                );
            }
            let unrestricted =
                execute_with_scope(&script, SYSTEM_USER, &[&outside], 10, "0", keyword)
                    .unwrap()
                    .unwrap();
            assert_eq!(unrestricted.lines, [keyword]);
            assert_eq!(unrestricted.matched_lines, 1);
            assert_eq!(
                execute(&script, "other-user", &[&special], 10),
                Err(TARGET_ERROR.into())
            );
            let fd_mismatch = script
                .replace(
                    "command readlink \"$fd\"",
                    "printf '%s\\n' /data/logs-old/raced.log",
                )
                .replace(
                    "printf '%s\\n' \"$path\"",
                    "printf '%s\\n' /data/logs-old/raced.log",
                );
            assert_eq!(
                execute(&fd_mismatch, SYSTEM_USER, &[&special], 10),
                Err(SAMPLE_FILE_ERROR.into())
            );

            fs::write(&special, format!("{keyword}\n").repeat(60)).unwrap();
            let result = execute(&script, SYSTEM_USER, &[&special, &link], 100)
                .unwrap()
                .unwrap();
            assert_eq!(result.matched_lines, 120);
            assert_eq!(result.lines.len(), 100);
            assert!(result.truncated);

            let long_line = format!("{keyword}{}\n", "a".repeat(MAX_SAMPLE_LINE));
            fs::write(&special, long_line.repeat(20)).unwrap();
            let result = execute(&script, SYSTEM_USER, &[&special, &link], 100)
                .unwrap()
                .unwrap();
            assert_eq!(result.matched_lines, 40);
            assert!(result
                .lines
                .iter()
                .all(|line| line.len() == MAX_SAMPLE_LINE));
            assert_eq!(
                result.lines.iter().map(String::len).sum::<usize>(),
                MAX_SAMPLE_BYTES
            );
            assert!(result.truncated);

            fs::write(&special, "0\nunmatched\n0").unwrap();
            let execute_status = |script: &str, paths: &[&std::path::Path]| {
                execute_with_scope(script, SYSTEM_USER, paths, 10, "1", "0")
            };
            let result = execute_status(&script, &[&special]).unwrap().unwrap();
            assert_eq!(result.matched_lines, 2);
            assert_eq!(result.lines, ["0", "0"]);
            assert!(!result.truncated);
            assert_eq!(
                execute(&script, SYSTEM_USER, &[&special], 10).unwrap(),
                Some(LogSample {
                    matched_lines: 0,
                    lines: vec![],
                    truncated: false,
                })
            );

            let grep = "GREP_OPTIONS= command grep -aF -e \"$needle\" <&3";
            assert!(script.contains(grep));
            let colliding = script.replace(grep, "printf 'X\\n0\\nX\\n'");
            let result = execute_status(&colliding, &[&special]).unwrap().unwrap();
            assert_eq!(result.matched_lines, 3);
            assert_eq!(result.lines, ["X", "0", "X"]);

            let trailer = "printf '%s\\n' \"$code\"";
            assert!(script.contains(trailer));
            for invalid in [":", "printf 'XX\\n'"] {
                let broken = script.replace(trailer, invalid);
                assert_eq!(
                    execute_status(&broken, &[&special]),
                    Err(SAMPLE_FILE_ERROR.into())
                );
            }

            // 先让第一个文件成功，再模拟第二个文件上的 grep 异常或矛盾退出状态。
            for (output, status) in [("partial 0\n", 2), ("partial 0\n", 1), ("", 0), ("", 127)] {
                let fake = format!(
                    "if [ \"$input\" = {} ]; then (printf %s {}; exit {status}); else {grep}; fi",
                    shell_quote(link.to_str().unwrap()),
                    shell_quote(output),
                );
                let broken = script.replace(grep, &fake);
                assert_eq!(
                    execute_status(&broken, &[&special, &link]),
                    Err(SAMPLE_FILE_ERROR.into())
                );
            }
        }

        #[test]
        fn ssh_terminal_type_submits_long_line_in_interactive_bash() {
            let (ssh, _) = openssh("jump.example", 2222, "tester", PASSWORD, false, false).unwrap();
            let term = ssh
                .get_envs()
                .find_map(|(key, value)| (key == "TERM").then_some(value).flatten())
                .unwrap();
            let mut bash = Command::new("/bin/bash");
            bash.args(["--noprofile", "--norc", "-i"])
                .env("INPUTRC", "/dev/null")
                .env("TERM", term)
                .env("PS1", "local shell> ")
                .env_remove("PROMPT_COMMAND");
            let mut pty = Pty::spawn(bash).unwrap();
            pty.deadline = Instant::now() + Duration::from_secs(3);
            pty.receive(ReceivePhase::Session, |data| {
                Ok(
                    (prompt_tail(data).as_deref().map(str::trim_end) == Some("local shell>"))
                        .then_some(()),
                )
            })
            .unwrap();

            // 令交互 Bash 解析一条与采样命令长度相当的命令，并核对最后的参数。
            let script = format!("[ \"${{#1}}\" = 2550 ] && token=$2; {FAKE_SAMPLE}");
            let command = format!(
                "/bin/sh -c {} dev-dock '{}' '{MARKER}'",
                shell_quote(&script),
                "x".repeat(2550)
            );
            let (sample, _) = sample_shell_with_timeout(
                &mut pty,
                &command,
                MARKER,
                1,
                10,
                Duration::from_secs(3),
            )
            .unwrap();
            assert_eq!(sample.matched_lines, 0);
        }

        #[test]
        fn paced_sample_preserves_early_frames_and_sends_exactly_one_line() {
            let command = build_sample_command(
                ASSET,
                SYSTEM_USER,
                true,
                &files(&["/data/logs/日志.log"]),
                "关键词",
                10,
                MARKER,
            )
            .unwrap();
            assert!(command.len() > 256);
            let mut pty = fake_client(&format!(
                "stty -icanon -echo min 1 time 0; token={MARKER}; {FAKE_SAMPLE} \
                 IFS= read -r actual && [ \"$actual\" = {} ] || exit 1; \
                 IFS= read -r verify && [ \"$verify\" = verify ] || exit 1; \
                 printf 'verified\\n'; IFS= read -r unused",
                shell_quote(&command)
            ));
            // 夹具保持静默，完整帧只能来自发送前已就绪的输出。
            pty.poll(libc::POLLIN, None).unwrap();
            let mut data = Vec::new();
            assert_eq!(
                pty.send_sample_line(&command, &mut data),
                Ok(command.len() + 1)
            );
            let received = pty.output;
            assert_eq!(received, data.len());
            assert!(data.ends_with(b"DEV_DOCK_mock-token_SAMPLE OK\r\n"));
            let mut frames = SampleFrames::new(MARKER, 1, 10);
            let sample = pty
                .receive_from(ReceivePhase::Session, data, |data| frames.parse(data))
                .unwrap();
            assert_eq!(sample.matched_lines, 0);
            assert_eq!(pty.output, received);

            pty.send_line("verify").unwrap();
            pty.receive(ReceivePhase::Session, |data| {
                Ok((data == b"verified\r\n").then_some(()))
            })
            .unwrap();
        }

        #[test]
        fn paced_sample_keeps_terminal_echo_from_during_write() {
            let command = format!(
                "{}中 dev-dock '{ASSET}' '{SYSTEM_USER}' '{MARKER}' {}日志",
                "x".repeat(SAMPLE_WRITE_CHUNK - 1),
                "y".repeat(300)
            );
            let mut chunks = sample_chunks(&command);
            assert_eq!(chunks.next().unwrap().len(), SAMPLE_WRITE_CHUNK - 1);
            assert!(chunks.next().unwrap().starts_with('中'));
            let mut pty = fake_client(
                "stty -icanon echo min 1 time 0; printf 'ready\\n'; IFS= read -r unused; IFS= read -r unused",
            );
            pty.receive(ReceivePhase::Session, |data| {
                Ok(data.ends_with(b"ready\r\n").then_some(()))
            })
            .unwrap();
            let mut early = Vec::new();
            pty.send_sample_line(&command, &mut early).unwrap();
            assert_eq!(early, command.as_bytes());
            let mut echo = CommandEcho::new(&command, MARKER);
            echo.observe(&early);
            assert!(echo.marker_seen && echo.tail_seen);
        }

        #[test]
        fn paced_sample_shares_output_limit_and_honors_cancel_timeout_and_close() {
            let command = "x".repeat(MAX_COMMAND);
            let mut pty = fake_client("printf 'ready\\n'; IFS= read -r unused");
            pty.poll(libc::POLLIN, None).unwrap();
            pty.output = MAX_OUTPUT;
            assert_eq!(
                pty.send_sample_line(&command, &mut Vec::new()),
                Err((OUTPUT_LIMIT_ERROR, 0))
            );

            let mut pty = fake_client("IFS= read -r unused");
            pty.timeout_error = SAMPLING_START_TIMEOUT_ERROR;
            pty.deadline = Instant::now() + Duration::from_millis(20);
            let (error, sent) = pty.send_sample_line(&command, &mut Vec::new()).unwrap_err();
            assert_eq!(error, SAMPLING_START_TIMEOUT_ERROR);
            assert!(sent < command.len());

            let mut pty = fake_client("printf 'ready\\n'; IFS= read -r unused");
            let cancelled = Arc::new(AtomicBool::new(false));
            pty.cancelled = Some(cancelled.clone());
            // 在首次写入后同步触发取消，不依赖 CI 调度后台线程的时机。
            let (error, sent) = pty
                .send_sample_line_with_write_observer(&command, &mut Vec::new(), |_| {
                    cancelled.store(true, Ordering::Release);
                })
                .unwrap_err();
            assert_eq!(error, CANCELLED_ERROR);
            assert!((1..=SAMPLE_WRITE_CHUNK).contains(&sent));

            let mut pty = fake_client("exit 0");
            pty._child.0.wait().unwrap();
            assert_eq!(
                pty.send_sample_line(&command, &mut Vec::new()),
                Err((HANDSHAKE_ERROR, 0))
            );
            let mut frames = SampleFrames::new(MARKER, 1, 10);
            assert_eq!(
                pty.receive_from(
                    ReceivePhase::Session,
                    b"DEV_DOCK_mock-token_SAMPLE BEGIN\r\n".to_vec(),
                    |data| frames.parse(data),
                ),
                Err(HANDSHAKE_ERROR.into())
            );
            assert!(frames.started);
        }

        #[test]
        fn sample_poll_observes_cancellation_while_pty_is_idle() {
            let mut pty = fake_client("IFS= read -r command; IFS= read -r unused");
            let cancelled = Arc::new(AtomicBool::new(false));
            pty.cancelled = Some(cancelled.clone());
            let started = Instant::now();
            let trigger = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                cancelled.store(true, Ordering::Release);
            });
            let result = sample_shell_with_timeout(
                &mut pty,
                "fake command",
                MARKER,
                1,
                10,
                SAMPLING_TIMEOUT,
            );
            trigger.join().unwrap();
            assert_eq!(result.err().as_deref(), Some(CANCELLED_ERROR));
            assert!(started.elapsed() < Duration::from_secs(2));
        }

        #[test]
        fn sampling_timeout_reports_only_redacted_write_and_echo_details() {
            let command = "fake dev-dock 'log-node.test' 'logreader' 'mock-token' '关键词' '/data/logs/private.log'";
            let total = command.len() + 1;
            let wait = Duration::from_millis(400);
            for (response, timeout, counts) in [
                ("", Duration::ZERO, "unchecked:unchecked"),
                (
                    "printf '\\nDEV_DOCK_stale_SAMPLE BEGIN\\n'; printf \"raw mock-token and 'mock-token\";",
                    wait,
                    "none:none",
                ),
                (
                    r#"printf '%s' "${command% *}";"#,
                    wait,
                    "seen:none",
                ),
                (
                    r#"printf '%s\nlog: %s\n' "${command% *}" "${command##* }";"#,
                    wait,
                    "seen:none",
                ),
                (
                    r#"printf 'log: %s\n' "${command##* }";"#,
                    wait,
                    "none:none",
                ),
                (
                    r#"printf '%s' "${command#* }";"#,
                    wait,
                    "seen:seen",
                ),
                (
                    "printf '\\nDEV_DOCK_mock-token_SAMPLE BEGIN\\n';",
                    wait,
                    "JumpSamplingTimeout",
                ),
            ] {
                let mut pty = fake_client(&format!(
                    "stty -echo; printf 'ready\\n'; IFS= read -r command; {response} IFS= read -r unused"
                ));
                pty.receive(ReceivePhase::Session, |data| {
                    Ok(data.ends_with(b"\n").then_some(()))
                })
                .unwrap();
                assert!(!pty.echo_enabled().unwrap());
                let expected = if counts == SAMPLING_TIMEOUT_ERROR {
                    counts.to_owned()
                } else {
                    let sent = if timeout.is_zero() { 0 } else { total };
                    format!("JumpSamplingStartTimeout:{sent}:{total}:{counts}")
                };
                let result = sample_shell_with_timeout(&mut pty, command, MARKER, 1, 10, timeout);
                assert_eq!(result.unwrap_err(), expected);
            }
        }

        #[test]
        fn command_tail_echo_requires_contiguous_bytes_across_reads() {
            let command = "fake dev-dock 'mock-token' 'logreader' 'mock-token' '关键词' '/data/logs/private.log'";
            let mut echo = CommandEcho::new(command, MARKER);
            let mut output = b"'mock-token' 'noise'\r\n".to_vec();
            echo.observe(&output);
            assert!(echo.marker_seen && !echo.tail_seen);
            let suffix = "'mock-token' '关键词' '/data/logs/private.log'".as_bytes();
            for (index, byte) in suffix.iter().enumerate() {
                output.push(*byte);
                echo.observe(&output);
                assert_eq!(echo.tail_seen, index + 1 == suffix.len());
            }
        }

        #[test]
        fn sampling_reports_command_only_for_verified_shell() {
            let cache = Cache::default();
            let key = session_key(ASSET, PASSWORD);
            let command_line = build_sample_command(
                ASSET,
                SYSTEM_USER,
                true,
                &["/data/logs/private.log".into()],
                "literal '关键词'",
                10,
                MARKER,
            )
            .unwrap();
            let captured = std::cell::RefCell::new(Vec::new());
            for (asset, result) in [
                ("wrong-node.test", Err(TARGET_ERROR.into())),
                (ASSET, Ok(0)),
            ] {
                let script = format!(
                    "{FAKE_AUTH} printf '\\nOpt> '; IFS= read -r asset; \
                     stty -icanon -echo min 1 time 0; printf '[{SYSTEM_USER}@{asset} ~]$ '; \
                     IFS= read -r cmd && [ \"$cmd\" = {} ] || exit 1; \
                     token={MARKER}; {FAKE_SAMPLE} IFS= read -r unused",
                    shell_quote(&command_line)
                );
                let sample = search_shell(
                    &cache,
                    &key,
                    Arc::new(AtomicBool::new(false)),
                    SampleRequest {
                        command_line: &command_line,
                        marker: MARKER,
                        file_count: 1,
                        max_lines: 10,
                    },
                    |cancelled| {
                        let mut pty = fake_client(&script);
                        pty.cancelled = Some(cancelled);
                        open_shell(&mut pty, PROMPT, PASSWORD, ASSET, SYSTEM_USER)?;
                        Ok(pty)
                    },
                    |command| captured.borrow_mut().push(command.to_owned()),
                );
                assert_eq!(sample.map(|sample| sample.matched_lines), result);
                if asset != ASSET {
                    assert!(captured.borrow().is_empty());
                }
            }
            assert_eq!(*captured.borrow(), [command_line]);
        }

        fn session_key(asset: &str, password: &str) -> SessionKey {
            SessionKey::new(
                "jump.example",
                22,
                "tester",
                password,
                false,
                asset,
                SYSTEM_USER,
            )
        }

        fn fake_search(
            cache: &Cache,
            marker: &str,
            opens: &mut usize,
        ) -> Result<LogSample, String> {
            let script = format!(
                "{FAKE_AUTH} printf '\\nOpt> '; IFS= read -r asset && [ \"$asset\" = {ASSET} ] || exit 1; \
                 printf '[{SYSTEM_USER}@{ASSET} ~]$ '; probe_host={ASSET}; \
                 while IFS= read -r cmd; do token=${{cmd##* }}; case $cmd in \
                 'sample failed') printf '\\nDEV_DOCK_failed_SAMPLE BEGIN\\nDEV_DOCK_failed_SAMPLE FILE\\n' ;; \
                 'sample stale-probe') probe_host=wrong-node.test; \
                    {FAKE_SAMPLE} printf '[{SYSTEM_USER}@{ASSET} ~]$ ' ;; \
                 'sample no-prompt') {FAKE_SAMPLE} : ;; \
                 'sample '*) {FAKE_SAMPLE} printf '[{SYSTEM_USER}@{ASSET} ~]$ ' ;; \
                 *'_READY '* ) printf '\\nDEV_DOCK_%s_READY %s {SYSTEM_USER}\\n[{SYSTEM_USER}@{ASSET} ~]$ ' \"$token\" \"$probe_host\" ;; \
                 *) exit 1 ;; esac; done"
            );
            let request = SampleRequest {
                command_line: &format!("sample {marker}"),
                marker,
                file_count: 1,
                max_lines: 10,
            };
            search_shell(
                cache,
                &session_key(ASSET, PASSWORD),
                Arc::new(AtomicBool::new(false)),
                request,
                |cancelled| {
                    *opens += 1;
                    let mut pty = fake_client(&script);
                    pty.cancelled = Some(cancelled);
                    open_shell(&mut pty, PROMPT, PASSWORD, ASSET, SYSTEM_USER)?;
                    Ok(pty)
                },
                |_| {},
            )
        }

        const FAKE_SAMPLE: &str = concat!(
            "printf '\\nDEV_DOCK_stale_SAMPLE BEGIN\\n'; ",
            "printf 'DEV_DOCK_%s_SAMPLE BEGIN\\nDEV_DOCK_%s_SAMPLE C 0\\nDEV_DOCK_%s_SAMPLE OK\\n' ",
            "\"$token\" \"$token\" \"$token\"; "
        );

        #[test]
        fn cached_pty_reuses_a_verified_target_and_drops_ambiguous_prompt() {
            let cache = Cache::default();
            let mut opens = 0;
            for marker in ["first", "second", "no-prompt"] {
                assert_eq!(
                    fake_search(&cache, marker, &mut opens)
                        .unwrap()
                        .matched_lines,
                    0
                );
            }
            assert_eq!(opens, 1);
            assert!(fake_search(&cache, "after", &mut opens).is_ok());
            assert_eq!(opens, 2);
            cache.clear();
            assert!(fake_search(&cache, "cleared", &mut opens).is_ok());
            assert_eq!(opens, 3);
        }

        #[test]
        fn failed_probe_reconnects_once_but_an_attempted_query_never_retries() {
            let cache = Cache::default();
            let mut opens = 0;
            assert!(fake_search(&cache, "stale-probe", &mut opens).is_ok());
            assert_eq!(opens, 1);
            assert!(fake_search(&cache, "fresh", &mut opens).is_ok());
            assert_eq!(opens, 2);
            assert_eq!(
                fake_search(&cache, "failed", &mut opens),
                Err(SAMPLE_FILE_ERROR.into())
            );
            assert_eq!(opens, 2);
            assert!(fake_search(&cache, "after-failure", &mut opens).is_ok());
            assert_eq!(opens, 3);
        }

        fn child_is_alive(id: libc::pid_t) -> bool {
            (unsafe { libc::kill(id, 0) }) == 0
        }

        #[test]
        fn cache_closes_on_target_or_credential_change_and_clear_invalidates_checked_out_pty() {
            let cache = Cache::default();
            let key = session_key(ASSET, PASSWORD);
            let (generation, _) = cache.take(&key);
            let pty = fake_client("IFS= read -r unused");
            let id = pty._child.0.id() as libc::pid_t;
            cache.store(generation, pty, IDLE_TIMEOUT);
            let (changed, none) = cache.take(&session_key("other-node.test", PASSWORD));
            assert!(none.is_none() && !child_is_alive(id));
            let pty = fake_client("IFS= read -r unused");
            let id = pty._child.0.id() as libc::pid_t;
            cache.store(changed, pty, IDLE_TIMEOUT);
            let (changed, none) = cache.take(&session_key("other-node.test", "new password"));
            assert!(none.is_none() && !child_is_alive(id));
            let pty = fake_client("IFS= read -r unused");
            let id = pty._child.0.id() as libc::pid_t;
            cache.store(changed, pty, IDLE_TIMEOUT);
            let (in_flight, session) = cache.take(&session_key("other-node.test", "new password"));
            cache.clear();
            cache.store(in_flight, session.unwrap(), IDLE_TIMEOUT);
            assert!(!child_is_alive(id));
        }

        #[test]
        fn idle_cache_actively_closes_pty_without_another_request() {
            let cache = Cache::default();
            let (generation, _) = cache.take(&session_key(ASSET, PASSWORD));
            let pty = fake_client("IFS= read -r unused");
            let id = pty._child.0.id() as libc::pid_t;
            let deadline = Instant::now() + Duration::from_secs(2);
            cache.store(generation, pty, Duration::from_millis(40));
            while child_is_alive(id) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(!child_is_alive(id));
        }

        fn fake_client(script: &str) -> Pty {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", script]);
            let mut pty = Pty::spawn(cmd).unwrap();
            pty.deadline = Instant::now() + Duration::from_secs(5);
            pty
        }

        const FAKE_AUTH: &str = concat!(
            "stty -echo; printf \"tester@jump.example's password: \"; ",
            "IFS= read -r password && [ \"$password\" = 'fake secret' ] || exit 1; stty echo; "
        );

        #[test]
        fn pty_simulates_sftp_listing_without_network() {
            let mut pty = fake_client(&format!(
                "{FAKE_AUTH} {}",
                concat!(
                    "printf '\\nsftp> '; IFS= read -r cmd && [ \"$cmd\" = 'ls -1 /' ] || exit 1; ",
                    "printf '/log-node.test\\nsftp> '; IFS= read -r unused"
                )
            ));
            assert_eq!(list_assets(&mut pty, PROMPT, PASSWORD).unwrap(), [ASSET]);
        }

        #[test]
        fn pty_reports_fixed_ssh_diagnostics_after_close() {
            for (diagnostic, code) in [
                (
                    "No ED25519 host key is known for jump.example and you have requested strict checking.",
                    "JumpHostKey",
                ),
                (
                    "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @",
                    "JumpHostKey",
                ),
                (
                    "Unable to negotiate with 192.0.2.1 port 22: no matching host key type found. Their offer: ssh-rsa",
                    "JumpLegacyRsa",
                ),
                (
                    "Unable to negotiate with 192.0.2.1 port 22: no matching host key type found. Their offer: ssh-rsa,ssh-dss",
                    "JumpHandshake",
                ),
                (
                    "Unable to negotiate with 192.0.2.1 port 22: no matching key exchange method found. Their offer: ssh-rsa",
                    "JumpHandshake",
                ),
                (
                    "ssh: Could not resolve hostname jump.example: nodename nor servname provided, or not known",
                    "JumpNetwork",
                ),
                (
                    "ssh: connect to host jump.example port 2222: Connection refused",
                    "JumpNetwork",
                ),
                (
                    "ssh: connect to host jump.example port 2222: Operation timed out",
                    "JumpTimeout",
                ),
                ("Permission denied", "JumpHandshake"),
                ("Connection closed", "JumpHandshake"),
            ] {
                let script = format!(
                    "printf '%s\\n' {} {}",
                    shell_quote(PASSWORD),
                    shell_quote(diagnostic)
                );
                assert_eq!(
                    list_assets(&mut fake_client(&script), PROMPT, PASSWORD),
                    Err(code.into())
                );
            }
        }

        #[test]
        fn pty_reports_denial_or_repeat_prompt_after_sending_password() {
            for response in [
                "printf 'tester@jump.example: Permission denied (password,keyboard-interactive).\\n'",
                "stty -echo; printf 'Password: '; IFS= read -r unused",
            ] {
                let script = format!("{FAKE_AUTH} printf '\\n'; {response}");
                assert_eq!(
                    list_assets(&mut fake_client(&script), PROMPT, PASSWORD),
                    Err("JumpAuthentication".into())
                );
            }
        }

        #[test]
        fn pty_distinguishes_sftp_start_and_listing_failures() {
            for (response, code) in [
                (
                    "printf 'subsystem request failed on channel 0\\nConnection closed\\n'",
                    "JumpSftpUnavailable",
                ),
                (
                    "printf 'Received message too long 1234\\n'",
                    "JumpSftpUnavailable",
                ),
                (
                    "printf 'sftp> '; IFS= read -r cmd; printf '/log-node.test\\n'",
                    "JumpSftpAssets",
                ),
                (
                    r#"printf 'sftp> '; IFS= read -r cmd; printf '%b' "/log-node.test\nCouldn't read directory: fake secret\nsftp> ""#,
                    "JumpSftpAssets",
                ),
            ] {
                let script = format!("{FAKE_AUTH} printf '\\n'; {response}");
                assert_eq!(
                    list_assets(&mut fake_client(&script), PROMPT, PASSWORD),
                    Err(code.into())
                );
            }
        }

        #[test]
        fn pty_reports_handshake_timeout() {
            let mut pty = fake_client("IFS= read -r unused");
            pty.deadline = Instant::now();
            assert_eq!(
                list_assets(&mut pty, PROMPT, PASSWORD),
                Err("JumpTimeout".into())
            );
        }

        #[test]
        fn pty_reports_session_timeout_during_login_and_asset_selection() {
            let mut pty = fake_client("IFS= read -r unused");
            pty.deadline = Instant::now();
            assert_eq!(
                open_shell(&mut pty, PROMPT, PASSWORD, ASSET, SYSTEM_USER),
                Err("JumpSessionTimeout".into())
            );

            let mut pty = fake_client(&format!(
                "{FAKE_AUTH} printf '\\nOpt> '; IFS= read -r asset; printf '\\n{PASSWORD}\\n'; IFS= read -r unused"
            ));
            pty.deadline = Instant::now() + Duration::from_millis(500);
            assert_eq!(
                open_shell(&mut pty, PROMPT, PASSWORD, ASSET, SYSTEM_USER),
                Err("JumpSessionTimeout".into())
            );

            let mut pty = fake_client(
                "printf 'ssh: connect to host private.example port 22: Connection timed out\\n'",
            );
            assert_eq!(
                open_shell(&mut pty, PROMPT, PASSWORD, ASSET, SYSTEM_USER),
                Err("JumpSessionTimeout".into())
            );
        }

        #[test]
        fn pty_starts_independent_sampling_timeout_after_verified_shell() {
            let mut pty = fake_client(&format!(
                "{FAKE_AUTH} printf '\\nOpt> '; IFS= read -r asset && [ \"$asset\" = log-node.test ] || exit 1; \
                 printf '[logreader@log-node.test ~]$ '; IFS= read -r cmd && [ \"$cmd\" = fake-command ] || exit 1; \
                 printf '\\nDEV_DOCK_{MARKER}_SAMPLE BEGIN\\nDEV_DOCK_{MARKER}_SAMPLE C 0\\nDEV_DOCK_{MARKER}_SAMPLE OK\\n'; IFS= read -r unused"
            ));
            let session_deadline = pty.deadline;
            open_shell(&mut pty, PROMPT, PASSWORD, ASSET, SYSTEM_USER).unwrap();
            assert_eq!(pty.deadline, session_deadline);
            pty.deadline = Instant::now();
            let started = Instant::now();
            assert_eq!(
                sample_shell_with_timeout(
                    &mut pty,
                    "fake-command",
                    MARKER,
                    1,
                    10,
                    SAMPLING_TIMEOUT,
                )
                .unwrap()
                .0,
                LogSample {
                    matched_lines: 0,
                    lines: vec![],
                    truncated: false,
                }
            );
            assert!(pty.deadline >= started + Duration::from_secs(85));
            assert!(pty.deadline <= Instant::now() + Duration::from_secs(85));

            pty.deadline = Instant::now();
            assert_eq!(
                pty.send_line("unused"),
                Err(SAMPLING_START_TIMEOUT_ERROR.into())
            );
        }

        #[test]
        fn pty_accepts_unlabelled_password_prompt_only_without_echo() {
            let script = format!(
                "{} printf '\\nOpt> '",
                FAKE_AUTH.replace(
                    "tester@jump.example's password:",
                    "\\033[33mPassword:\\033[0m"
                )
            );
            assert!(
                authenticate(&mut fake_client(&script), PROMPT, PASSWORD, "Opt>", false).is_ok()
            );
            let script = "printf 'Password: '; IFS= read -r ignored";
            assert_eq!(
                authenticate(&mut fake_client(script), PROMPT, PASSWORD, "Opt>", false),
                Err(HANDSHAKE_ERROR.into())
            );
        }

        #[test]
        fn pty_checks_exact_jump_selection_and_does_not_send_to_wrong_shell() {
            for (shown, accepted) in [
                ("[logreader@log-node.test ~]$", true),
                ("[logreader@other-node.test ~]$", false),
                ("Opt>", false),
            ] {
                let mut pty = fake_client(&format!(
                    "{FAKE_AUTH} printf '\\nOpt> '; IFS= read -r asset && [ \"$asset\" = log-node.test ] || exit 1; printf '%s ' {}; IFS= read -r ignored",
                    shell_quote(shown),
                ));
                assert_eq!(
                    open_shell(&mut pty, PROMPT, PASSWORD, ASSET, SYSTEM_USER),
                    if accepted {
                        Ok(())
                    } else {
                        Err(TARGET_ERROR.into())
                    }
                );
            }
        }
    }
}
