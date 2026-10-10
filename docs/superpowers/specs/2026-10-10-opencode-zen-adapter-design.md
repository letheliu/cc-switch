# OpenCode Zen / Go 接入 cc-switch 本地路由体系 —— 设计方案

- 日期：2026-10-10
- 目标仓库：`F:\MyProjects\cc-switch`（分支 `main`，HEAD `ef24a019`，版本 v4.0.6）
- 状态：**方案稿，未改动任何实现代码，未执行构建或测试**
- 技术路径：扩展 `ProviderAdapter`（用户已确认）

---

## 0. 一个必须先纠正的事实：额度查询其实已经原生支持

在制定方案前通读 `src-tauri/src/services/coding_plan.rs` 后发现，此前排查得出的「`codingPlanProvider=opencode_go` 不是合法枚举值、落到 `Unknown coding plan provider` 兜底分支」的结论**是错的**。真实情况是：

| 事实 | 证据位置 |
|---|---|
| `CodingPlanProvider::OpencodeGo` 是**已存在的合法枚举变体** | `services/coding_plan.rs:27` |
| `detect_provider()` 命中 `base_url` 含 `opencode.ai/zen/go` 时返回它 | `services/coding_plan.rs:49-52` |
| `query_opencode_go()` 已完整实现：GET `https://opencode.ai/zen/go/v1/usage`，只发 `Authorization: Bearer`，并对 401/403/异常响应形态分别给出区分性提示 | `services/coding_plan.rs:786-866` |
| 分发 match 中有 `CodingPlanProvider::OpencodeGo => query_opencode_go(api_key)` | `services/coding_plan.rs:1794` |
| 前端 `CODING_PLAN_PROVIDERS` 表含 `{ id: "opencode_go", pattern: /opencode\.ai\/zen\/go/i }`，`injectCodingPlanUsageScript()` 对该 id 有显式放行 | `src/config/codingPlanProviders.ts:73-80, 155-170` |

因此额度侧的真实问题不是「缺少实现」，而是以下三点之一，本方案第二部分据此重新组织：

1. **二进制版本落后于源码**。现场运行的是 CC Switch v4.0.5，源码仓库是 v4.0.6。此前用 `grep` 在 v4.0.5 二进制里找不到 `opencode_go` 字面量，是因为该版本尚未包含这段代码，而不是因为取值非法。**升级到 v4.0.6 大概率直接解决，无需任何代码改动。**
2. **base_url 被本地转发层遮蔽**。`detect_provider()` 完全依赖 `base_url` 的字符串子串匹配。若用户把供应商「请求地址」改成 `http://127.0.0.1:15722`，`base_url` 就不再含 `opencode.ai/zen/go`，`detect_provider()` 返回 `None` → 落入 `services/coding_plan.rs:1759` 的 `Unknown coding plan provider` 兜底。**这才是「修改请求地址后额度信息没有了」的真实机制。**
3. **`codingPlanProvider` 字段本身不参与 OpenCode Go 的路由**。`get_coding_plan_quota()` 中该参数只有一个用途——`zhipu_team` 的显式路由（`coding_plan.rs:1741-1755`）。写 `opencode_go` 或 `opencode` 都不影响结果，写错也不会报错。

**结论**：第二部分的额度设计不是「新建查询能力」，而是「消除 base_url 与额度端点解耦带来的耦合 + 补齐缓存/限流/可观测性」。这一判断会显著影响下面的方案取舍。

---

## 1. 转发能力本地路由化

### 1.1 目标

把当前跑在 cc-switch 之外的独立 Node 转发进程（`opencode-go-relay/relay.mjs`，监听 `127.0.0.1:15722`）所做的事，**内建进 cc-switch 自身的 Axum 本地路由**，消除「外部进程 + 端口 + 手工改 base_url」这三重脆弱环节。

内建后需要覆盖的转发能力共 8 条路由，分两类鉴权：

