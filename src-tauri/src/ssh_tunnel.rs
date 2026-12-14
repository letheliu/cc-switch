//! SSH SOCKS 隧道管理器
//!
//! 由 CC Switch 自己拉起并守护一条 `ssh -N -D 127.0.0.1:<local_port>` 动态转发隧道，
//! 用于给「按上游域名命中」的请求提供海外出口（例如 OpenRouter 的 Anthropic 模型
//! 对部分区域返回 403，需要换出口才能访问）。
//!
//! 设计要点：
//! - 隧道不是全局代理。只有 `match_hosts` 命中的上游域名才会走这条 socks 隧道，
//!   其余请求保持原有直连或全局代理行为（见 `proxy::http_client::effective_proxy_for_url`）。
//! - 隧道进程由子进程托管，`kill_on_drop` + 守护任务保证 CC Switch 退出时不会残留 ssh。
//! - 端口就绪后才对外标记为 running，避免把「ssh 已启动但转发还没建立」误判为可用。

use once_cell::sync::OnceCell;
use serde::{Deserialize, Serialize};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;

/// 隧道配置在 settings 表中的存储键
pub const SETTINGS_KEY: &str = "ssh_tunnel_config";

/// 隧道启动后等待端口就绪的最长时间
const PORT_READY_TIMEOUT: Duration = Duration::from_secs(20);

/// 意外断线后的最大重连次数
const MAX_RESTARTS: u32 = 3;

fn default_ssh_port() -> u16 {
    22
}

fn default_local_port() -> u16 {
    17890
}

/// 隧道配置
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshTunnelConfig {
    /// 是否在 CC Switch 启动时自动拉起
    #[serde(default)]
    pub enabled: bool,
    /// 远端主机
    #[serde(default)]
    pub host: String,
    /// 远端 SSH 端口
    #[serde(default = "default_ssh_port")]
    pub ssh_port: u16,
    /// 登录用户名
    #[serde(default)]
    pub user: String,
    /// 私钥路径（留空则用 ssh 默认身份，配合 BatchMode 需要已配置免密）
    #[serde(default)]
    pub identity_file: Option<String>,
    /// 本地监听端口
    #[serde(default = "default_local_port")]
    pub local_port: u16,
    /// 只有这些上游域名（含子域）才走隧道；为空表示不代理任何域名
    #[serde(default)]
    pub match_hosts: Vec<String>,
    /// 是否让 Codex 官方直连也自动经本地代理走此 SSH 隧道
    ///
    /// 开启且隧道运行时：
    /// 1) 自动把 `chatgpt.com`、`api.openai.com`、`auth.openai.com` 纳入隧道命中域名；
    /// 2) 自动拉起本地代理并将官方 Codex 的 `config.toml` 路由到 `OfficialProxy`（不改会话分桶、保留官方登录）。
    #[serde(default)]
    pub codex_direct_via_tunnel: bool,
    /// 追加给 ssh 的额外参数
    #[serde(default)]
    pub extra_args: Vec<String>,
}

impl Default for SshTunnelConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            ssh_port: default_ssh_port(),
            user: String::new(),
            identity_file: None,
            local_port: default_local_port(),
            match_hosts: vec!["openrouter.ai".to_string()],
            codex_direct_via_tunnel: false,
            extra_args: Vec::new(),
        }
    }
}

/// 隧道运行状态（返回给前端）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatus {
    /// disabled | starting | running | stopped | error
    pub state: String,
    pub pid: Option<u32>,
    pub local_port: Option<u16>,
    pub socks_url: Option<String>,
    pub match_hosts: Vec<String>,
    #[serde(default)]
    pub codex_direct_via_tunnel: bool,
    pub last_error: Option<String>,
    pub restarts: u32,
}

impl Default for TunnelStatus {
    fn default() -> Self {
        Self {
            state: "disabled".to_string(),
            pid: None,
            local_port: None,
            socks_url: None,
            match_hosts: Vec::new(),
            codex_direct_via_tunnel: false,
            last_error: None,
            restarts: 0,
        }
    }
}

/// 开启「Codex 官方直连走 SSH 隧道」时自动纳入隧道的官方域名
const CODEX_OFFICIAL_TUNNEL_HOSTS: &[&str] = &["chatgpt.com", "api.openai.com", "auth.openai.com"];

