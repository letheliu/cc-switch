# Codex 官方直连走 SSH 隧道设计（方案 A）

## 背景与目标
当用户的常规代理节点（如公共机场 IP）被 OpenAI 限流返回 `server_overloaded` 时，Codex 桌面端在「官方直连」模式下无法直接复用 CC Switch 的 SSH 隧道（且 Windows MSIX 版 Codex 桌面端难以通过环境变量单独指定代理）。

本改动在 CC Switch 现有 SSH 隧道与 Codex `OfficialProxy` 能力之上，新增「Codex 官方直连走 SSH 隧道」开关，让 Codex 官方请求在不改 Windows 系统代理、不丢会话历史、保留原 ChatGPT 登录态的前提下走 SSH 隧道出口。

## 方案选择
- **方案 A（采用）**：复用 `OfficialProxy` + SSH 隧道开关。开启且隧道运行时，自动将 `chatgpt.com` / `api.openai.com` / `auth.openai.com` 纳入隧道命中域名，确保本地代理运行，并将官方 Codex 的 `~/.codex/config.toml` 路由写入为 `OfficialProxy`（走本地 `127.0.0.1:<proxy_port>/v1` → `RequestForwarder` → SSH 隧道）；关闭开关、停止隧道或退出 CC Switch 时自动恢复原生官方直连。
- **方案 B（放弃）**：内置 HTTP→SOCKS5 代理并接管 Windows 系统代理。会与用户现有的系统代理客户端冲突，且 MSIX 桌面端环境变量方式不可靠。

## 改动清单
1. **`src-tauri/src/ssh_tunnel.rs`**：
   - `SshTunnelConfig` 新增 `codex_direct_via_tunnel: bool`（默认 `false`，`#[serde(default)]` 向后兼容）。
   - `ActiveTunnel` 与 `TunnelStatus` 增加 `codex_direct_via_tunnel: bool`。
   - 新增 `codex_direct_via_tunnel_active() -> bool`（隧道运行中且开关为 true）。
   - `ActiveTunnel::matches`：当 `codex_direct_via_tunnel == true` 时，自动匹配 `chatgpt.com`、`api.openai.com`、`auth.openai.com`。
2. **`src-tauri/src/services/provider/codex_direct.rs`**：
   - `plan()` 中 `Target::Direct(Some(provider))` 的 `Route::Official` 分支：若 `crate::ssh_tunnel::codex_direct_via_tunnel_active()` 为 true，则写出 `RouteWrite::OfficialProxy { base_url: configured_proxy_base_url(db), unified: crate::settings::unify_codex_session_history() }`。
3. **`src-tauri/src/commands/ssh_tunnel.rs` 与 `src-tauri/src/lib.rs`**：
   - 新增同步辅助函数 `sync_codex_direct_tunnel_route(&AppState)`：若 `codex_direct_via_tunnel_active()` 为 true 且本地代理未运行，则先启动 `state.proxy_service.start().await`；随后调用 `ProviderService::reapply_current_codex_official_live(state)` 使 `~/.codex/config.toml` 即时生效或恢复。
   - 在 `ssh_tunnel_start`、`ssh_tunnel_stop`、`ssh_tunnel_save_config`（若隧道运行中动态切换了开关）、应用启动自动拉起隧道成功后、以及 `cleanup_before_exit` 中调用同步与恢复。
4. **Codex 官方 HTTP 请求补齐走隧道**：
   - `src-tauri/src/services/provider/codex_official_models.rs`
   - `src-tauri/src/services/codex_oauth_models.rs`
   - `src-tauri/src/proxy/providers/codex_oauth_auth.rs`
   将上述 3 处的 `http_client::get()` 改为 `http_client::client_for(http_client::effective_proxy_for_url(&url).as_deref())`。
5. **前端与 i18n**：
   - `src/lib/api/sshTunnel.ts`：`SshTunnelConfig` 与 `TunnelStatus` 增加 `codexDirectViaTunnel`。
   - `src/components/settings/SshTunnelSettings.tsx`：新增「Codex 官方直连走 SSH 隧道」开关及说明文案。
   - `src/i18n/locales/{zh,zh-TW,en,ja}.json`：补充对应翻译键。

## 验证
- Rust 单元测试：`cargo test`（覆盖 `ssh_tunnel` 域名匹配与 `codex_direct` 路由投影测试）。
- 前端类型检查：`npm run typecheck`（或 `npx tsc --noEmit`）。
