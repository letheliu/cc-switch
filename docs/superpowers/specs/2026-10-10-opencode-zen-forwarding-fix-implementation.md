# OpenCode Go 转发修复 —— 实施文档

> **给实施 Agent 的任务书**。目标：让 CC Switch 自身的本地路由服务能把 Claude Desktop 的请求正确转发到 OpenCode Go，解决 HTTP 401「缺少 API 密钥」。
>
> 仓库：`F:\MyProjects\cc-switch`　分支：`main`　基线 commit：`ef24a019`（v4.0.6）
> 约束：**只做本文档列出的改动，不要顺手重构、不要改额度查询、不要动前端**（除非本文档明确要求）。

---

## 1. 现象与已确认的根因

### 1.1 现象

Claude Desktop 选 OpenCode Go 供应商后，Code 标签页报错：

- `Couldn’t sign in to Gateway`
- `The configured API key was rejected by the inference provider`

### 1.2 日志证据

`%USERPROFILE%\.cc-switch\logs\cc-switch.log` 第 279-280 行（2026-10-10 09:34:29，v4.0.6 升级后）：

```
[2026-10-10][09:34:28][INFO][cc_switch_lib::proxy::forwarder] [Claude] >>> 请求目标: https://opencode.ai/zen/go/v1/messages (model=claude-haiku-5-5)
[2026-10-10][09:34:29][WARN][cc_switch_lib::proxy::forwarder] [claude-desktop] [FWD-003] Provider OpenCode Go 请求失败: 上游 HTTP 401: 缺少 API 密钥。
```

### 1.3 当前供应商配置

`~/.cc-switch/cc-switch.db` → `providers` 表，`app_type = 'claude-desktop'`，`name = 'OpenCode Go'`：

```json
{
  "id": "da912f70-dbae-4cea-9d2c-3c4be74f84a5",
  "settingsConfig": {
    "env": {
      "ANTHROPIC_BASE_URL": "https://opencode.ai/zen/go",
      "ANTHROPIC_AUTH_TOKEN": "oc_sk_..."
    }
  },
  "meta": {
    "claudeDesktopMode": "proxy",
    "claudeDesktopModelRoutes": {
      "claude-haiku-4-5": { "model": "claude-haiku-5-5", "labelOverride": "Haiku 5.5" },
      "claude-opus-5":   { "model": "deepseek-v4.1-flash", "labelOverride": "Opus 5.5", "supports1m": true },
      "claude-sonnet-5": { "model": "deepseek-v4.1-flash", "labelOverride": "Sonnet 5.5", "supports1m": true },
      "claude-fable-5":  { "model": "glm-5.3", "labelOverride": "Fable 5.5" }
    },
    "apiFormat": "anthropic",
    "usage_script": { "templateType": "token_plan", "codingPlanProvider": "opencode_go", ... }
  }
}
```

### 1.4 v4.0.6 已经做对的部分（**不要重复实现**）

`src-tauri/src/proxy/forwarder.rs` 里已有 OpenCode 专项支持：

| 已有能力 | 位置 | 说明 |
|---|---|---|
| `is_opencode_upstream()` | 第 58-65 行 | host == `opencode.ai` 或以 `.opencode.ai` 结尾 |
| `x-opencode-session` 注入 | 第 2338-2354 行 | 解决上游 `400 MissingSessionID` |
| fallback User-Agent | 第 2325-2331 行 | 无 UA 时补 `cc-switch/<version>`，解决 Cloudflare 403 |

**证据**：`grep -rn "opencode" src-tauri/src/proxy/` 在整个 `proxy/` 目录只命中 `forwarder.rs` 的这两处，**没有任何鉴权相关代码**。

### 1.5 真正的根因（缺失的那一半）

**v4.0.6 没有为 opencode 上游注入 `x-api-key`。** 完整因果链：

