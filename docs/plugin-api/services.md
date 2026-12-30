# 插件协作

`require "island.services"` 返回本宿主的服务接口。一个插件可以同时提供和消费多种服务。宿主识别入口、来源、实例和运行状态，协议标识、操作及载荷含义由作者约定。功能尚未发布，使用与目标构建配套的 [LuaLS 声明](../../sdk/lua/island/services.d.lua)。

即使没有静态声明，只要插件依赖该模块，发布时也应把 `@min_host` 设为支持它的宿主版本。CLI 不会从 Lua 源码推导最低版本。内置模块先于插件目录中的同名模块加载，已有插件若自带 `island/services.lua`，请给私有模块改名。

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
| `generation` | 用 `==` 比较当前会话内的不透明代次标识，停止后为空。不能作为原生句柄或服务实例使用 |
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
| `busy` | 调用方或提供方达到容量上限。每代各有 64 个连接、64 个发出请求和 64 个接收请求的名额。待回调的结果、待处理的取消也占用相应名额 |
| `too_large` | 请求超出单条上限，没有入队 |
| `closed`、`retired` | 连接已关闭或调用代次已退役 |
| `unavailable`、`timeout` | 实例失效或超时，提供方未领取该请求 |
| `unavailable_unknown`、`timeout_unknown` | 提供方已经领取，失效或超时前可能产生了副作用 |
| `handler_error`、`response_too_large` | 处理函数出错、违反返回约定或直接返回了过大的答复，操作可能已经执行 |

错误的参数类型、非法标识、重复登记等编程错误会抛出 Lua 异常。服务回调中未捕获的普通异常在当前插件生成诊断摘要，避免把消息原文带入诊断。原生异常仍按插件运行时规则处理。业务拒绝、状态版本、幂等键或查询结果的编码由双方定义。宿主不会自动重试，尤其不能因未知结果重复执行有副作用的操作。

## 普通通知和状态同步

目录观察仅跟踪插件、声明和登记。下面两段分别放入提供和消费插件，演示作者约定的 `example.counter/1`。双方约定 `read` 返回当前计数，`advance` 递增并发布新计数。这个计数在本次登记期间只增不减，因此也可以用作版本号。

```lua
local s = require "island.services"
local value, registration = 0, nil
registration = s.register({entry="counter", protocol="example.counter/1"}, function(req)
    if req.operation == "advance" then
        value = value + 1
        local accepted, dropped = registration:notify("changed", tostring(value))
        if not accepted then print("发送失败", dropped)
        elseif dropped > 0 then print("未入队", dropped) end
    end
    return tostring(value)
end)
```

消费插件选择唯一的可用入口，先订阅，再读取当前值。观察者在每次启用时都会收到首个目录快照。即使停用前已经同步过，也要重新绑定、订阅和查询。

```lua
local s = require "island.services"
local active
local watch = s.watch({protocol="example.counter/1"}, function(view)
    local candidate
    for _, plugin in ipairs(view.plugins) do
        for _, row in ipairs(plugin.registered) do
            if candidate then return end  -- 多个候选时保留现状
            candidate = row.instance
        end
    end
    if not candidate or (active and active.instance == candidate) then return end

    local link, why = s.bind(candidate, function(old)
        if active == old then active = nil end
    end)
    if not link then print("绑定失败", why) return end
    active = link
    local latest = -1  -- 每个新实例独立比较
    local function apply(bytes)
        if active ~= link then return end
        local value = tonumber(bytes)
        if value and value > latest then
            latest = value
            print("当前计数", value)
        end
    end

    local sub, err = link:subscribe("changed", apply)
    if not sub then
        print("订阅失败", err)
        link:close()
        active = nil
        return
    end
    local request, failure = link:call("read", "", {}, function(bytes, reason)
        if reason then print("查询失败", reason) else apply(bytes) end
    end)
    if not request then print("无法查询", failure) end
end)
```

- `link:subscribe(topic, callback)` 成功返回 `sub, nil`。从登记成功起该实例对此主题的新通知可入队。回调异步接收一个字节串。每次订阅独立计数，`sub:cancel()` 可单独撤销。每个接收代次最多 64 个订阅，包含尚未清理的失效回调。超过上限返回 `nil, "busy"`，连接失效时的错误码与调用相同。
- `registration:notify(topic, payload)` 返回 `accepted, dropped`，按匹配的订阅份数计。无人订阅时为 `0, 0`。入口尚未发布、已撤销或退役返回 `nil, "unavailable"`，消息过大返回 `nil, "too_large"`。主题精确匹配，格式与操作名相同。载荷上限同请求。没有通配、历史回放或隐式状态缓存。
- 每个接收代次有一个独立的 64 项先进先出队列。队满时丢弃本次新增的份额，其他接收者、目录观察和请求答复有独立的名额。`accepted` 只表示已入队。取消订阅、关闭连接、入口失效和代次退役会清除相应的排队通知。已取出分发的通知可能继续执行。禁用期间没有订阅，错过的普通通知不会补发。
- 订阅后再查可避免两步之间没有监听，查询答复和通知的先后顺序仍不确定。上例用较新的计数覆盖旧值。若值会回退，双方可单独约定版本号。末次通知也可能丢失，要求状态收敛的插件要安排重新查询的时机。若业务必须补齐每一条变化，可由提供者保存记录、消费者按游标请求缺项，双方自行约定去重和保留期限。

## 协议兼容与适用范围

`@api` 对应宿主 API。插件的 `version`、协议标识里的版本和业务数据的修订号分别演进。共享协议的作者可约定忽略未知字段等兼容规则。需要同时服务两代消费者时，可登记两个不同名字的入口，分别使用两个协议标识。宿主不比较版本高低，也不判定实现是否合规。

| 场景 | 插件作者的工作 |
| --- | --- |
| 共享协议 | 按协议标识列出候选，检查所需语义是否一致，再选定登记实例。同一个协议可以有多个实现 |
| 私有约定 | 双方约好来源身份、入口名和消息格式，可省略协议标识。私有表示约定范围，其他受信任插件也能发现和调用 |
| 第三方适配 | 适配插件绑定上游、另行登记下游，翻译消息并处理上游失效和超时。陌生标识本身不能让程序推导业务含义 |
| 大结果和持续数据 | 将数据分块，消费方带游标逐块拉取并限制并发。双方约定分块上限、终止条件和中途失败的恢复方式。宿主没有连续字节流接口 |
| 长任务 | 短请求返回任务编号，之后发出进度提示或按编号查询。取消一次请求不会自动取消业务任务 |
| 可靠事件 | 有此需求时由协议双方约定序号、保留、确认、补查和幂等。需要跨重启恢复时须自行持久化，并处理历史过期 |

可运行的联测包括[共享、私有与第三方适配](../../crates/island-script/tests/runtime/services/routing.rs)、[多协议并发、任务编号和分块拉取](../../crates/island-script/tests/runtime/services/scenarios.rs)、[普通通知与状态版本](../../crates/island-script/tests/runtime/services/notices.rs)、[停用与重新启用](../../crates/island-script/tests/supervisor/services.rs)和[异常退出与重启](../../crates/island-script/tests/runtime/services/lifecycle.rs)。分块示例使用提供方进程内记录，未提供跨进程持久性保证。

接口限于同一宿主中的[受信任插件](../adr/0003-trusted-in-process-plugins.md)，没有额外的协作权限分配、外部调用入口或自动协议翻译。`island.on` 的插件本地事件和 [Windows 系统通知](notifications.md)保留各自的语义。