/// 已就绪的隧道快照（供同步快速读取）
#[derive(Debug, Clone)]
struct ActiveTunnel {
    local_port: u16,
    match_hosts: Vec<String>,
    codex_direct_via_tunnel: bool,
}

impl ActiveTunnel {
    fn socks_url(&self) -> String {
        format!("socks5h://127.0.0.1:{}", self.local_port)
    }

    fn host_matches_pattern(host: &str, raw: &str) -> bool {
        let token = raw.trim().to_ascii_lowercase();
        if token.is_empty() {
            return false;
        }
        if token == "*" {
            return true;
        }
        let token = token
            .trim_start_matches("*.")
            .trim_start_matches('.')
            .trim_end_matches('.');
        host == token || host.ends_with(&format!(".{token}"))
    }

    /// 域名是否命中（支持 `*`、`*.example.com`、`.example.com`、裸域后缀）
    fn matches(&self, host: &str) -> bool {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if self.codex_direct_via_tunnel
            && CODEX_OFFICIAL_TUNNEL_HOSTS
                .iter()
                .any(|pattern| Self::host_matches_pattern(&host, pattern))
        {
            return true;
        }
        self.match_hosts
            .iter()
            .any(|raw| Self::host_matches_pattern(&host, raw))
    }
}

fn active_cell() -> &'static RwLock<Option<ActiveTunnel>> {
    static CELL: OnceCell<RwLock<Option<ActiveTunnel>>> = OnceCell::new();
    CELL.get_or_init(|| RwLock::new(None))
}

fn status_cell() -> &'static RwLock<TunnelStatus> {
    static CELL: OnceCell<RwLock<TunnelStatus>> = OnceCell::new();
    CELL.get_or_init(|| RwLock::new(TunnelStatus::default()))
}

fn handle_cell() -> &'static AsyncMutex<Option<JoinHandle<()>>> {
    static CELL: OnceCell<AsyncMutex<Option<JoinHandle<()>>>> = OnceCell::new();
    CELL.get_or_init(|| AsyncMutex::new(None))
}

fn stop_flag() -> &'static Arc<AtomicBool> {
    static CELL: OnceCell<Arc<AtomicBool>> = OnceCell::new();
    CELL.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

fn update_status<F: FnOnce(&mut TunnelStatus)>(f: F) {
    if let Ok(mut guard) = status_cell().write() {
        f(&mut guard);
    }
}

/// 当前状态快照
pub fn status() -> TunnelStatus {
    status_cell().read().map(|g| g.clone()).unwrap_or_default()
}

/// 隧道是否已就绪
#[allow(dead_code)]
pub fn is_running() -> bool {
    active_cell().read().map(|g| g.is_some()).unwrap_or(false)
}

/// 隧道已就绪且开启了「Codex 官方直连走 SSH 隧道」
pub fn codex_direct_via_tunnel_active() -> bool {
    active_cell()
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|t| t.codex_direct_via_tunnel))
        .unwrap_or(false)
}

/// 隧道运行中动态更新路由规则（match_hosts 与 codex_direct_via_tunnel），无需重启 ssh
pub fn update_active_routing(cfg: &SshTunnelConfig) {
    if let Ok(mut guard) = active_cell().write() {
        if let Some(active) = guard.as_mut() {
            active.match_hosts = cfg.match_hosts.clone();
            active.codex_direct_via_tunnel = cfg.codex_direct_via_tunnel;
        }
    }
    update_status(|s| {
        s.match_hosts = cfg.match_hosts.clone();
        s.codex_direct_via_tunnel = cfg.codex_direct_via_tunnel;
    });
}

/// 若给定 URL 的 host 命中隧道规则，返回该隧道的 socks 地址
///
/// 这是「只有 OpenRouter 走代理」的实现点：按上游域名判定，与 provider 无关，
/// 因此换 provider 名称、加新 provider 都不会影响判定结果。
pub fn socks_proxy_for_url(url: &str) -> Option<String> {
    let guard = active_cell().read().ok()?;
    let active = guard.as_ref()?;
    let host = url::Url::parse(url).ok()?.host_str()?.to_string();
    if active.matches(&host) {
        Some(active.socks_url())
    } else {
        None
    }
}

