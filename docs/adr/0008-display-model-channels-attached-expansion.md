# 显示模型：Channel、打扰等级与分离展开

插件发布什么、用户允许怎样被打扰、此刻显示什么，分别由插件、用户和宿主 Arbiter 决定。

## Channel

插件在 Header 的 `==Channels==` 块中静态声明 **Channel**，宿主无需执行插件即可读取。每个 Channel 是一类 Activity 或一类 Alert；同一插件内 Channel 名唯一，不区分种类。插件运行时用 `channel` 字段引用 Channel，用户在 `config.toml` 中逐项覆盖。

- 没有声明 Channel 的插件，隐含两个 Channel：名为 `default` 的 Activity Channel（`resident = "always"`），以及名为 `alert` 的 Alert Channel（`level = "banner"`）。
- 引用未声明的 Channel 时，按同种类的隐含 Channel 处理，并记 `warn` 日志，不拒绝。
- 宿主自身发出的提示（插件出错、Safe Mode 停用、看门狗）走保留的 `host` Channel，等级为 `banner`。

**Activity Channel 的常驻程度 `resident`：**

- `always`：参与 Dock 仲裁，在 Dock 胶囊内占据一个**单元**；也可以单独拖出成 Detached Blob，或与其他 Detached Blob 无缝融合（[ADR-0010](0010-seamless-multi-segment-fusion.md)）。
- `on_demand`：插件在每次 [Activity 发布](../plugin-api/publication.md#activity)时声明 `active`（默认 `false`）。活跃项自动参与 Dock 仲裁，不占临时轮换位置，不触发展开。Hidden 时不显示，恢复后按最新快照判断。已脱离的 Activity 保持 Placement。
  - 其余项可由单击 Idle、滚轮轮换或从[更多](../design/visual-and-motion.md#31-dock-按需唤出与更多)打开，作为临时单元进入 Dock。指针离开 Dock `3 s` 后，或用户再次滚轮时，滑出归还。显示期间可以拖出，拖出后成为 Detached Blob 并获得 Placement。
  - 从活跃转为非活跃时，若用户正展开该项，转为临时单元，避免打断操作；否则退出 Dock。活跃状态不改变 Channel 策略。
- `off`：完全不显示，也不能拖出。

**Alert Channel 的属性：**

- 打扰等级 `level`：由 Channel 决定，单次调用不能改；用户可以升级或降级。
- `enabled = false` 关闭整个 Channel。
- `break_fullscreen`：只对 `prominent` 有效。用户开启后，该 Channel 的 Alert 可以穿透全屏隐藏，不能穿透手动暂停。全屏白名单应用不触发 Hidden；最大化时收起 Dock 不影响 Alert 仲裁。

| 等级 | 形态 | 停留 | 抢占与排队 |
|---|---|---|---|
| `peek` | 作为临时首单元无缝滑入 Dock 胶囊（Idle 时撑开为单单元 Compact）；该临时单元不可拖动 | 固定 `1.5 s` | 同 Channel 的新 peek 原地替换旧的。不同 Channel 的 peek 排在当前 peek 之后。存在展开卡时直接丢弃，不排队 |
| `banner` | 附着在 Dock 上，展开为插件选择的 S/M/L 档 | 默认 `3 s`，悬停时暂停，移出后至少保留 `450 ms` | 遇到用户展开或另一个 banner 时，按先进先出排队。`ttl`（默认 `10 s`）从首次入队起算，不会重置，超时作废 |
| `prominent` | 附着在 Dock 上的 `Expanded-XL` 档，`1px` 内描边改用强调色 | 等待用户操作，最长 `30 s` | 立即抢占用户展开和 banner：被抢占的 banner 带剩余停留时长回到队列，用户展开收起后不自动恢复。多个 prominent 之间先进先出 |

**正在显示 Alert 时用户单击：**

- 岛外按下和外部窗口交互不代表用户处理了提醒，不结束 Alert，也不重置停留时间。
- 显示 banner 时单击其他单元或其他 Blob：banner 带剩余停留时长回到队列，被单击的单元展开。
- 单击 banner 的锚点（无单元命中或再次单击触发收起区）：banner 结束，原因 `user`。

Alert 可声明整条提醒的主操作 `on_click`，无需额外按钮。点击本体或键盘激活时，主操作和 `on_end("user")` 共用同一份带发布版本的回执；点子控件或关闭不触发主操作。同 `id` 的 Alert 原地更新。同 Channel、同等级更新只重置正在显示的 `peek` 的停留时间。Alert 结束后不转为 Activity。

**结局回传 `on_end(reason)`：**

| reason | 何时 |
|---|---|
| `timeout` | 停留到期（含 prominent 的 `30 s` 上限） |
| `user` | 用户关闭、激活提醒本体或单击其中按钮 |
| `preempted` | peek 被同 Channel、不同 `id` 的新 peek 替换 |
| `suppressed` | 到达或排队期间所属 Channel 被关闭；处于 Hidden 且不符合全屏穿透条件；peek 到达时已有展开卡 |
| `expired` | 排队超过 `ttl` |

插件自己调用 `dismiss()`、或插件卸载时，不回传。

## Transient

[临时岛](../plugin-api/publication.md#transient)承载短时交互。统一使用 `island.transient`，首发指定锚点和初始形态，内容快照指定展开布局与尺寸。默认在指针旁显示胶囊；也可定位到本插件 Activity、Dock、工作区或外部矩形。使用工作区锚点时，插件分别声明工作区定位点和窗口伸缩支点，宿主按两轴比例计算可用空间与动效，不按内容推断方向。宿主管理最终位置与 DPI，保持 Dock 所在显示器和 Placement 不变。复用 Activity 渠道与交互，`off` 抑制。

宿主同时最多显示一个临时岛。胶囊不占展开位，点按后保留紧凑锚点并打开独立展开卡。显式操作也可直达 Expanded，首个有效快照和目标窗口就绪后交接，失败时保留原界面。直达路径仍使用同一实色面板与 `8 DIP` 净距，且不产生跨 Blob 内容迁移。单根 View 与固定分栏互斥，沿用同一布局与命中机制。按发布身份核对事件，已关闭或已替换的句柄无法更新下一次发布。外部关闭时用 `on_end()` 通知插件。临时岛不排入 Alert 队列，不占 Dock 单元，也不进入 Placement。

快捷键绑定到持续存在的 Activity 或插件自定义操作。宿主从 Activity 发布自动生成展开入口；Transient 的一次性发布身份不作为绑定目标。快捷键展开与单击共用显示仲裁和焦点策略，不额外激活键盘导航。这样同一操作可改用不同呈现，见[从活动进入临时岛](../design/plugin-presentation.md#从活动进入临时岛)。

## 两层仲裁

两层各自决定一件事，互不挤占。展开层内容以独立展开卡显示在锚点胶囊外侧，Dock 仍在原位保留实时 Compact 内容。所有 Alert 都以 Dock 为锚点。

| 层 | 决定什么 | 抢占顺序（由高到低） |
|---|---|---|
| 锚点层 | Dock 本身显示哪些单元 | `peek` 临时首单元、`always` 单元和活跃或临时显示的 `on_demand` 单元。按需保留更多入口，全空时为 Idle |
| 展开层 | 全局唯一的展开位给谁 | `prominent` → 用户展开（含更多和 Transient）→ `banner` |

[自动隐藏停靠区](../design/visual-and-motion.md#3-pc-交互规范)只改变 Dock 的呈现。Stage 将锚点缩成紧贴所选工作区边缘的无单元小黑条，保留仲裁结果和 Placement。任何获准显示的 Alert 都在同一次布局中恢复 Dock，不改变提醒的优先级或计时规则。竖排时 `peek` 与悬停读数复用侧向附着体显示横向 Compact，仍属锚点层，展开位优先。

## 分离展开

Activity、Transient 与 Alert 的展开统一采用分离展开，决策细节见 [ADR-0017](0017-detached-solid-expanded-panels.md)；几何、材质与动效数值以[视觉与动效规范](../design/visual-and-motion.md)与[分离展开规格](../design/detached-expanded-cards.md)为准。

Activity 默认单击展开。开启「鼠标停留时展开」后，指针在 Dock 或 Detached Blob 的单元正文[停稳](../design/visual-and-motion.md#3-pc-交互规范)也算用户展开，沿用同一展开位和阅读保护。悬停不取代已展开的 Alert、更多或临时岛。两种触发方式共用以下规则：

- 目标单元所在的 Blob 作为**锚点胶囊**，保持原紧凑尺寸、位置、分段布局与全部内容；不拉宽、不吸收、不隐藏，只有 Detached 锚点在上下均放不下卡片时按现有避让规则临时移动，收起后恢复 Placement。
- **展开卡**是独立 `BlobId::Expanded` 浮卡，`floating = true`，对准锚点主轴中心向工作区内侧展开，净距固定 `8 DIP`，不建立液桥 `Coupling`。自由停放时优先向下，放不下时翻到上方；侧边 Dock 沿对应水平方向展开。
- 旁边的其他 Blob 留在原位，均照常实时更新；卡片与锚点各有独立轮廓、阴影、命中区与 Z 序。
- 展开卡使用宿主统一拥有的**面板表面**（`SurfaceRole::Panel`）：纯黑外观下为实色 `#06080D`、不采样桌面，插件 `expanded.background` 仅作最大 `30%` 权重的低对比度背景罩染；亚克力/液态玻璃下与紧凑胶囊共用全局材质和桌面采样，插件背景作为主题层叠在材质之上。内描边与 Expanded 双层阴影沿用既有规则，`prominent` 使用强调色内描边。

用户主动展开的 Activity 和 Transient 可选择 S、M、L 或 XL。XL 复用现有大尺寸几何。强调色描边、抢占和等待处理仍由 `prominent` 等级决定。Alert 只声明 S、M 或 L，以免降级为 `banner` 后仍占用 XL。

锚点与展开卡各自持有独立内容树，**不进行跨 Blob 内容迁移或节点扣除**。同一显式 `key` 可同时在锚点和卡片各渲染一次，回调按各自呈现路径解析；带 Key 容器内未标 Key 的后代按相对于最近带 Key 祖先的子路径匹配。同一呈现的同一方向内，重复 Key 只有原树序第一项获得稳定身份。Key 仍用于同一呈现内部的内容过渡、控件身份、滚动阅读位置与动作路由。

- 展开入场只改变卡片自身：`scale 0.94→1`、朝锚点位移 `8→0 DIP`、`opacity 0→1`，目标矩形固定不变；锚点保持不变。
- 收起先撤销卡片命中，再 `scale→0.96`、位移 `0→6 DIP`、`opacity→0`；收起途中重新展开从当前弹簧状态续接。
- 卡片不透明度低于 `0.65` 时不接受指针或键盘命中；锚点始终可交互。锚点、卡片及两者之间的连接走廊合并外扩 `12 DIP` 为阅读保护区，离开 `450 ms` 后收起。
- 降低动态效果保持同一 `8 DIP` 间隙与卡片目标几何，取消缩放和位移，仅做 `0.10 s` 临界阻尼透明度过渡。

## Considered Options

- **整体变形**：Compact 的上下文丢失；在 Compact+Minimal 下展开，必须先把另一个 Blob 并入。
- **锚点拉宽并与卡片一体融合（旧方案）**：亮色或繁忙桌面下展开面板材质采样会透出背景亮带，且锚点内容与布局被重塑，结构层次不清。
- **锚点改为宿主统一标题栏**：丢失实时信息和紧凑入口。
- **要求插件在 Expanded 只写增量内容**：去重负担落在每个插件作者身上，效果也不统一。
- **按单次调用指定等级**：用户无法按类别控制打扰，而插件总有把等级调高的动机。

## Consequences

- `ActivitySnapshot` 用 `channel` 替代 `kind`。Alert 单独建模，带 `channel`、`duration`、`ttl`；等级由宿主按 Channel 策略解析。
- Arbiter 的输入增加 Channel 用户策略、Detached 集合和 Alert 队列。core 测试必须覆盖两层仲裁、抢占与排队。
- 常规 Expanded-XL 从停靠边缘向内最多占用 `8 + 34 + 8 + 260 = 310 DIP`；展开卡不拉宽锚点，旁边 Blob 与锚点单元均不让位。
- 渲染器按表面角色区分纯黑 Panel 实色合成与全局材质路径；亚克力/液态玻璃下 Panel 与 Compact 共用材质绑定与桌面捕获。全幅背景仅覆盖所属展开卡内轮廓（纯黑外观下受 `30%` 罩染上限约束，材质外观下直接叠在材质之上）；主体背景仅覆盖所属收起胶囊的内轮廓，均独立于正文 Key，不跨呈现迁移。
- 命中判定需覆盖锚点、展开卡与两者连接走廊；卡片入场未达 `0.65` 或退场后立即撤销命中。
