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