/// 从数据库读取配置
pub fn load_config(db: &crate::database::Database) -> Option<SshTunnelConfig> {
    db.get_setting(SETTINGS_KEY).ok().flatten().and_then(|raw| {
        match serde_json::from_str::<SshTunnelConfig>(&raw) {
            Ok(cfg) => Some(cfg),
            Err(e) => {
                log::warn!("[SshTunnel] 配置解析失败，忽略: {e}");
                None
            }
        }
    })
}

/// 保存配置到数据库
pub fn save_config(db: &crate::database::Database, cfg: &SshTunnelConfig) -> Result<(), String> {
    let raw = serde_json::to_string(cfg).map_err(|e| format!("序列化隧道配置失败: {e}"))?;
    db.set_setting(SETTINGS_KEY, &raw)
        .map_err(|e| format!("保存隧道配置失败: {e}"))
}

fn validate(cfg: &SshTunnelConfig) -> Result<(), String> {
    if cfg.host.trim().is_empty() {
        return Err("远端主机不能为空".to_string());
    }
    if cfg.user.trim().is_empty() {
        return Err("登录用户名不能为空".to_string());
    }
    if cfg.local_port == 0 {
        return Err("本地端口无效".to_string());
    }
    // 避免与 CC Switch 自身的本地代理端口冲突
    if cfg.local_port == crate::proxy::http_client::get_proxy_port() {
        return Err(format!(
            "本地端口 {} 与 CC Switch 本地代理端口冲突，请更换",
            cfg.local_port
        ));
    }
    Ok(())
}

fn ssh_binary() -> String {
    #[cfg(windows)]
    {
        let candidate = r"C:\Windows\System32\OpenSSH\ssh.exe";
        if std::path::Path::new(candidate).exists() {
            return candidate.to_string();
        }
    }
    "ssh".to_string()
}

fn spawn_ssh(cfg: &SshTunnelConfig) -> Result<Child, String> {
    let mut command = Command::new(ssh_binary());
    command
        .arg("-N")
        .arg("-D")
        .arg(format!("127.0.0.1:{}", cfg.local_port))
        .arg("-p")
        .arg(cfg.ssh_port.to_string())
        .arg("-o")
        .arg("ServerAliveInterval=30")
        .arg("-o")
        .arg("ServerAliveCountMax=3")
        .arg("-o")
        .arg("ExitOnForwardFailure=yes")
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("StrictHostKeyChecking=accept-new")
        .arg("-o")
        .arg("ConnectTimeout=15");

    if let Some(identity) = cfg
        .identity_file
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        command.arg("-i").arg(identity);
    }

    for extra in &cfg.extra_args {
        if !extra.trim().is_empty() {
            command.arg(extra);
        }
    }

    command.arg(format!("{}@{}", cfg.user.trim(), cfg.host.trim()));

    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        // CC Switch 退出/任务被 abort 时连带回收 ssh，避免残留进程
        .kill_on_drop(true);

    // 不弹黑框
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);

    command
        .spawn()
        .map_err(|e| format!("无法启动 ssh（{}）: {e}", ssh_binary()))
}

/// 等待本地端口可连接（即转发已建立）
async fn wait_port(port: u16, timeout: Duration) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "隧道端口 {port} 在 {}s 内未就绪",
                timeout.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// 守护任务：拉起 ssh、等待端口就绪、断线重连
