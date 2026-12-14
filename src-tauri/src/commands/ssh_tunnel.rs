//! SSH SOCKS 隧道的 Tauri 命令
//!
//! 由 CC Switch 自己托管 `ssh -N -D` 隧道，用于给指定上游域名提供海外出口。
//! 相关运行逻辑见 [`crate::ssh_tunnel`]。

use tauri::State;

use crate::ssh_tunnel::{self, SshTunnelConfig, TunnelStatus};
use crate::store::AppState;

/// 读取已保存的隧道配置
#[tauri::command]
pub fn ssh_tunnel_get_config(
    state: State<'_, AppState>,
) -> Result<Option<SshTunnelConfig>, String> {
    Ok(ssh_tunnel::load_config(&state.db))
}

/// 仅保存配置（不启动/不停止隧道）
#[tauri::command]
pub fn ssh_tunnel_save_config(
    state: State<'_, AppState>,
    config: SshTunnelConfig,
) -> Result<(), String> {
    ssh_tunnel::save_config(&state.db, &config)
}

/// 保存并启动隧道
#[tauri::command]
pub async fn ssh_tunnel_start(
    state: State<'_, AppState>,
    config: SshTunnelConfig,
) -> Result<TunnelStatus, String> {
    ssh_tunnel::save_config(&state.db, &config)?;
    ssh_tunnel::start(config).await
}

/// 停止隧道
#[tauri::command]
pub async fn ssh_tunnel_stop() -> Result<TunnelStatus, String> {
    Ok(ssh_tunnel::stop().await)
}

/// 查询隧道当前状态
#[tauri::command]
pub fn ssh_tunnel_status() -> Result<TunnelStatus, String> {
    Ok(ssh_tunnel::status())
}