| 端点 | 鉴权要求 | 备注 |
|---|---|---|
| `POST /v1/messages` | 仅认 `x-api-key` | 另需 `x-opencode-session` |
| `POST /v1/chat/completions` | 仅认 `x-api-key` | |
| `POST /v1/completions` | 仅认 `x-api-key` | |
| `POST /v1/responses` | 仅认 `x-api-key` | |
| `GET /v1/models` | 仅认 `x-api-key` | |
| `POST /v1/messages/count_tokens` | 仅认 `x-api-key` | |
| `POST /v1/chat/completions/count_tokens` | 仅认 `x-api-key` | |
| `GET /v1/usage` | **仅认 `Authorization: Bearer`** | 与推理端点相反 |

### 1.2 现状：请求如何流过 cc-switch

要设计接入点，必须先明确现有两级路由的分工：

**L1 路径路由（静态）** — `proxy/server.rs::build_router()`（第 299-425 行）

直接用 Axum `Router` 手工罗列 path → handler 映射，没有中间件、没有通配兜底。Axum 的静态路由树负责匹配，路径不命中就是 404，请求根本进不了业务逻辑。这解释了为什么 Gemini 侧要显式挂 `any(handlers::handle_gemini)` 覆盖 `/v1beta/*path`——只有这样 SDK 发的 `GET /models` 才不会在路由层被吃掉、绕过统计与故障转移。

现有 `/v1/messages`、`/v1/chat/completions`、`/v1/responses`、`/v1/models` 均已存在。

**L2 供应商路由（动态）** — `proxy/providers/provider_router.rs::select_providers()`

按 `app_type` 维度隔离候选队列，负责故障转移与熔断。

**适配器选择（关键）** — `proxy/providers/mod.rs`

```
get_adapter(app_type)              // 按 AppType 选：Claude/ClaudeDesktop→ClaudeAdapter，
                                   // Codex/GrokBuild/OpenCode/OpenClaw/Hermes→CodexAdapter，
                                   // Gemini→GeminiAdapter；Pi/Mcode→None
get_adapter_for_provider_type(pt)  // 按 ProviderType 选（当前 #[allow(dead_code)]）
```

`ClaudeAdapter::provider_type()`（`claude.rs:482`）是**优先级链式判定**：先看 `apiFormat == gemini_native`，再判 `is_codex_oauth`、`is_xai_oauth`、`is_github_copilot`，最后回落到由 `meta.provider_type` 字符串决定。

### 1.3 接入设计

#### 决策 1：走 `ProviderType` 新增变体，而非 `get_adapter()` 分支

在 `proxy/providers/mod.rs` 的 `ProviderType` 新增：

```rust
/// OpenCode Zen/Go（opencode.ai/zen/go）
/// - 推理侧 /v1/messages、/v1/chat/completions、/v1/responses：只认 x-api-key
/// - 用量侧 GET /v1/usage：只认 Authorization: Bearer（与推理侧相反）
/// 两种鉴权头同时下发，各自端点忽略不认的那个。
OpencodeZen,
```

同时补齐 `as_str()` → `"opencode_zen"`、`FromStr::from_str()` 接受 `opencode_zen` / `opencode-zen` / `opencodezen`。

**为什么不用 `get_adapter(app_type)` 分支**：`get_adapter()` 的入参是 `AppType`，无法区分「同一个 Claude app 下，OpenCode Zen 供应商要走双鉴权、其他供应商仍走单一鉴权」。而这恰恰是本需求的形状。

**为什么不新建 `opencode_zen.rs` 适配器**：`build_url()` 里已有成熟的 `while base.contains("/v1/v1") { replace }` 去重逻辑（`claude.rs:872-875`），`needs_transform()` 的 `apiFormat` 分派也已完备。OpenCode Zen 的推理侧是标准 Anthropic Messages + OpenAI Chat 双协议，**透传即可，无需格式转换**。新建适配器会把 URL 拼接、`/v1/v1` 去重、`apiFormat` 分派全部复制一遍，属于净增维护成本。

因此选择：**复用 `ClaudeAdapter`，仅通过 `ProviderType` + `AuthStrategy` 注入差异化行为**。

