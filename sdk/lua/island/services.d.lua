---@meta island.services

---@class IslandServiceEntry
---@field entry string
---@field protocol? string # 作者自定的协议标识，精确匹配。

---@class IslandServiceInstance
---不透明的单次登记实例。可用 == 比较，不可持久化。

---@class IslandRegisteredService: IslandServiceEntry
---@field instance IslandServiceInstance

---@class IslandServiceGeneration
---只用于比较同一宿主会话内的插件代次。不能作为原生句柄或服务实例使用。

---@class IslandServicePlugin
---@field id string
---@field identity string # ID 和来源组成的稳定身份。
---@field name string
---@field version string
---@field enabled boolean # 配置值，实际运行状态看 runtime。
---@field runtime 'stopped'|'safe_mode'|'failed'|'starting'|'running'
---@field generation? IslandServiceGeneration
---@field declared IslandServiceEntry[]
---@field registered IslandRegisteredService[]

---@class IslandServiceSnapshot
---@field scanning boolean
---@field plugins IslandServicePlugin[]

---@class IslandServiceFilter
---@field id? string
---@field identity? string
---@field entry? string
---@field protocol? string

---@class IslandServiceHandle
---@field cancel fun(self: IslandServiceHandle): boolean

---@class IslandServiceRegistration: IslandServiceHandle
---@field notify fun(self: IslandServiceRegistration, topic: string, payload: string): integer?, integer|string # 入队数和丢弃数，或 nil 和错误码。

---@class IslandServiceCallOptions
---@field timeout_ms? integer # 含排队时间，1–60000 毫秒，默认 5000。

---@class IslandServiceReply
---@field send fun(self: IslandServiceReply, payload: string): boolean, string? # 首次有效答复成功。过大可改小再发。

---@class IslandServiceRequest
---@field peer string # 宿主填入的直接调用者 identity。
---@field operation string
---@field payload string # 最多 65536 字节，可含任意二进制。
---@field remaining_ms fun(self: IslandServiceRequest): integer
---@field defer fun(self: IslandServiceRequest, on_cancel?: fun()): IslandServiceReply # 只能在处理函数返回前调用一次。

---@alias IslandServiceCallback fun(payload: string?, err: string?)

---@class IslandServiceLink
---@field instance IslandServiceInstance
---@field call fun(self: IslandServiceLink, operation: string, payload: string, options: IslandServiceCallOptions, done: IslandServiceCallback): IslandServiceHandle?, string?
---@field subscribe fun(self: IslandServiceLink, topic: string, callback: fun(payload: string)): IslandServiceHandle?, string? # 只接收订阅成功后该实例该主题的新通知。
---@field close fun(self: IslandServiceLink): boolean # 取消未分发的回调。不会撤销已经执行的操作。

---@class IslandServices
---@field identity string # 当前插件的来源身份。
local services = {}

---登记只在本代初始化成功后可见，同名入口不能重复登记。
---@param entry IslandServiceEntry
---@param handler fun(request: IslandServiceRequest): string? # 直接返回字节串，或调用 request:defer() 后不返回值。
---@return IslandServiceRegistration
function services.register(entry, handler) end

---立即取当前目录，扫描中结果可能不完整。
---@param filter? IslandServiceFilter
---@return IslandServiceSnapshot
function services.snapshot(filter) end

---异步交付首次和变化后的完整筛选结果。用 {} 查看全部。
---@param filter IslandServiceFilter
---@param callback fun(snapshot: IslandServiceSnapshot)
---@return IslandServiceHandle
function services.watch(filter, callback) end

---只绑定一次具体登记。失效不会自动重连或切换。
---@param instance IslandServiceInstance
---@param on_lost? fun(link: IslandServiceLink, reason: string)
---@return IslandServiceLink? link
---@return string? err
function services.bind(instance, on_lost) end

return services