1. 配置用的是 `ANTHROPIC_AUTH_TOKEN`（而非 `ANTHROPIC_API_KEY`）
2. → `ClaudeAdapter::infer_anthropic_auth_strategy()`（`src-tauri/src/proxy/providers/claude.rs:685-703`）中 `has_value("ANTHROPIC_AUTH_TOKEN")` 命中 → 返回 `AuthStrategy::ClaudeAuth`
3. → `ClaudeAdapter::get_auth_headers()`（`claude.rs:882-928`）中 `AuthStrategy::ClaudeAuth` 分支为 `vec![(authorization, "Bearer <key>")]`，**只下发这一个头**
4. → 上游 `https://opencode.ai/zen/go/v1/messages` **只认 `x-api-key`**，收到 `Authorization: Bearer` 视同无凭据
5. → `HTTP 401 缺少 API 密钥。`

对照证据：用户自行搭建的 `127.0.0.1:15722` 转发层之所以正常工作，正是因为它**同时下发了两种鉴权头**——`x-api-key` 与 `authorization`。

### 1.6 上游的鉴权约定（实测，不可更改）

| 端点 | 鉴权要求 |
|---|---|
| `POST /zen/go/v1/messages` | **仅**认 `x-api-key` |
| `POST /zen/go/v1/chat/completions` | **仅**认 `x-api-key` |
| `POST /zen/go/v1/responses` | **仅**认 `x-api-key` |
| `GET /zen/go/v1/usage`（额度） | **仅**认 `Authorization: Bearer` |

推理侧与额度侧的鉴权方式**相反**。修复时按「两个头都下发、各自端点忽略不认的那个」处理——这也是外部转发层已被验证可行的做法。

---

## 2. 实施方案：只改 `forwarder.rs` 一处

### 2.1 为什么不用改 `AuthStrategy` / `ProviderType`

原设计曾考虑新增 `AuthStrategy::OpencodeZen` + `ProviderType::OpencodeZen` 变体（需改 `auth.rs`、`claude.rs`、`mod.rs` 三个文件）。**本次不采用**，理由：

- `forwarder.rs` 已经有现成的 `is_opencode_upstream()` 判定与注入代码块（session 头就注入在那里），**在同一位置追加一个 `x-api-key` 是最小、最对称的改动**
- 改 `AuthStrategy` 会牵动 `extract_auth()` 的 env 推断逻辑，而 `infer_anthropic_auth_strategy()` 是**通用 Anthropic 语义**，不应为某个第三方上游加特例
- 改 `ProviderType` 需要同步前端下拉、序列化契约等，影响面远大于收益
- session 头已经是这种「在 forwarder 里按上游 host 特判」的模式，本次保持一致

### 2.2 唯一的改动

**文件**：`src-tauri/src/proxy/forwarder.rs`
**位置**：第 2336-2354 行附近，即 `if is_opencode_upstream(...) && !headers.contains_key("x-opencode-session")` 这段**之后**
**性质**：新增一个 `if` 块，约 20 行，**不修改任何既有行**

先看清楚要插入位置的上下文（`forwarder.rs:2331-2356`）：

```rust
        // 2) Session header: without `x-opencode-session` the gateway answers
        //    400 MissingSessionID. Pass it through when the client already sends
        //    one, otherwise send the most stable identity we have
        //    (`pick_opencode_session`) - a native client header, the client's
        //    session id, the conversation fingerprint, or the generated id.
        if is_opencode_upstream(upstream_host.as_deref())
            && !headers.contains_key("x-opencode-session")
        {
            let client_id = self
                .session_client_provided
                .then_some(self.session_id.as_str());
            if let Some(session) = pick_opencode_session(
                native_session_header(headers),
                client_id,
                opencode_conversation_fingerprint.as_deref(),
                &self.session_id,
            ) {
                if let Ok(value) = http::HeaderValue::from_str(&session) {
                    auth_headers.push((http::HeaderName::from_static("x-opencode-session"), value));
                }
            }
        }
        // ←↓↓ 在此处（紧接上面这个 if 块结束）插入新增代码 ↓↓↓
```

插入以下代码：

