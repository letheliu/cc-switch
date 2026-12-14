/**
 * SSH SOCKS 隧道 API
 *
 * 由 CC Switch 自己维护一条 `ssh -N -D` 动态转发隧道，只让命中的上游域名
 * 走这条路（用于绕开 OpenRouter 等上游的区域限制），其余请求不受影响。
 */

import { invoke } from "@tauri-apps/api/core";

/** 隧道配置 */
export interface SshTunnelConfig {
  /** 是否在 CC Switch 启动时自动拉起 */
  enabled: boolean;
  /** 远端主机 */
  host: string;
  /** 远端 SSH 端口 */
  sshPort: number;
  /** 登录用户名 */
  user: string;
  /** 私钥路径，留空则使用 ssh 默认身份（需已配置免密） */
  identityFile?: string | null;
  /** 本地 socks 监听端口 */
  localPort: number;
  /** 只有命中的上游域名才走隧道 */
  matchHosts: string[];
  /** Codex 官方直连也自动经本地代理走此 SSH 隧道 */
  codexDirectViaTunnel: boolean;
  /** 追加给 ssh 的额外参数 */
  extraArgs: string[];
}

/** 隧道运行状态 */
export interface TunnelStatus {
  /** disabled | starting | running | stopped | error */
  state: string;
  pid: number | null;
  localPort: number | null;
  socksUrl: string | null;
  matchHosts: string[];
  codexDirectViaTunnel: boolean;
  lastError: string | null;
  restarts: number;
}

function toError(error: unknown): Error {
  return new Error(typeof error === "string" ? error : String(error));
}

/** 读取已保存的隧道配置 */
export async function getSshTunnelConfig(): Promise<SshTunnelConfig | null> {
  return invoke<SshTunnelConfig | null>("ssh_tunnel_get_config");
}

/** 仅保存配置 */
export async function saveSshTunnelConfig(
  config: SshTunnelConfig,
): Promise<void> {
  try {
    await invoke("ssh_tunnel_save_config", { config });
  } catch (error) {
    throw toError(error);
  }
}

/** 保存并启动隧道 */
export async function startSshTunnel(
  config: SshTunnelConfig,
): Promise<TunnelStatus> {
  try {
    return await invoke<TunnelStatus>("ssh_tunnel_start", { config });
  } catch (error) {
    throw toError(error);
  }
}

/** 停止隧道 */
export async function stopSshTunnel(): Promise<TunnelStatus> {
  try {
    return await invoke<TunnelStatus>("ssh_tunnel_stop");
  } catch (error) {
    throw toError(error);
  }
}

/** 查询隧道状态 */
export async function getSshTunnelStatus(): Promise<TunnelStatus> {
  return invoke<TunnelStatus>("ssh_tunnel_status");
}