#### 决策 2：`AuthStrategy` 新增 `OpencodeZen`（双头下发）

在 `proxy/providers/auth.rs` 新增变体，并在 `proxy/providers/claude.rs:882` 的 `get_auth_headers()` 增加分支：

```rust
AuthStrategy::OpencodeZen => vec![
    (HeaderName::from_static("x-api-key"), hv(&auth.api_key)?),
    (HeaderName::from_static("authorization"), hv(&bearer)?),
],
```

**这里有一个此前被验证过的关键事实：`get_auth_headers()` 的签名 `-> Result<Vec<(HeaderName, HeaderValue)>, ProxyError>` 已经天然支持返回多个头，且注释明确说明 forwarder 会把它们插在原鉴权头的位置上以保持 header 顺序。**因此「同时下发两种鉴权头」这件事**不需要改动 trait 签名**，只需新增一个枚举变体。这把改动面从「重构 trait」压缩到「加一个 match 分支」。

`ClaudeAdapter::extract_auth()`（`claude.rs:766`）中，在 `ProviderType::OpenRouter` / `ClaudeAuth` 之后、`_ =>` 兜底之前插入 `ProviderType::OpencodeZen => Some(AuthInfo::new(key, AuthStrategy::OpencodeZen))`。必须放在 `_` 兜底**之前**——兜底会走 `infer_anthropic_auth_strategy()` 按 env 变量名（`ANTHROPIC_AUTH_TOKEN` → Bearer / `ANTHROPIC_API_KEY` → x-api-key）推断出单一策略，无法表达双头。

#### 决策 3：`x-opencode-session` 的注入归属

推理端点缺此头返回 HTTP 400 `MissingSessionID`。

现有转发器已有 session 提取能力，且策略是**只发客户端提供的、不生成 UUID**——`forwarder.rs:2636` 注释：「只发送客户端提供的 session_id；生成的 UUID 每次不同，反而会破坏前缀缓存」。因此优先透传客户端值，不足时再回退。

`forwarder.rs:2250` 的 `adapter.get_auth_headers(&auth)?` 之后已有一段集中注入逻辑（`codex_oauth_session_headers`、`copilot_optimizer` 的 `apply_headers`），建议在同一位置按 `provider_type == OpencodeZen` 增加一项：

- 客户端提供了 session id（`forwarder.rs:1592-1621` 的四级提取：body `metadata.session_id` → `metadata.user_id` → 头 `x-session-id` → ...）→ 原样下发到 `x-opencode-session`
- 未提供 → 下发进程级稳定占位值（`<provider_id>` 的哈希派生，不用随机 UUID，理由同上）

同时需将该头名加入 `forwarder.rs:3565` / `4368` / `5356` 一带的**受保护/去重头名单**（`ProviderMeta` 有 43 个受保护头的既有约定），避免客户端传入的同名字段造成重复头。

#### 决策 4：路由注册——不需要新增 Axum 路由

7 条推理路由（`/v1/messages`、`/v1/chat/completions`、`/v1/completions`、`/v1/responses`、`/v1/models` 及两个 `count_tokens`）在 `build_router()` 中**已存在**，指向的 handler 也已能透传任意上游。OpenCode Zen 的 base_url 形如 `https://opencode.ai/zen/go`，配合 `build_url()` 的拼接即得 `/zen/go/v1/messages`，与现有中转供应商（如 OpenRouter）的接入方式完全同构。

**唯一真正的新增是 `GET /v1/usage`。** 它有两条路：

| 方案 | 说明 | 评价 |
|---|---|---|
| A. 在 `build_router()` 注册 `/v1/usage` → 新 handler | 请求会经过 L2 供应商路由、统计、熔断 | 与推理流量同构，但额度查询走推理链路会污染熔断统计，且供应商侧本来也不通过这条链路查额度 |
| **B. 不注册，额度查询直连** | `query_opencode_go()` 已经直接 GET 硬编码 URL | **推荐**。与现有 ZenMux / 火山 / Kimi 的处理完全一致 |