```rust
        // 3) Auth header: the inference endpoints under /zen/go accept ONLY
        //    `x-api-key`. The adapter above derived its header from the
        //    provider's env shape - with ANTHROPIC_AUTH_TOKEN configured that
        //    yields `Authorization: Bearer <key>`, which this gateway does not
        //    recognise (HTTP 401 "Missing API key.").
        //
        //    Fix by carrying the same credential under `x-api-key` as well.
        //    Both headers go out; each endpoint ignores the one it does not
        //    recognise, so inference (`x-api-key`) and usage
        //    (`Authorization: Bearer`) both work off one stored credential.
        //
        //    Skipped when the incoming request already carried `x-api-key`:
        //    the header loop above preserves client credentials in place, and
        //    `headers` reflects what the client actually sent.
        if is_opencode_upstream(upstream_host.as_deref())
            && !headers.contains_key("x-api-key")
        {
            // Reuse the secret the adapter already resolved. `auth_headers` was
            // built from it; re-deriving would risk diverging from whatever
            // the adapter decided (managed account, OAuth refresh, ...).
            let opencode_key = auth_headers.iter().find_map(|(name, value)| {
                (name.as_str() == "x-api-key" || name.as_str() == "authorization")
                    .then(|| value.as_bytes())
            });
            if let Some(key) = opencode_key {
                // Safety: the value came from a HeaderValue the adapter
                // already validated, so this clone cannot fail.
                auth_headers.push((
                    http::HeaderName::from_static("x-api-key"),
                    http::HeaderValue::from_bytes(key)
                        .expect("auth header value already validated as HeaderValue"),
                ));
            } else {
                log::warn!(
                    "[OpenCode] upstream is opencode.ai but no auth header was \
                     derived for the inference endpoint; the gateway will answer \
                     401 Missing API key. Check the provider's API key field."
                );
            }
        }
```

### 2.3 可用性核实（实施者请自行确认一遍）

| 前提 | 状态 |
|---|---|
| `is_opencode_upstream()` 在第 2355 行之后仍可见 | ✅ 同文件 `fn`，模块级私有函数，全文件可见 |
| `upstream_host` 在该位置已定义 | ✅ 第 2310-2313 行定义，早于插入点 |
| `auth_headers` 在该位置可 `push` | ✅ 第 2087 行 `let mut auth_headers`，且 `adapter.get_auth_headers()` 返回 `Vec`，类型为 `Vec<(HeaderName, HeaderValue)>` |
| `headers` 在该位置可见 | ✅ 转发函数的入参派生，原样头循环用的就是它 |
| `log` 可用 | ✅ 文件顶部 `use log` 语义已在全文件使用（如第 2250 行附近） |
| `HeaderValue::as_bytes()` / `from_bytes()` | ✅ `http` crate 标准 API，`http::` 路径已在前文大量使用 |

### 2.4 为什么这样能修好

- **推理侧** `/zen/go/v1/messages`：原本只有 `authorization: Bearer`；现在额外拿到 `x-api-key: <同一 key>` → 上游接受 → 401 消失
- **额度侧** `/zen/go/v1/usage`：仍由 `authorization: Bearer` 承载，且额度查询走 `services/coding_plan.rs::query_opencode_go()` 直连、**不经过本转发路径**，所以额度不受影响、也不会被这次改动破坏
- **其他供应商**：`is_opencode_upstream()` 严格限定 host 为 `opencode.ai` / `*.opencode.ai`，其余供应商的 `auth_headers` 一行未变

### 2.5 显式不要做的事

- ❌ 不要改 `claude.rs` 的 `AuthStrategy` / `infer_anthropic_auth_strategy()` —— 那是通用 Anthropic 语义
- ❌ 不要新增 `ProviderType` 变体 —— 需要动前端与序列化契约，无必要
- ❌ 不要改 `server.rs::build_router()` —— 推理路由已存在
- ❌ 不要改 `adapter.rs` —— 其 `get_auth_headers()` 返回 `Vec`，本就支持多头
- ❌ 不要动额度查询代码 —— 用户明确表示额度不重要，当前 v4.0.6 已原生支持
- ❌ 不要重构 opencode 相关的既有代码（session 头 / UA 逻辑）

