# 插件协作

`require "island.services"` 返回本宿主的服务接口。一个插件可以同时提供和消费多种服务。宿主识别入口、来源、实例和运行状态，协议标识、操作及载荷含义由作者约定。功能尚未发布，使用与目标构建配套的 [LuaLS 声明](../../sdk/lua/island/services.d.lua)。

即使没有静态声明，只要插件依赖该模块，发布时也应把 `@min_host` 设为支持它的宿主版本。CLI 不会从 Lua 源码推导最低版本。

## 登记与撤销

```lua
local services = require "island.services"
local main = services.register({entry="main", protocol="example.echo/1"}, function(req)
    return req.payload
end)
-- 如果稍后不再提供这个入口，调用 main:cancel()
```

- 每代最多同时登记 64 个入口，名字在插件内唯一。可只在运行时登记，也可先写 [Header 声明](header.md#services)。同名声明指定了 `protocol` 时，登记可省略并沿用，显式改成另一个标识会报错。未指定协议的声明允许登记时补充。名称和协议标识的格式与 Header 一致。
- 同步执行入口脚本期间，登记仅在本代暂存。初始化成功才对外可见。之后可随时登记和撤销，丢弃 Lua 句柄不会撤销。`:cancel()` 首次成功返回 `true`，已失效返回 `false`。重用名字会产生新实例。
- `services.identity` 与目录中的 `identity` 同义。由插件 ID 和来源决定，受管包换签、开发入口换路径时会改变。可存入[插件存储](storage.md)记住用户指定的来源。协议相同并不保证行为相同，身份也不授予额外权限。

## 列出和观察候选

```lua
local services = require "island.services"
local filter = {protocol="example.echo/1"}
local current = services.snapshot(filter)   -- 此刻的视图，可能仍在扫描

local watch = services.watch(filter, function(view)
    current = view
    for _, plugin in ipairs(view.plugins) do
        -- 可据 enabled、runtime、declared 展示暂时不可用的候选
        for _, service in ipairs(plugin.registered) do
            print(plugin.name, plugin.identity, service.entry)
        end
    end
end)
-- 不再观察时调用 watch:cancel()
```

`snapshot()` 和 `watch({}, callback)` 包含当前已识别的所有插件，含自己、无服务插件和已禁用插件。无效 Header 不能创建新记录。筛选项为 `id`、`identity`、`entry`、`protocol`，全部按原文精确匹配且同时成立。后两项分别筛选声明列表和登记列表，只要其中一列有匹配就保留该插件。不能把同一入口的两列相加当成两个候选。私有入口可仅按双方约定的来源和名称定位。

`snapshot` 立即返回 `{scanning, plugins}`。扫描期间 `scanning=true`，此时缺项可能只是尚未完成扫描。`watch` 在当前插件初始化成功且扫描完成后异步交付首次完整结果（可为空），之后只交付筛选结果变化后的完整快照。每代最多 64 个观察者。只需持续跟踪时直接使用 `watch`，无需在查询与监听之间自行补缝。

每次回调都可以用新表整体替换上次的缓存。扫描和排队期间的多次变化可能合并，短暂状态不保证逐次可见。即使列表是空的也要处理，这可能代表最后一个提供者已经离开。取消观察可阻止未开始的回调。

| 插件字段 | 含义 |
| --- | --- |
| `id`、`identity`、`name`、`version` | 插件 ID、来源身份、名称、插件版本。插件版本与协议版本独立 |
| `enabled` | 配置中的启用值，进入 Safe Mode 仍可为真 |
| `runtime` | `stopped` 已停止、`safe_mode` 已隔离、`starting` 正在初始化、`running` 初始化成功、`failed` 启动失败或本代致命错误 |
| `generation` | 当前代次标识，停止后为空。仅用于本次宿主会话 |
| `declared` | Header 中可能提供的 `{entry, protocol?}` 列表，无可用实例 |
| `registered` | 可用于发起协作的 `{entry, protocol?, instance}` 列表。无登记时为空 |

运行中不保证能立即响应。用 `==` 比较实例即可判断是否仍为同一次登记，不能把它持久化或当作跨快照稳定的 Lua 表键。选择、展示、是否重新绑定及是否切换到另一插件均由消费插件决定。目录不提供日志、设置值或其他插件内部的业务状态。

## 绑定与调用

只从 `registered` 取 `instance`。下面的消费插件优先采用用户指定的来源，未指定时只在恰好有一个可用实例时自动绑定。已有连接仍可用时不切换。这段选择策略完全在插件里，实际插件也可以列出所有来源交给用户。

```lua
local s = require "island.services"
local selected = nil  -- 可替换为消费插件保存的 identity
local active

local function connect(view)
    local candidates = {}
    for _, plugin in ipairs(view.plugins) do
        if not selected or plugin.identity == selected then
            for _, row in ipairs(plugin.registered) do
                if active and row.instance == active.instance then return end
                candidates[#candidates + 1] = row.instance
            end
        end
    end
    if #candidates ~= 1 then return end
    local link, why = s.bind(candidates[1], function(old, reason)
        if active == old then active = nil end
        print("连接失效", reason)
    end)
    if not link then print("无法连接", why) return end
    active = link
    local request, err = link:call("echo", "hello", {timeout_ms=2000}, function(data, failure)
        if active ~= link then return end
        if failure then print("请求失败", failure) return end
        print("收到", #data, "字节")
    end)
    if not request then print("未发出", err) end
end

local watch = s.watch({protocol="example.echo/1"}, connect)
```

`bind(instance, on_lost?)` 原子检查实例仍可用，返回 `link, nil` 或 `nil, err`。连接只指向一次登记。即使同一插件再次登记同名服务，也要重新取得实例。`link.instance` 可用于比较。撤销或退役后不能再提交调用，仍在运行的消费方会异步收到一次 `on_lost(link, "unavailable")`。旧连接的回调和新目录快照可能交错，需要按连接区分。

`link:call(operation, payload, options, done)` 返回 `request, nil` 或 `nil, err`。后者未被接收，不会调用 `done`。即使调用自己也不会同步进入处理函数。`operation` 与 `protocol` 使用相同的字符串格式限制。`payload` 和答复是至多 65,536 字节的 Lua 字符串，允许空串、NUL 和非 UTF-8 数据。指定 `{}` 时默认 5,000 毫秒。`timeout_ms` 取 1–60,000 的整数，从提交开始包含排队时间。宿主不会中断正在执行的 Lua 或原生代码。

已接收的请求在调用者消息泵中结算一次，成功为 `done(bytes, nil)`，失败为 `done(nil, err)`。期限约束的是提交答复的时刻，调用方繁忙时回调可能晚到。`request:cancel()` 可丢弃未分发的结果，`link:close()` 关闭连接、取消该连接上的请求并停止失效回调。两者首次生效返回 `true`。调用方退役也停止交付。取消无法回滚已执行的操作。

## 延迟答复

```lua
local s = require "island.services"
local reg = s.register({entry="slow"}, function(req)
    local task
    local reply = req:defer(function()
        if task then task:cancel() end
    end)
    task = island.after(50, function()
        local ok, err = reply:send(req.payload)
        if not ok then print("未送出", err) end
    end)
end)
```

`req.peer` 是宿主填入的直接调用者 `identity`。适配插件转发时使用自己的身份。`req.operation` 与 `req.payload` 由双方约定。`req:remaining_ms()` 返回剩余毫秒数，转发前检查是否还有时间。耗时工作应交给异步 API 或按插件协议分解成多步。

处理函数直接返回一个字节串，或在返回前调用一次 `req:defer(on_cancel?)` 并不返回值。调用方取消、退役或超时，或入口撤销时，仍在运行的提供方可收到一次异步取消回调。提供方自身退役时走插件卸载清理。`reply:send(bytes)` 首次提交成功返回 `true`，此后即使处理函数抛错也不能覆盖已提交的结果。超限返回 `false, "too_large"`，可在期限内缩小后再发。已结算或失效返回 `false, "closed"`。

## 失败与容量

| 错误 | 消费方可以据此判断的事实 |
| --- | --- |
| `busy` | 本代已达上限。每代各有 64 个连接、64 个发出请求和 64 个接收请求的名额。待回调的结果、待处理的取消也占用相应名额 |
| `too_large` | 请求超出单条上限，没有入队 |
| `closed`、`retired` | 连接已关闭或调用代次已退役 |
| `unavailable`、`timeout` | 实例失效或超时，提供方未领取该请求 |
| `unavailable_unknown`、`timeout_unknown` | 提供方已经领取，失效或超时前可能产生了副作用 |
| `handler_error`、`response_too_large` | 处理函数出错、违反返回约定或直接返回了过大的答复，操作可能已经执行 |

错误的参数类型、非法标识、重复登记等编程错误会抛出 Lua 异常。服务回调中未捕获的普通异常在当前插件生成诊断摘要，避免把消息原文带入诊断。原生异常仍按插件运行时规则处理。业务拒绝、状态版本、幂等键或查询结果的编码由双方定义。宿主不会自动重试，尤其不能因未知结果重复执行有副作用的操作。