**建议采用 B**，理由是现有 `coding_plan.rs` 的 8 个 `query_*` 函数**全部**是直连上游、不经过 Axum 路由层。为额度单独开一条推理路由会是体系内的孤例。这也意味着第二部分的额度设计可以完全脱离转发层独立演进。

#### 决策 5：配置项与 provider_type 识别

`ProviderType` 的识别来源是 `meta.providerType`（`provider.rs` 中 `#[serde(rename = "providerType")]`）。新增的 `opencode_zen` 需要前端供应商表单能选到，需要在供应商类型下拉与相关常量表中登记。

`base_url` 有两档（源码注释已明确记载）：

- `https://opencode.ai/zen/go` — claude / claude-desktop 直连 `/messages`
- `https://opencode.ai/zen/go/v1` — codex / opencode / pi 走 Chat

两档都要能命中 `detect_provider()`（`coding_plan.rs:49` 用 `url.contains("opencode.ai/zen/go")` 子串匹配，天然同时覆盖）。

#### 决策 6：服务生命周期

本方案**不引入任何新进程、不新增任何生命周期钩子**。这是选择内建适配器而非外部转发层最大的收益：

- **初始化**：无新增。`get_adapter()` 在请求时构造适配器（`Box::new(ClaudeAdapter::new())`），无全局注册表需要预填。
- **启动**：无新增。`build_router()` 在 `ProxyServer` 构造时一次性建好，OpenCode Zen 复用既有路由，不新增 Axum route 注册（决策 4）。
- **关闭**：无新增。适配器是每次请求临时对象，无持有状态；session 占位值若采用进程级派生方式，随进程消亡。
- **配置热更新**：走既有 `apply_runtime_config()` + `set_active_target()`，无需改动。

这与外部转发层形成鲜明对比——后者需要端口占用检查、健康检查、开机自启、进程守护，是本次问题复杂度的一大来源。

#### 决策 7（可选）：`/v1/usage` 白名单的安全等价物

外部转发层用 `ALLOWED_PATHS` 严格枚举 + 拒绝空白/控制字符 + Host 白名单 + 仅监听回环，是「本地 HTTP 服务被其他程序误打」的标准防护。内建进 cc-switch 后这些威胁模型变化很大：

- cc-switch 的 Axum 路由本身就是显式枚举，路径不匹配即 404（不像外部转发层要先接住再判断）
- 用户机器上跑的是 cc-switch 自身监听端口，而非新增一个监听者

因此**不建议在内建方案里重做一套路径白名单**。若仍希望对 OpenCode Zen 上游做额外收窄，正确位置是 `build_url()`（只允许构造 `/zen/go` 前缀下的已知端点），而不是在 handler 层加第二道路径过滤。

### 1.4 第一部分需改动的文件清单

| 文件 | 改动 | 性质 |
|---|---|---|
| `src-tauri/src/proxy/providers/mod.rs` | `ProviderType` 新增 `OpencodeZen` 变体；`as_str()`、`FromStr` 补齐 | 必改 |
| `src-tauri/src/proxy/providers/auth.rs` | `AuthStrategy` 新增 `OpencodeZen` 变体 + doc 注释说明双端点鉴权相反 | 必改 |
| `src-tauri/src/proxy/providers/claude.rs` | ① `extract_auth()` 中在 `_` 兜底前插入 `OpencodeZen => AuthStrategy::OpencodeZen` 分支；② `get_auth_headers()` 增加双头下发 match 分支 | 必改 |
| `src-tauri/src/proxy/forwarder.rs` | ① `provider_type()` 判定链中识别 `opencode_zen`（或直接读 `meta.providerType`）；② 在 `get_auth_headers()` 调用后（约 2250 行）注入 `x-opencode-session`；③ 受保护头名单加入 `x-opencode-session` | 必改 |
| 前端供应商类型常量/表单 | 登记 `opencode_zen` 选项 | 必改 |
| `src-tauri/src/proxy/providers/adapter.rs` | **无需改动**（`get_auth_headers()` 已支持多头返回） | 不改 |
| `src-tauri/src/proxy/server.rs` | **无需改动**（不新增 Axum 路由，见决策 4） | 不改 |
| `src-tauri/src/database/schema.rs` | 若 `provider_type` 有 CHECK 约束，需同步 | 待核实 |
| `src-tauri/src/services/coding_plan.rs` | 额度侧改动，见第二部分 | 见第二部分 |