async fn supervise(cfg: SshTunnelConfig) {
    let mut attempt: u32 = 0;

    loop {
        if stop_flag().load(Ordering::SeqCst) {
            break;
        }

        let mut child = match spawn_ssh(&cfg) {
            Ok(child) => child,
            Err(err) => {
                update_status(|s| {
                    s.state = "error".to_string();
                    s.last_error = Some(err.clone());
                    s.pid = None;
                    s.socks_url = None;
                });
                log::error!("[SshTunnel] {err}");
                return;
            }
        };

        let pid = child.id();
        log::info!(
            "[SshTunnel] ssh 已启动 pid={:?} {}@{}:{} → 127.0.0.1:{}",
            pid,
            cfg.user,
            cfg.host,
            cfg.ssh_port,
            cfg.local_port
        );

        // 收集 stderr 末尾内容，用于失败时给出可读原因
        let stderr_tail = Arc::new(RwLock::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let line = line.trim().to_string();
                    if line.is_empty() {
                        continue;
                    }
                    log::warn!("[SshTunnel] ssh: {line}");
                    if let Ok(mut guard) = tail.write() {
                        guard.push_str(&line);
                        guard.push('\n');
                        if guard.len() > 2000 {
                            let keep_from = guard.len() - 1500;
                            let keep = guard[keep_from..].to_string();
                            *guard = keep;
                        }
                    }
                }
            });
        }

        match wait_port(cfg.local_port, PORT_READY_TIMEOUT).await {
            Ok(()) => {
                if let Ok(mut guard) = active_cell().write() {
                    *guard = Some(ActiveTunnel {
                        local_port: cfg.local_port,
                        match_hosts: cfg.match_hosts.clone(),
                        codex_direct_via_tunnel: cfg.codex_direct_via_tunnel,
                    });
                }
                update_status(|s| {
                    s.state = "running".to_string();
                    s.pid = pid;
                    s.local_port = Some(cfg.local_port);
                    s.socks_url = Some(format!("socks5h://127.0.0.1:{}", cfg.local_port));
                    s.match_hosts = cfg.match_hosts.clone();
                    s.codex_direct_via_tunnel = cfg.codex_direct_via_tunnel;
                    s.last_error = None;
                    s.restarts = 0;
                });
                log::info!(
                    "[SshTunnel] 隧道就绪 socks5h://127.0.0.1:{}，命中域名: {:?}，codex_direct_via_tunnel={}",
                    cfg.local_port,
                    cfg.match_hosts,
                    cfg.codex_direct_via_tunnel
                );
            }
            Err(err) => {
                let tail = stderr_tail
                    .read()
                    .map(|g| g.trim().to_string())
                    .unwrap_or_default();
                let detail = if tail.is_empty() {
                    err
                } else {
                    format!("{err}（ssh: {tail}）")
                };
                let _ = child.kill().await;
                if let Ok(mut guard) = active_cell().write() {
                    *guard = None;
                }
                update_status(|s| {
                    s.state = "error".to_string();
                    s.pid = None;
                    s.socks_url = None;
                    s.last_error = Some(detail.clone());
                });
                log::error!("[SshTunnel] 启动失败: {detail}");
                return;
            }
        }

        // 端口就绪后等待进程退出（正常情况会一直阻塞在这里）
        let _ = child.wait().await;
        if let Ok(mut guard) = active_cell().write() {
            *guard = None;
        }
        update_status(|s| {
            s.pid = None;
            s.socks_url = None;
        });

        if stop_flag().load(Ordering::SeqCst) {
            update_status(|s| {
                s.state = "stopped".to_string();
            });
            return;
        }

        attempt += 1;
        if attempt > MAX_RESTARTS {
            let tail = stderr_tail
                .read()
                .map(|g| g.trim().to_string())
                .unwrap_or_default();
            update_status(|s| {
                s.state = "error".to_string();
                s.last_error = Some(if tail.is_empty() {
                    format!("ssh 连接已断开，重试 {MAX_RESTARTS} 次后放弃")
                } else {
                    format!("ssh 连接已断开（{tail}），重试 {MAX_RESTARTS} 次后放弃")
                });
                s.restarts = attempt;
            });
            log::error!("[SshTunnel] 重连次数耗尽，停止守护");
            return;
        }

        update_status(|s| {
            s.state = "starting".to_string();
            s.restarts = attempt;
        });
        let backoff = Duration::from_secs(u64::from(attempt) * 2);
        log::warn!(
            "[SshTunnel] ssh 已退出，{}s 后重连（第 {}/{} 次）",
            backoff.as_secs(),
            attempt,
            MAX_RESTARTS
        );
        tokio::time::sleep(backoff).await;
    }
}

