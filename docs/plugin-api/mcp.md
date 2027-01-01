# 本机 MCP

插件通过全局 `island.mcp` 登记工具、文本资源和提示词。宿主只公开当前已经初始化成功、完成登记且用户已开放的项目。插件可以在运行中撤销或重新登记，客户端重新列目录即可看到变化。详见[完整契约](../design/plugin-mcp.md)与 [LuaLS 声明](../../sdk/lua/island.d.lua)。

## 接入 Agent

1. 在「NodeLane Island 插件与偏好 → 本机 MCP」设置专用随机令牌。用密码管理器生成至少 32 个随机字符，可用 ASCII 字母、数字和 `-._~+/`，末尾可附 `=` 填充。宿主把令牌保存在 Windows 凭据管理器。
2. 启用本机入口，逐项选择要开放的能力。初次目录为空。将页面显示的地址复制到客户端，选择 Streamable HTTP。默认地址为 `http://127.0.0.1:38421/mcp`，可在偏好页手动更换端口。令牌仅放入认证头 `Authorization: Bearer <令牌>`，推荐通过客户端凭据库或环境变量提供。
3. 保持 Island 运行。每个客户端单独初始化，使用协商的 `2025-06-18` 或 `2025-11-25` 和服务端分配的会话标识。无需转发进程。关闭偏好窗口不影响已开启的入口。目录不会主动推送，缓存未更新时刷新或重连。

所有持有令牌的本机进程共享同一开放范围。只在受信任环境下使用。明文 HTTP 无法验证监听进程身份。若启动时提示端口冲突，先停止客户端请求。确认端口可用后重试，或手动更换端口并修改所有客户端地址。令牌可能交给其他监听者时立即更换。更换令牌会结束旧会话，删除令牌会关闭入口。

开放记录绑定插件 ID、来源、局部名及其声明。换签、开发路径或声明改变后需要重新选择。关闭入口保留选择，卸载插件清除其记录。开放一个入口前应审查插件本身。插件仍可以自己的身份使用[内部服务](services.md)，包括访问其他插件未对外开放的功能。宿主不会把内部目录或快捷命令自动公开。

## 从一个文件开始

把以下入口保存为开发目录中的 `notes.lua`。开放三项后，调用 `notes.save` 并传入 `{"body":"第一条"}`，再读取 `island://plugins/notes/current`。两个客户端会读到同一代插件内存中的文本。重载会清空这个示例的数据。

```lua
--[=[
==IslandPlugin==
@id notes
@name 临时记录
@version 1.0.0
@api 1
==/IslandPlugin==
==MCP==
save = { kind = "tool", description = "替换内存中的记录", inputSchema = '{"type":"object","properties":{"body":{"type":"string"}},"required":["body"],"additionalProperties":false}', outputSchema = '{"type":"object","properties":{"bytes":{"type":"integer"}},"required":["bytes"]}', annotations = { readOnlyHint = false } }
current = { kind = "resource", description = "当前记录", mimeType = "text/plain" }
review = { kind = "prompt", description = "按主题整理记录", arguments = [{name="topic", description="主题", required=true}] }
==/MCP==
]=]
local mcp = island.mcp
local current
local save = mcp.register("save", function(req)
    local body = req.arguments.body
    if body == "" then return {kind="rejected", text="请填写记录正文"} end
    current = body
    return {kind="tool", text="已保存", structured={bytes=#body}}
end)
mcp.register("current", function()
    if not current then return {kind="not_found"} end
    return {kind="resource", text=current}
end)
mcp.register("review", function(req)
    local topic = req.arguments.topic
    if topic == "" then return {kind="invalid_arguments"} end
    return {kind="prompt", messages={
        {role="user", text="围绕「"..topic.."」整理以下记录\n"..(current or "")}
    }}
end)
-- 需要停止接受写入时，调用 save:cancel()
```

## 声明与数据类型

- 单文件和目录插件使用同一[入口 Header](header.md#mcp)。保留 `@api 1`，发布时将 `@min_host` 设为支持这套契约的实际首发版本，并使用配套 CLI。旧版宿主会拒绝未知 Header 段。
- `==MCP==` 是可选 TOML 段，合计至多 256 KiB、64 项。键是区分大小写的 1–63 个 ASCII 字母、数字、下划线或连字符。同一插件跨种类不能重名。每项填写 `kind`、`description`，可另填 `title`。宿主生成 `插件ID.局部名`，资源用完整 URI 读取。
- 工具必须给出 `inputSchema`，可给出 `outputSchema`。每份是至多 32 KiB 的 JSON Schema 2020-12 字符串，根须声明 `"type":"object"`。只支持文档内引用，展开后至多 24 层、1024 个子 Schema，拒绝循环引用。正则有编译和回溯预算。可选 `annotations` 支持 `title`、`readOnlyHint`、`destructiveHint`、`idempotentHint`、`openWorldHint`。行为提示不授予权限。
- 资源填写 UTF-8 文本类型 `mimeType`，如 `text/plain` 或 `application/json`。提示词的 `arguments` 可省略，列出的每项都要填写 `name`、`description`、`required`。调用时仅接受声明过的字符串参数。
- 回调通过 `req.arguments` 读取参数。资源收到空对象。Lua 用普通空表表示空对象，`island.mcp.array()` 表示空数组，`island.mcp.array(t)` 标记连续数组，`island.mcp.is_array(v)` 查询数组。`island.mcp.null` 表示 JSON null，缺失字段为 `nil`。整数限于 ±(2^53−1)，更大的标识可由插件声明为字符串。文本须为 UTF-8。
- 工具成功须有 `text`，可附 `structured` 对象。声明输出 Schema 后对象必填且须匹配，客户端同时获得 JSON 文本后备。提示词的 `messages` 按顺序返回，仅支持 `user` 和 `assistant` 的文本消息。工具用 `rejected` 返回可公开的业务说明，资源缺失用 `not_found`，提示词参数错误用 `invalid_arguments`。三类均可返回 `{kind="internal"}`。宿主对内部失败使用固定摘要。

## 延迟答复与取消

把示例的 `save` 登记替换为以下代码，即可测试等待期间读取旧值或取消写入。调用 `req:defer(on_cancel)` 后回调直接结束，不能再返回第二份结果。

```lua
local save = mcp.register("save", function(req)
    local body = req.arguments.body
    if body == "" then return {kind="rejected", text="请填写记录正文"} end
    local task
    local reply = req:defer(function()
        if task then task:cancel() end
    end)
    task = island.after(1000, function()
        current = body
        local sent, why = reply:send({kind="tool", text="已保存", structured={bytes=#body}})
        if not sent then assert(why == "closed") end
    end)
end)
```

登记句柄 `:cancel()` 首次撤销成功返回 `true`。延迟答复须保留 `reply` 直到提交，每次请求只能结算一次。已关闭的句柄返回 `false, "closed"`。处理函数提前抛错、最后一个未提交句柄被回收或成功答复不合声明，都会按内部失败处理。

每个插件代次最多 64 个外部在途请求。MCP 不设固定调用期限或单次载荷字节上限。宿主按总内存、连接和在途数控制并发。HTTP 断连本身不会取消已经受理的调用。显式取消、撤权或会话结束后，消息泵至多执行一次可选的取消回调。停代不等待旧 VM 完成清理。插件负责操作确认、回滚与幂等，领取后失效的结果可能未知，宿主不会自动重试。