---

## 2. 额度查询设计

### 2.1 现状与真实缺口

如第 0 节所述，额度查询的能力实现（`query_opencode_go`）、路由识别（`detect_provider`）、前端注入（下拉 + pattern + 放行）**均已存在且完整**。因此本部分不设计「新建额度查询」，只设计**修补解耦缺口与补齐工程化能力**。

真实缺口按优先级：

**缺口 A（真实故障源，最高优先级）** — base_url 耦合。`detect_provider()` 靠 `base_url` 子串匹配路由，但 `query_opencode_go()` 里 URL 是**硬编码**的 `https://opencode.ai/zen/go/v1/usage`（`coding_plan.rs:790`）。两者对「供应商身份」的判断依据不一致：

- 用户把 base_url 指向本地转发层 / 反代 / 内网镜像 → `detect_provider()` 失效 → `Unknown coding plan provider`
- 反之，若用户改用自建反代但保留了 `opencode.ai` 主机名（如 hosts 劫持），`detect_provider()` 会误判为 OpenCode Go，而 `query_opencode_go()` 又去请求硬编码的真实域名而非用户的反代

**缺口 B** — 无缓存。每次触发都是一次真实网络往返（`timeout 15s`，`coding_plan.rs:794`）。供应商列表页若渲染多个供应商卡片，会并发触发多次重复查询。现有 `UsageCache`（`services/usage_cache.rs`）有三张表 `subscription` / `codex_oauth` / `script`，但**`script` 表的 key 是 `(AppType, provider_id)`**，与 coding plan 的 `SubscriptionQuota` 结构不匹配，coding plan 查询结果当前**不进任何缓存**。

**缺口 C** — 无并发抑制。用户反复点击「刷新」会并发打出多个相同请求，上游不一定限流，但这既是浪费也放大被限流概率。

**缺口 D** — 错误信息可读性。`Unknown coding plan provider` 这条兜底文案对「base_url 被改成本地转发地址」这一**最常见**的真实场景毫无提示价值，用户无法自行定位。

### 2.2 数据来源与调用方式

**来源**：OpenCode Zen/Go 的用量端点 `GET https://opencode.ai/zen/go/v1/usage`，第一方但**未文档化**，响应为 JSON，含三个时间窗口。

现有解析函数 `parse_opencode_go_tiers()`（`coding_plan.rs:~745-784`）已处理三个窗口字段（滚动 / 周 / 月，取 `percent` 与 `resetsAt`），并遵循一条值得称道的约定：**三个窗口一个都没解析出来时返回 `Unexpected usage response shape` 明确报错，而不是渲染一张空卡片**（`coding_plan.rs:843-847`）。这个约定应保留。

**鉴权**：`Authorization: Bearer <api_key>`，与推理侧的 `x-api-key` 相反。已由 `coding_plan.rs:791-793` 的注释固化，避免后续被「统一成一种鉴权」的错误重构改掉。

**调用链**（现状，已核实）：

```
前端 UsageScriptModal.tsx:610 / 供应商卡片刷新
  → invoke("get_coding_plan_quota", {baseUrl, apiKey, ...})   src/lib/api/subscription.ts:22
  → commands/coding_plan.rs:4   薄封装
  → services/coding_plan.rs:1729  get_coding_plan_quota(base_url, api_key, ak, sk, coding_plan_provider, org_id, project_id)
      ├─ coding_plan_provider == "zhipu_team" → query_zhipu_team（唯一的显式标识分支）
      └─ detect_provider(base_url) → match provider → query_opencode_go(api_key)
  → 转换 SubscriptionQuota → UsageResult（tiers 逐个映射为 UsageData，
     total 固定 100.0、unit "%"、extra 承载 resetsAt）  commands/provider.rs:712-755
```