/// 启动隧道（会先停掉已有实例）
pub async fn start(cfg: SshTunnelConfig) -> Result<TunnelStatus, String> {
    validate(&cfg)?;
    stop().await;

    stop_flag().store(false, Ordering::SeqCst);
    update_status(|s| {
        s.state = "starting".to_string();
        s.pid = None;
        s.socks_url = None;
        s.local_port = Some(cfg.local_port);
        s.match_hosts = cfg.match_hosts.clone();
        s.codex_direct_via_tunnel = cfg.codex_direct_via_tunnel;
        s.last_error = None;
        s.restarts = 0;
    });

    {
        let mut guard = handle_cell().lock().await;
        *guard = Some(tokio::spawn(supervise(cfg.clone())));
    }

    // 等待就绪/失败，最多比端口等待再多留一点余量
    let deadline = tokio::time::Instant::now() + PORT_READY_TIMEOUT + Duration::from_secs(5);
    loop {
        let snapshot = status();
        if snapshot.state == "running" {
            return Ok(snapshot);
        }
        if snapshot.state == "error" {
            stop().await;
            return Err(snapshot
                .last_error
                .unwrap_or_else(|| "隧道启动失败".to_string()));
        }
        if tokio::time::Instant::now() >= deadline {
            stop().await;
            return Err("隧道启动超时".to_string());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// 停止隧道
pub async fn stop() -> TunnelStatus {
    stop_flag().store(true, Ordering::SeqCst);

    if let Some(handle) = handle_cell().lock().await.take() {
        handle.abort();
    }

    // abort 后子进程因 kill_on_drop 被回收；这里再兜底清一次状态
    if let Ok(mut guard) = active_cell().write() {
        *guard = None;
    }
    update_status(|s| {
        s.pid = None;
        s.socks_url = None;
        if s.state != "disabled" {
            s.state = "stopped".to_string();
        }
    });
    log::info!("[SshTunnel] 隧道已停止");
    status()
}

/// 同步 Codex 官方直连的 SSH 隧道路由：
/// - 若隧道运行中且开启了 `codex_direct_via_tunnel`：确保本地代理已启动，并重写当前官方 Codex live 配置为 `OfficialProxy`；
/// - 否则：重写当前官方 Codex live 配置，恢复为原生官方直连。
///
/// 仅在当前 Codex 供应商为官方卡且未处于代理接管模式时修改 live（`reapply_current_codex_official_live` 内部已保证）。
pub async fn sync_codex_direct_route(state: &crate::store::AppState) -> Result<(), String> {
    if codex_direct_via_tunnel_active() && !state.proxy_service.is_running().await {
        log::info!("[SshTunnel] Codex 官方直连走 SSH 隧道已激活，自动启动本地代理服务");
        state
            .proxy_service
            .start()
            .await
            .map_err(|e| format!("自动启动本地代理服务失败: {e}"))?;
    }

    crate::services::provider::reapply_current_codex_official_live(state)
        .map(|applied| {
            if applied {
                log::info!(
                    "[SshTunnel] 已同步 Codex 官方直连路由 (codex_direct_via_tunnel_active={})",
                    codex_direct_via_tunnel_active()
                );
            }
        })
        .map_err(|e| format!("同步 Codex 官方直连路由失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_direct_flag_matches_official_openai_domains() {
        let off = ActiveTunnel {
            local_port: 17890,
            match_hosts: vec!["openrouter.ai".to_string()],
            codex_direct_via_tunnel: false,
        };
        assert!(off.matches("openrouter.ai"));
        assert!(!off.matches("chatgpt.com"));
        assert!(!off.matches("api.openai.com"));
        assert!(!off.matches("auth.openai.com"));

        let on = ActiveTunnel {
            local_port: 17890,
            match_hosts: vec!["openrouter.ai".to_string()],
            codex_direct_via_tunnel: true,
        };
        assert!(on.matches("openrouter.ai"));
        assert!(on.matches("chatgpt.com"));
        assert!(on.matches("ab.chatgpt.com"));
        assert!(on.matches("api.openai.com"));
        assert!(on.matches("auth.openai.com"));
        assert!(!on.matches("example.com"));
    }

    #[test]
    fn config_deserializes_without_codex_direct_field() {
        let raw = r#"{"enabled":true,"host":"1.2.3.4","user":"root"}"#;
        let cfg: SshTunnelConfig = serde_json::from_str(raw).unwrap();
        assert!(!cfg.codex_direct_via_tunnel);
    }
}
