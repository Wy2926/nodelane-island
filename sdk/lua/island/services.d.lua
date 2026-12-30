---@meta island.services

---@class IslandServiceEntry
---@field entry string
---@field protocol? string # 作者自定的协议标识，精确匹配。

---@class IslandServiceInstance
---不透明的单次登记实例。可用 == 比较，不可持久化。

---@class IslandRegisteredService: IslandServiceEntry
---@field instance IslandServiceInstance

---@class IslandServicePlugin
---@field id string
---@field identity string # ID 和来源组成的稳定身份。
---@field name string
---@field version string
---@field enabled boolean # 配置值，实际运行状态看 runtime。
---@field runtime 'stopped'|'safe_mode'|'failed'|'starting'|'running'
---@field generation? integer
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

---@class IslandServiceRequest
---@field operation string
---@field payload string

---@class IslandServices
---@field identity string # 当前插件的来源身份。
local services = {}

---登记只在本代初始化成功后可见，同名入口不能重复登记。
---@param entry IslandServiceEntry
---@param handler fun(request: IslandServiceRequest): string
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

return services