**凭据来源**：`resolve_coding_plan_credentials()`（`commands/provider.rs:571`）— 默认走 `resolve_native_credentials()` → `Provider::resolve_usage_credentials(app_type)`，仅当 `coding_plan_provider == "zenmux"` 时才改从 `usage_script` 取。OpenCode Go 走默认路径，正确。

### 2.3 缺口 A 的修补：让路由判断与 URL 解耦

这是本部分唯一的**结构性**改动，其余都是工程化增强。

**方案**：`detect_provider()` 的判定从「只看 base_url」改为「base_url + 显式标识」双通道，且优先级显式化：

```
1. usage_script.coding_plan_provider ∈ {已知 id}   → 直接采用（不再要求 base_url 同时匹配）
2. 否则回退现有 base_url 子串匹配
```

这样带来两个好处：

- **解耦**：`coding_plan_provider = "opencode_go"` 成为权威标识，`base_url` 只作为自动检测的**推断**手段而非唯一依据。用户把 base_url 改成本地转发地址/反代后，额度查询不再失效——**这直接消灭了「修改请求地址后额度信息没有了」的现象**
- **同时修复乱填值**：现状下写 `codingPlanProvider = "opencode"`（非法的 id）既不报错也不生效，属于静默失败。改为优先级通道后，非法 id 应当**在保存供应商时就校验拒绝**，而不是留到查询时才 Unknown

需要同步的前端改动：`CODING_PLAN_PROVIDERS` 表（`src/config/codingPlanProviders.ts:31-87`）已是单一真理来源，其注释已声明「新增供应商时改这一处即可（UsageScriptModal 下拉 + useProviderActions 新建自动注入 + 托盘识别全部复用）」。改动应保持这份单一真理来源，不要在别处再复制一份判断逻辑。

**URL 处理**：`query_opencode_go()` 的硬编码 URL 建议改为「可被 `usage_script.base_url` 覆盖」，与 `query_zhipu()` 的 `zhipu_quota_base()`（`coding_plan.rs:334`，从用户 base_url 推导同主机额度路径）保持同一设计范式。覆盖需满足：仅允许 https、host 需在允许清单内、路径后缀固定为 `/zen/go/v1/usage`。**不得接受任意 URL**，否则额度查询会成为 SSRF 面。

### 2.4 触发时机

现状触发点有二，均保留：

- **手动**：用户在供应商卡片/UsageScriptModal 点「查询/刷新」
- **自动**：`usage_script.autoQueryInterval`（分钟数，0 = 禁用）

建议**新增一处触发时机：代理转发发生 401/403 时的主动失效**。OpenCode Go 的配额耗尽或 key 失效会表现为 401/403，此时缓存的额度数据已无意义，应立即 `invalidate_script` 强制下次读取时刷新。这与现有的 `provider_health` 记录（`is_healthy` / `consecutive_failures` / `last_success_at`）是同一套生命周期信号，可复用而不必新增字段。

不建议新增定时轮询。当前 `autoQueryInterval` 已足够，且后台定时器在应用退出时的清理是额外复杂度。

### 2.5 缓存与刷新策略

**缓存载体**：复用 `services/usage_cache.rs` 的 `UsageCache`，新增第三类查询的表，或（更简单，推荐）复用 `script` 表并把 key 收敛到 `(AppType, provider_id)`。`UsageCache` 已是进程内 `RwLock<HashMap>`、写穿式、不持久化——**明确不要为额度结果新增 SQLite 表**，进程重启后空缓存由下一次查询重新填充，这个取舍现有注释已写明理由，应保持。

**TTL 策略**：

| 场景 | 建议 TTL | 理由 |
|---|---|---|
| 查询成功 | 5 分钟 | 额度是慢变量；现有转发请求可能高达每分钟数十次，需抑制 |
| 查询失败（网络/5xx） | 30 秒 | 短 TTL，允许快速自愈，同时防止失败态长期卡住 UI |
| 查询失败（401/403） | **不缓存** | 凭据问题不会自愈，缓存无意义；且应触发上游配置检查 |
| 手动刷新 | 强制绕过 TTL | 用户显式操作优先于缓存策略 |

