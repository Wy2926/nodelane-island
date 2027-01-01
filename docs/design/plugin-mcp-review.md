# MCP 能力调研与插件契约审查

2027-01-01 · [首版设计](plugin-mcp.md)是实施依据。本文记录范围取舍、客户端证据和验收场景。客户端文档和源码调研不能代替指定版本的互通实测。

## 首版取舍

**一个本机 HTTP 地址，一套握手和会话流程，一份插件声明。** [Figma 桌面服务器](https://developers.figma.com/docs/figma-mcp-server/local-server-installation/)已有多个客户端共用回环地址的实例。Island 由主进程直接提供服务，所有持有同一令牌的客户端共享逐项开放范围。

| 首版决定 | 理由与代价 |
| --- | --- |
| 先验证 [2025-06-18](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports) 和 [2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) | 二者共用初始化、会话、取消和 JSON 响应流程。暂缓 2026-07-28 的逐请求版本校验、发现与订阅。只支持新版的客户端暂时无法接入 |
| 动态登记，按请求读取最新完整目录 | 不声明 `listChanged`，不维护 SSE、分页游标或失效历史。客户端可能需要刷新或重连。撤销立即生效。插件较多时应测量全量目录开销 |
| 结构化工具结果只接受顶层对象 | [六月版](https://modelcontextprotocol.io/specification/2025-06-18/server/tools#structured-content)和[十一月版](https://modelcontextprotocol.io/specification/2025-11-25/server/tools#structured-content)均可表达。数组或标量由插件放入对象字段。宿主无需按客户端改写 Schema 或猜测内容 |
| 保留会话、授权复核和异步答复 | 多个 Agent 可并发使用相同请求 ID。旧请求不能迁移到新登记。长操作交还插件消息泵后再答复 |
| 外部 MCP 和内部协作各自管理请求 | [内部服务](../plugin-api/services.md#失败与容量)传输业务字节串，有独立的期限和大小规则。MCP 不设固定调用超时或单次请求、答复的固定字节上限。通过在途总内存管理、背压与有界调度应对过载 |

## 插件作者能做什么

插件在 Header 中声明，在自己的 VM 中登记。宿主只按[统一契约](plugin-mcp.md#插件契约)公开已获准且当前可用的项目，遵守[七条禁止事项](plugin-mcp.md#宿主明确禁止的行为)。

| 插件需求 | 实现方式 | 边界 |
| --- | --- | --- |
| 查询、控制、写入 | [工具](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)接收对象参数，返回文本，可附结构化对象 | 业务确认、幂等、失败说明及脱敏由插件负责。注解不能保证只读 |
| 读取状态 | [资源](https://modelcontextprotocol.io/specification/2025-11-25/server/resources)按固定 URI 返回当前文本 | 内容可变。没有动态 URI、二进制内容或单项更新推送 |
| 生成工作提示 | [提示词](https://modelcontextprotocol.io/specification/2025-11-25/server/prompts)接收字符串参数，返回有序文本消息 | 客户端决定如何使用。宿主不调用模型 |
| 组合多个来源 | 日报插件自行选择和调用内部服务，返回整理后的内容 | [直接调用者身份](../plugin-api/services.md)不变。B 未对外开放仍可由 A 调用，B 看到的是 A |
| 大结果和长操作 | 插件可直接答复、延迟答复或自行分页。需要断线后继续处理时可提供提交、查询和取消工具 | 插件管理任务编号、权限、期限与恢复。普通工具不会自动获得标准 Tasks 的交互体验 |

## 成熟服务器如何使用 MCP

| 对照实现 | 已有实践 | Island 首版的覆盖范围 |
| --- | --- | --- |
| [GitHub MCP Server 2.4.2](https://github.com/github/github-mcp-server/blob/v2.4.2/README.md#tool-configuration) | 可选工具集、单项工具和只读模式。部分[仓库工具](https://github.com/github/github-mcp-server/blob/v2.4.2/README.md#tools)按协议版本提供结构化结果和资源内容 | 逐项开放、结构化查询和写操作可表达。缺少原生资源链接和嵌入资源。行为注解不能强制只读 |
| [Playwright MCP 0.0.88](https://github.com/microsoft/playwright-mcp/blob/v0.0.88/README.md#configuration) | 提供可访问性树快照和图片结果，分别设置动作和导航超时 | 文本快照可行，原生截图结果需要图片内容块。插件可自行决定如何处理长导航 |
| [Figma MCP](https://developers.figma.com/docs/figma-mcp-server/tools-and-prompts/) | 提供 XML 摘要、截图、临时下载链接、设计规范提示词。`weave_run_model` 可返回编号，`weave_get_model_run_output` 再查进度与结果 | 文本、链接、提示词和分步查询可行。文本链接能否打开取决于客户端和访问权限。插件负责签发和过期 |
| [官方 Everything 示例](https://github.com/modelcontextprotocol/servers/blob/main/src/everything/docs/features.md) | 演示资源模板、单项更新、参数补全、进度和交互等协议能力 | 适合作为互通测试对照。示例覆盖面不能用来推断具体客户端的支持程度 |

### 哪些体验需要补充契约

| 目标 | 还需要什么 | 建议 |
| --- | --- | --- |
| 在对话里直接看截图、听音频、打开关联资源 | [工具内容块](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)支持图片、音频、资源链接和嵌入资源。还需定义媒体类型、引用权限和文本后备 | 有截图或文件场景时优先评估。大文本答复本身无法让客户端按图片或音频展示 |
| 按 URI 打开任意笔记、订阅单项更新、输入时补全 | [URI 模板和资源订阅](https://modelcontextprotocol.io/specification/2026-07-28/server/resources)、[提示词与模板参数补全](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/completion) | 有动态对象浏览需求时再加。现阶段可按编号调用工具 |
| 在客户端显示进度、要求用户补充信息 | [进度通知](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/progress)依赖请求携带的 `progressToken`。[交互征询](https://modelcontextprotocol.io/specification/2026-07-28/client/elicitation)需要双方支持多轮交互 | 插件决定进度和问题内容，宿主只处理转发、请求关联和取消 |
| 客户端统一追踪任务、重连取结果 | [Tasks 扩展](https://modelcontextprotocol.io/extensions/tasks/overview)需要持久任务标识、状态、期限和结果获取 | 先用普通工具分步查询。确有跨客户端统一追踪需求时再引入 |
| 在对话内显示交互页面、分发工作流文件 | [MCP Apps](https://modelcontextprotocol.io/extensions/apps/overview)需要 UI 资源和客户端渲染。[Skills](https://modelcontextprotocol.io/extensions/skills/overview)需要技能发现和文件读取 | 都是可选扩展。岛上的 Activity 和普通提示词不会自动获得这些能力 |
| 让远程客户端接入 | 需要客户端能到达的服务地址、受保护的传输和相应的[授权机制](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization) | 本机 Streamable HTTP 只监听 `127.0.0.1`。远程访问不在首版范围内 |

[2026-07-28 变更记录](https://modelcontextprotocol.io/specification/2026-07-28/changelog)已将 Roots、Sampling 和协议级 Logging 列为弃用项。建议首版不引入这三项。宿主仍可保留本地诊断。

## 哪些客户端能连接

按[入口设计](plugin-mcp.md#唯一对外入口)，Island 需已运行且监听成功。客户端要能访问同一回环地址，支持 Streamable HTTP 并能逐请求提供令牌。以下均为待验证的接入路径。

| 客户端 | 地址、凭据和能力 | 对接时核对的协议路径 |
| --- | --- | --- |
| [Claude Code 2.1.323 起](https://code.claude.com/docs/en/mcp#mcp-client-runtimes) | HTTP 类型、URL 和[引用环境变量的授权头](https://code.claude.com/docs/en/mcp#example-with-variable-expansion) | 验证新版探测后回退到握手流程，并记录实际协商的版本。仅支持新版的运行环境不在首版范围内 |
| [Codex CLI 0.180.0](https://learn.chatgpt.com/docs/extend/mcp?surface=cli) | `url` 与 `bearer_token_env_var`，后者填环境变量名。支持工具、[资源列表、模板和读取](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/rmcp-client/src/rmcp_client.rs#L1032-L1239)。未确认提示词入口 | [普通 HTTP 配置](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/codex-mcp/src/connection_manager.rs#L575-L596)沿用[全局协议选择](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/core/src/config/mod.rs#L2118-L2124)。[新版默认关闭](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/features/src/lib.rs#L2081-L2087)，优先验收 [2025-06-18 握手](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/rmcp-client/src/protocol_mode.rs#L27-L40) |
| [VS Code 1.151.1 Local](https://code.visualstudio.com/docs/agents/reference/mcp-configuration) | HTTP 类型、URL 与授权头。Local 支持工具、资源、提示词 | 内置客户端[先发送 `initialize`](https://github.com/microsoft/vscode/blob/1.151.1/src/vs/workbench/contrib/mcp/common/mcpServerRequestHandler.ts#L98-L134)，[协议版本为 2025-11-25](https://github.com/microsoft/vscode/blob/1.151.1/src/vs/platform/mcp/common/modelContextProtocol.ts#L39)。[普通 POST](https://github.com/microsoft/vscode/blob/1.151.1/src/vs/workbench/api/common/extHostMcp.ts#L387-L410)可能只附会话 ID，验证省略版本头时仍可使用该会话。Copilot 的协议版本另行验证 |
| [Claude Desktop](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp) | 远程连接器由 Anthropic 服务器发起请求 | 远程连接器无法直接访问本机回环地址。桌面本地接入能否直用此 HTTP 入口尚未证实 |
| [ChatGPT 插件接入](https://developers.openai.com/plugins/deploy/connect-chatgpt) | 通过公开 HTTPS 或 Secure MCP Tunnel 访问私有 HTTP 服务 | 仅有本机回环地址无法直连。需额外接入通道并验证版本 |

[官方 Rust SDK rmcp 3.17.1](https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.17.1/README.md#client-lifecycle-modes)的客户端 `serve()` 默认仍用旧握手，也能显式选择发现或自动探测模式。评审 SDK 时应核对实际调用路径。

[新版探测规则](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http#backward-compatibility)会区分旧服务和支持新版但请求有误的服务。客户端认证成功后，若发现请求的版本头为首版不支持的版本，宿主按统一 HTTP 规则返回空体 `400`，不宣告新版能力、不执行 Lua。客户端是否继续 `initialize` 需要实测。

[Codex CLI 0.180.0 的目录变更开关](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/features/src/lib.rs#L2088-L2094)默认关闭。[Claude Code](https://code.claude.com/docs/en/mcp#tools-with-names-longer-than-128-characters) 的 `/mcp` 可能列出完整名超过 128 字符的工具，但不会将其发给模型。连接名为 `island` 时，前缀 `mcp__island__` 留给工具名 115 个字符。其[顶层参数名](https://code.claude.com/docs/en/mcp#tools-with-invalid-input-schemas)也有字符和长度约束。宿主不针对客户端截断或改名。

## 复审与验收依据

2027-01-01 在 Windows x64 Build 28000 使用 Python 3.11.9 和官方 MCP SDK 1.27.0 联测。两个独立客户端在同一地址分别协商 `2025-11-25` 和 `2025-06-18`。宿主加载[示例插件](../plugin-api/mcp.md#从一个文件开始)，验证空目录、逐项开放、撤权、工具结构化结果与文本后备、两版参数错误、资源读取、提示词、256 KiB 往返及独立会话回收。该结果只覆盖上述环境。

使用[延迟答复示例](../plugin-api/mcp.md#延迟答复与取消)时，直接断开尚未返回响应头的原 POST 会使上述 SDK 结束整个会话。改为以空体 HTTP `202` 结束未提交的 POST 后，两个会话同时使用请求 ID 6，取消其中一项后原会话仍可继续探活、读取和写入，另一会话的同号调用正常完成。已经开始发送的响应仍直接中止。

同机 Codex CLI 0.177.3 的 `app-server` 和 Python SDK 同时连接。Codex 通过 `mcpServerStatus/list` 发现工具声明与注解、固定资源和空模板列表，两次通过 `mcpServer/resource/read` 读到 Python 写入的不同文本。测试在独立的 `CODEX_HOME` 下完成，未启动模型会话，未验证 Codex 内的工具执行和提示词获取。前文列出的其他客户端和版本仍需单独验证。

以下场景用于复核[接入与交付规则](plugin-mcp.md#异步交付与失败)。回环联测见[宿主用例](../../crates/island/tests/mcp.rs)，消息泵和故障恢复见[运行时用例](../../crates/island-script/tests/runtime/mcp.rs)。

| 场景 | 应观察到的结果 |
| --- | --- |
| 两版会话分别省略版本头，再交叉发送与会话冲突的版本头 | 有效会话省略版本头时沿用各自协商版本，冲突返回 `400`。失效会话返回 `404`。缺令牌和不支持的 GET 分别检查 `401` 的认证质询和 `405` 的允许方法 |
| 两位作者分别声明同名工具，数值约束相反 | 分别校验。业务失败只能由插件显式报告。处理函数抛错、错误结果类别、输出不合声明、未提交即释放答复句柄均与业务拒绝区分。宿主不解析错误文案 |
| 仅开放 A 的工具，B 同时登记内部服务和未开放的 MCP 工具 | 外部直调 B 失败。A 自行调用 B 的内部服务，B 看到 A 的身份。宿主不代选提供者、不将 B 加入 MCP 目录。A 失效不转交其他插件 |
| 新增工具后客户端仍保留旧列表，随后撤销、重开并热重载 | 重新列目录才看到变化。撤销后按名调用立即失败，重新开放不恢复旧请求。无效游标按[分页规则](https://modelcontextprotocol.io/specification/2025-11-25/server/utilities/pagination)报错 |
| 两会话使用相同请求 ID，插件泵暂停后批量取消已领取请求 | 仅结束目标 POST。参照[现有协作回收规则](../../crates/island-script/src/services/calls.rs)，待清理项仍占容量。泵恢复后取消回调至多一次。已提交结果再取消只停止交付 |
| 64 个延迟请求始终不答复，分别验证撤权、撤销登记、DELETE、换令牌、关闭入口和断连后的压力回收 | 受影响的未完成项全部触发清理，清理后可重新受理。单项撤权不影响其他能力。会话结束后以有效凭据访问旧会话得 `404`，容量回收不影响仍有接收方的会话 |
| 领取前或答复序列化时内存不足、大结果慢读时撤权、普通调用满载 | 领取前报告未执行，领取后报告结果未知。部分结果已写出时[终止该响应](https://www.rfc-editor.org/rfc/rfc9112.html#section-8)，不续传、不追加错误。取消和 DELETE 仍能处理，内部服务和计时器继续推进 |
| 正常延迟、提交后普通 Lua 异常、原生异常与同步卡死后重载 | 正常延迟不占用消息泵，提交后普通异常不覆盖结果。原生异常[停用本代](../../crates/island-script/src/pump.rs)，未发结果仍需复核。[看门狗](../../crates/island-script/src/mailbox.rs)报告阻塞，不自动停代。[退役](../../crates/island-script/src/host.rs)先切路由再等待退出，旧代迟到结果无效 |

只有目标客户端确实无法完成首版握手、需要自动刷新，或完整目录的开销经测量不可接受时，再分别评估新版接入、目录通知或分页。