---

## 3. 验证步骤

### 3.1 构建

```powershell
cd F:\MyProjects\cc-switch
pnpm install          # 若 node_modules 缺失
pnpm tauri build      # 或 pnpm tauri dev 便于快速迭代
```

首次构建耗时长，**建议先用 `pnpm tauri dev` 验证功能，再决定是否出正式包**。

### 3.2 功能验证（必须全绿）

1. **完全退出 CC Switch**（托盘也要退），确认 `relay.mjs` 未在运行（`netstat -ano | findstr 15722` 应无输出）
2. 启动 dev 版 CC Switch，供应商仍用默认 `https://opencode.ai/zen/go`，**不要改成 15722**
3. Claude Desktop → Code → 发一条消息
4. **验收标准**：不再出现 `Couldn't sign in to Gateway` / `The configured API key was rejected`；`cc-switch.log` 中该请求**没有** `[FWD-003] ... HTTP 401`

### 3.3 日志检查

成功时日志应只有请求行、无 `[FWD-003]`：

```
[INFO][cc_switch_lib::proxy::forwarder] [Claude] >>> 请求目标: https://opencode.ai/zen/go/v1/messages (model=claude-haiku-5-5)
```

若看到新增的告警，说明走到 2.2 的 `else` 分支，即适配器没产出任何鉴权头，需检查供应商 API Key 字段是否为空。

### 3.4 回归检查

| 场景 | 期望 |
|---|---|
| 其他 Claude 供应商（如 Kimi、OpenRouter） | 行为完全不变 |
| Claude Code CLI 走同一供应商 | 正常（客户端自带鉴权头的路径不受影响） |
| 额度查询卡片 | 与修复前一致（不经过本路径） |
| stream_check / model_fetch 路径 | 不受影响 |

---

## 4. 遗留事项（本次**不做**，仅记录）

1. **额度查询的 base_url 耦合**：`detect_provider()` 靠 `base_url` 子串匹配识别供应商。若用户把 base_url 改为本地转发地址或自建反代，额度会失效（报 `Unknown coding plan provider`）。彻底修法是让 `coding_plan_provider` 成为权威标识、base_url 降为推断手段。用户已明确额度不重要，暂不处理。
2. **`claude-fable-5` → `glm-5.3` 映射可疑**：OpenCode Go 官方模型清单为 `claude-haiku-5-5`、`deepseek-v4.1-flash`、`kimi-k3`、`minimax-m3`、`qwen3.8-max`、`grok-4.6/4.7`，**不含 `glm-5.3`**。鉴权修好后若该路由仍失败，把上游模型改为 `kimi-k3` 或 `qwen3.8-max`。这是**用户侧配置调整**，不属于代码修复。
3. **回归测试**：可在 `src-tauri/src/proxy/forwarder.rs` 的 `#[cfg(test)]` 内补一个用例，断言 `is_opencode_upstream(Some("opencode.ai"))` 为真、`is_opencode_upstream(Some("evil-opencode.ai.example.com"))` 为假。属加分项，非必需。

---

## 5. 变更文件汇总

| 文件 | 改动量 | 说明 |
|---|---|---|
| `src-tauri/src/proxy/forwarder.rs` | **+20 行，0 行修改** | 在第 2354 行后新增一个 `if` 块，为 opencode 上游补 `x-api-key` |

**总计：1 个文件，新增约 20 行，不修改任何既有逻辑。**

---

## 6. 交付验收清单

- [ ] `git diff --stat` 只显示 `forwarder.rs`，且为纯新增（无删除行）
- [ ] `cargo clippy` / `cargo build` 无新增警告或错误
- [ ] Claude Desktop 用 OpenCode Go 供应商可正常对话，日志无 401
- [ ] 其他供应商转发行为无变化
- [ ] 已确认 `15722` 端口无进程残留（否则会掩盖问题）