**并发抑制**：同一 `(app_type, provider_id)` 的并发查询应当**共享同一个 in-flight future**，而非各自发出请求。这是标准的 single-flight 模式，实现上是缓存结构里额外存一个 `HashMap<key, JoinHandle>`。这一点对「用户在供应商列表页反复点刷新」的现有行为是实质改善——目前每次点击都是一次真实 15s 超时的网络请求。

### 2.6 失败与限流的异常处理

**已具备**（`coding_plan.rs:786-866`，应保留并延续其风格）：

| 情况 | 现有处理 | 评价 |
|---|---|---|
| 401 | `CredentialStatus::Expired` + "Invalid API key" | 好：与认证失败区分 |
| 403 | "API key is valid but has no OpenCode Go subscription (HTTP 403)" | **很好**：点出 key 有效但无订阅，与 401 语义完全不同。这是需要在新增错误路径时模仿的范式 |
| 非 2xx | `API error (HTTP {status}): {body}` | 带上 body，便于定位 |
| 响应形态不认识 | "Unexpected usage response shape" | 好：不渲染空卡片 |
| 网络错误 | `Network error: {e}` | — |
| api_key 为空 | 上游统一 `coding_plan_not_found("API key is empty")` | 好 |

**需补齐**：

- **限流（429）**：现状被 `!status.is_success()` 吞进通用文案。应单独识别，携带 `Retry-After`（若有），并**遵循它设定的退避时间**而不是 5 分钟 TTL。同时应把限流事件计入上游健康信号，避免触发 L2 熔断把供应商判死——额度查询失败不是推理失败。
- **超时**：现有硬编码 `15s`。建议提取为常量，与 `coding_plan.rs` 中其他 `query_*` 的超时策略对齐。
- **兜底文案**：`detect_provider()` 返回 `None` 时的 `"Unknown coding plan provider"` 应改为可操作文案，例如：「未能识别该供应商的额度接口（base_url: xxx）。若该供应商是 Coding Plan 套餐，请在用量查询设置中显式选择供应商。」这直接改善缺口 D。

**与熔断的隔离**：这是容易被忽略的一点。额度查询失败**不应**写入 `provider_health`、不应增加 `consecutive_failures`。否则用户额度卡片的偶发失败会把一个推理链路完全健康的供应商拖进故障转移。建议在健康信号写入处明确区分「推理失败」与「额度查询失败」两个来源。

### 2.7 与现有界面 / 命令的衔接

**Tauri 命令层无需变更签名。** `get_coding_plan_quota`（`commands/coding_plan.rs:4`）的七个参数对 OpenCode Go 而言只有 `base_url` 与 `api_key` 有效（ak/sk/coding_plan_provider/org_id/project_id 均走默认/空值分支）。契约保持不变意味着：

- 前端 `src/lib/api/subscription.ts:11-31` 无需改动
- `UsageScriptModal.tsx:610` 的调用点无需改动
- **不新增命令**，避免制造两条并行的额度查询入口

**界面衔接**：

- **供应商表单**：供应商类型下拉新增 `OpenCode Zen/Go`（对应 `providerType: "opencode_zen"`），与 coding plan 下拉的 `opencode_go` 项**是两个不同维度的选择**（前者管转发形态，后者管额度路由），需在 UI 上适当区分命名避免混淆
- **额度卡片**：`commands/provider.rs:712-755` 的 `SubscriptionQuota → UsageResult` 映射已把三个窗口各渲染一行，`total` 固定 100.0、`unit` 为 `%`。OpenCode Go 的三窗口（滚动/周/月）无需特殊处理，沿用即可
- **托盘展示**：`UsageCache` 已同时被托盘菜单读取（`usage_cache.rs` 文件头注释：「各 usage 查询命令成功时写入；系统托盘构建菜单时读取」）。接入缓存后托盘可零成本获得 OpenCode Go 额度，无需额外改动

### 2.8 第二部分需改动的文件清单

| 文件 | 改动 | 性质 |
|---|---|---|
| `src-tauri/src/services/coding_plan.rs` | ① `detect_provider()` 增加显式标识优先通道；② `query_opencode_go()` URL 支持受限覆盖；③ 429 单独处理 + 遵循 `Retry-After`；④ 兜底文案可操作化；⑤ 超时常量提取 | 必改 |
| `src-tauri/src/services/usage_cache.rs` | 新增 coding plan 结果缓存表 + TTL + single-flight | 必改 |
| `src-tauri/src/provider.rs` | `UsageScript` 校验：`coding_plan_provider` 只接受已知 id，保存时拒绝（需与 `database/schema.rs` 的迁移配合） | 必改 |
| `src/config/codingPlanProviders.ts` | 若采纳 2.3 的双通道，扩展 `CodingPlanProviderEntry` 语义（pattern 仅作推断、id 作权威） | 必改 |
| 供应商表单 / 类型常量 | 新增 `opencode_zen` 类型项；`coding_plan_provider` 改为必选校验（若有 `zhipu_team` 之类的显式路由，则该项在选中对应类型时必填） | 必改 |
| `src-tauri/src/database/schema.rs` | `provider_type` CHECK 约束同步（如存在） | 待核实 |
| `src-tauri/src/commands/coding_plan.rs` | **签名不变** | 不改 |
| `src/lib/api/subscription.ts` | **不变** | 不改 |
| `src-tauri/src/proxy/circuit_breaker.rs` / `provider_router.rs` | 额度查询失败不计入熔断（需确认信号写入点） | 待核实 |

---

## 3. 与当前外部转发层的关系

本方案实施后，`F:\WorkBuddy\2026-10-10-08-27-45\opencode-go-relay\` 可退役。迁移时需注意：

- 用户机器上仍在运行的 `relay.mjs` 进程（监听 `127.0.0.1:15722`）需手动停止，否则 base_url 会误指向它
- 由于第 0 节指出的 base_url 耦合问题，**迁移前用户很可能会把 base_url 指向本地转发层**。因此迁移必须**同时完成代码升级与 base_url 回正**，否则额度侧会立刻复现「Unknown coding plan provider」
- 建议迁移顺序：先升级 CC Switch 到 v4.0.6（大概率直接修好额度）→ 再验证额度 → 再决定是否需要内建适配器（若升级后推理侧 401 也已解决，内建适配器的必要性需重新评估）

---

## 4. 未决事项与待核实项

| 项 | 说明 |
|---|---|
| `database/schema.rs` 的 `provider_type` CHECK 约束 | 探索时发现 `proxy_config` 表存在 CHECK 约束，但未逐表确认是否覆盖 `provider_type` / `coding_plan_provider` |
| 43 个受保护头名单的完整内容 | 需完整核对 `x-opencode-session` 是否已被覆盖，避免重复头 |
| 供应商类型下拉的注册位置 | 前端常量表的确切文件与枚举约束需落地时确认 |
| 熔断信号写入点 | 「额度查询失败不计入熔断」需定位到具体函数确认可行性 |
| `get_adapter_for_provider_type` 的 `#[allow(dead_code)]` | 若本次要让 `ProviderType::OpencodeZen` 经此路径生效，需评估是否移除该属性 |
| 内建适配器的必要性 | v4.0.6 是否已包含推理侧的双鉴权支持，需比对 release notes；若已解决，本方案第一部分可大幅简化 |

---

## 5. 一句话总结

**额度查询不需要新建——源码 v4.0.6 已完整支持「Unknown coding plan provider」的真实成因是 base_url 被本地转发地址遮蔽，升级即修；转发能力本地路由化则是净增一个 `ProviderType::OpencodeZen` 变体 + 一个 `AuthStrategy::OpencodeZen` 变体（双头下发），复用既有 ClaudeAdapter 与既有 Axum 路由，不新增进程、不新增生命周期钩子、不改动 trait 签名。**