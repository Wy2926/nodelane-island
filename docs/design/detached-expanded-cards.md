# 分离式实色浮卡展开方案（交接设计规格）

> **状态**：已实现（Implemented）
> **日期**：2026-12-21（2026-12-22 修订：亚克力/液态玻璃外观下展开卡跟随全局材质与桌面采样，纯黑外观保持实色面板）
> **适用仓库**：`E:\nodelane-island`（Windows 11 / Windows 10 22H2 x64，Rust + Win32 + DirectComposition + D3D11 + Direct2D/DirectWrite）
> **配套插件仓库**：`E:\island-plugins`（只读基线，`origin/main` 提交 `0888320`，干净工作区）
> **参考图**：[分离式实色浮卡目标形态](../images/detached-expanded-reference.png)
> **实现效果**：[分离展开实现截图（锚点胶囊常驻 + `8 DIP` 外独立展开卡；截图为纯黑外观）](../images/detached-expanded-result.png)
> **问题样例**：[统一玻璃面板展开态的问题截图](../images/detached-expanded-problem.png)（旧实现历史对照，已由本规格取代）
> **关联文档**：[视觉与动效规范](visual-and-motion.md)、[显示模型与分离展开](../adr/0008-display-model-channels-attached-expansion.md)、[多段无缝融合](../adr/0010-seamless-multi-segment-fusion.md)、[插件呈现](plugin-presentation.md)、术语表 [`GLOSSARY.md`](../../GLOSSARY.md)

本文档是实现契约。实现、联测、文档与设计验收均以本文件为准；与旧规范冲突时，以本文件为准，并按下文章节同步修订旧规范与 ADR。

---

## 1. 结论与目标

### 1.1 一句话方案

把**所有展开内容**（Activity、Transient 的 Expanded、`banner` / `prominent` 提醒）统一为：

> **顶部锚点胶囊保持原尺寸常驻 + 下方独立展开卡，固定 `8 DIP` 间距、无液桥耦合、无锚点拉宽/吸收、无内容跨 Blob 迁移；纯黑外观下展开卡采用宿主统一拥有的不透明深色面板表面，亚克力/液态玻璃外观下跟随全局材质与桌面采样并显示插件主题背景。**

紧凑胶囊（Anchor）与展开卡共享 Solid / Acrylic / Liquid Glass 外观材质：Pure Black 下展开卡为宿主实色面板；亚克力/液态玻璃下两者共用同一材质着色路径，桌面采样覆盖所有可见材质表面。

### 1.2 必须达成的目标

1. **可读性稳定**：纯黑外观下任何壁纸、亮色网页、繁忙桌面或捕获失败环境下，展开卡正文对比度恒定；亚克力/液态玻璃外观下沿用现有材质遮罩、着色与回退保证可读性，不出现旧展开专用材质因子造成的亮带或断层。
2. **结构清晰**：锚点胶囊负责入口、常驻状态和紧凑读数；展开卡负责完整信息与操作；两者视觉上明确分离。
3. **宿主统一负责外观**：插件只提供内容布局与可选装饰性 `expanded.background`，不负责卡片底色、圆角、阴影、透明度和可读性。
4. **插件零改动**：`E:\island-plugins` 保持干净上游基线，不改插件源码、版本、截图清单或发行包。
5. **性能不退化**：保持宿主现有约束——UI 线程只消费快照、逐帧零堆分配、零日志格式化、静止零帧零唤醒；亚克力/液态玻璃下展开卡复用现有桌面采样与材质路径，不新增采样线程或额外 GPU 通道；纯黑外观不采样。
6. **可降级/兼容**：不依赖 DXGI Desktop Duplication；远程桌面、安全桌面、纯黑模式、降低动态效果、多显示器、四边 Dock、任务栏 Dock 均保持正确。

### 1.3 非目标（本方案不做）

- 不移植 Wacisland 的 DXGI Desktop Duplication + 单通道折射管线；展开卡仅复用宿主现有 GDI/材质采样路径。
- 不修改任何插件源码、插件布局、插件背景绘制代码。
- 不改变 Alert 等级、排队、抢占、TTL、`on_end`、Click 回执等业务语义。
- 不改变 `peek` 临时单元现有“无缝滑入 Dock 胶囊”的紧凑形态与时长。
- 不改变菜单、焦点环、网页面板、设置页的绘制路径。
- 不调整 Compact / Minimal 的尺寸、Slot 划分、字号阶梯和插件视口 API。

---

## 2. 当前代码基线与交接前提

### 2.1 仓库状态

| 仓库 | 分支/基线 | 当前状态 | 处理要求 |
| --- | --- | --- | --- |
| `E:\nodelane-island` | `feat/visual-materials`，HEAD `c856d3c` | 含上一轮未提交的 A+B 统一展开、材质增强、截图排除修复、文档改动 | **不要 `git reset --hard` 或覆盖未知改动**。先在 `target/` 留一份补丁备份；确认哪些是上一轮材质 WIP、哪些是必须保留的独立缺陷修复（见 2.2）。 |
| `E:\island-plugins` | `origin/main` `0888320` | 已还原为干净上游 | 实现与验收期间必须保持 `git status --short` 为空。不得为方便实现而改插件。 |

### 2.2 上一轮工作区中可保留/需替换的内容

保留（独立缺陷修复或通用能力，逐块核对）：

- 截图/录屏覆盖层识别与桌面采样暂停：`crates/island-win/src/foreground.rs`、`crates/island-win/src/render/backdrop.rs` 及相关测试。
- `crates/island-win/src/render/surface.rs` 中 `style.w` 缩放随常量初始化传递的修复。
- `crates/island-win/src/render/blob.hlsl` 中“插件背景以预乘 Alpha 与桌面采样正确合成”的通用正确性修复；但**展开面板材质分支**（下文 6.2 的 `panel` 因子/强遮罩/展开态折射收边逻辑）按本方案不再用于面板，需清理或明确不可达，避免死代码。
- 已有 A+B 架构中的：`floating` 路径、`floating_rect` / `floating_side_rect` 几何、提醒独立阴影与无耦合规则、回归测试框架。

替换或移除：

- Activity/Transient 展开的 `unified` 一体卡片逻辑：锚点拉宽、零净距、`k = 28` 耦合、锚点吸收（`absorbed`）、分段位置重算、跨 Blob 迁移扣除。
- 展开面板使用桌面材质（`panel` 因子）的全部材质增强。
- 上一轮因“统一玻璃面板”而修改的 `docs/design/visual-and-motion.md` 规则与相关测试断言；按第 8 节文档任务形成最终版本。

### 2.3 可直接复用的现有实现

- `crates/island-core/src/geometry.rs`：`floating_rect`、`floating_side_rect`（当前用于提醒浮卡，固定 `8 DIP` 净距、优先下方、放不下翻上、工作区钳制）。
- `crates/island-core/src/stage/composition.rs`：`Target` 的 `floating` 标记与提醒浮卡展开流程。
- `crates/island-core/src/scene.rs`：`SceneBlob.floating`、`Frame::rebuild` 对 `floating` 跳过液桥耦合、独立阴影计算。
- `crates/island-win/src/render/blob.hlsl`：逐 Blob 的 SDF、内描边、双层解析阴影、内容层合成框架。
- 全部 Expanded 布局、Slot 定义、分页器、滚动正文、焦点环与键盘导航。

---

## 3. 术语与固定参数

### 3.1 术语（实现时同步更新 `GLOSSARY.md`）

| 术语 | 定义 | 禁止/避免 |
| --- | --- | --- |
| **锚点胶囊（Anchor Capsule）** | 展开时留在停靠位置、保持紧凑形态的 `BlobId::Anchor` 胶囊；承载常驻状态与入口。 | 主岛、底座、标题栏 |
| **展开卡（Expanded Card）** | 由 `BlobId::Expanded` 承载的独立实色面板；显示插件 Expanded 视图与操作。 | 浮窗、子岛、弹窗、面板窗口 |
| **分离展开（Detached Expansion）** | 锚点胶囊与展开卡以固定净距并列显示、无液桥耦合、无锚点形变的展开方式。 | 弹出、分离式弹窗、分裂岛 |
| **面板表面（Panel Surface）** | 宿主拥有的展开卡表面：纯黑外观为不透明深色底层；亚克力/液态玻璃下跟随全局材质并参与桌面采样。 | 玻璃底、毛玻璃卡 |
| **背景罩染（Backdrop Wash）** | 纯黑外观下插件 `expanded.background` 按最大权重叠在实色面板上的视觉处理；材质外观下作为插件主题层叠在材质表面之上。 | 背景图、透射层、毛玻璃 |
| **间隙（Gap）** | 锚点胶囊外轮廓与展开卡外轮廓之间的固定净距，`G = 8 DIP`。 | 液桥、缝隙 |

### 3.2 固定参数总表

所有数值均为 DIP；物理像素换算统一由宿主现有 DPI 逻辑处理。

| 参数 | 数值 | 说明 |
| --- | --- | --- |
| `GAP` | `8.0` | 锚点与展开卡净距；全动效与降低动态效果相同；不因尺寸/停靠边变化 |
| 卡片尺寸 `S` | `380 × 84`，`R = 36` | 与现有 Expanded 表格一致 |
| 卡片尺寸 `M` | `380 × 144`，`R = 38` | 同上 |
| 卡片尺寸 `L` | `380 × 204`，`R = 38` | 同上 |
| 卡片尺寸 `XL` | `480 × 260`，`R = 40` | 同上；为多行 Activity、Transient 与 `prominent` |
| 窄屏卡片宽 | `min(尺寸宽, monitor_width_dip - 32)` | 与现有一致；高度不变，内容按现有布局收缩 |
| 锚点胶囊 | 横排 `高 34`，竖排 `宽 34`，端部全圆角 | 展开不改变其尺寸/位置（避让下移除外）；不拉宽、不吸收 |
| 面板底色 `panel.base` | `#06080D`，不透明 `alpha = 1.0` | sRGB；宿主统一拥有 |
| 背景罩染最大权重 | `0.30` | 仅对 `Slot::Background` 内容层生效，见 5.3 |
| 面板内描边 | `1` 物理像素，顶部 `#FFFFFF24` → 底部 `#FFFFFF0C` | 使用现有内切描边机制；`prominent` 改为强调色 `60% → 30%` |
| 面板阴影 | 外阴影：偏移 `(0, 12)`、`σ = 16`、`#00000066`；接触阴影：偏移 `(0, 2)`、`σ = 3`、`#00000040` | 复用 `visual-and-motion.md` §4.1 Expanded 阴影表；与锚点独立合成，不共用并集轮廓 |
| 锚点阴影 | 沿用 Compact 档 | 独立计算，不被卡片阴影替换 |
| 命中容差值 | `12.0` | 锚点/卡片/连接走廊外扩 12 DIP 内仍视为在展开区内 |
| 收起延迟 | `450 ms` | 沿用阅读保护延迟 |
| 卡片可交互透明度阈值 | `0.65` | 卡片表面不透明度低于该值时卡片内命中无效；锚点始终可交互 |
| 卡片入场形变 | `scale 0.94 → 1.00`，向锚点方向位移 `8 → 0`，`opacity 0 → 1` | 弹簧见 7.2；不改变布局测量，文本按最终布局绘制 |
| 卡片退场 | `scale 1.00 → 0.96`，向锚点方向位移 `0 → 6`，`opacity → 0` | 先禁用卡片命中，再退场 |
| 卡片背景罩染默认值 | `WASH_MAX = 0.30` | 常量置于宿主渲染配置，不新增用户偏好（第一阶段） |
| 面板区域桌面捕获 | **禁止** | 面板不消费桌面纹理；材质只服务紧凑胶囊，见 6.3 |

---

## 4. 目标视觉与几何规格

### 4.1 结构示意（顶部 Dock 横排）

```text
        ┌──────────────────────────┐
        │  ● 活动A   ● 活动B  …    │   ← 锚点胶囊：保持 Compact 34 DIP 高、原宽度、材质不变
        └──────────────────────────┘
                 ↕ 8 DIP 透明间隙（无液桥、无填充、无描边）
        ╭──────────────────────────────────────╮
        │                                      │
        │           展开卡（实色面板）           │   ← 独立 Blob / 独立圆角 / 独立阴影
        │   Expanded Views（原插件布局不变）      │      纯黑实色面板；亚克力/玻璃跟随材质
        │                                      │
        ╰──────────────────────────────────────╯
```

- 顶部 Dock 卡片在锚点下方；底部 Dock 卡片在锚点上方。
- 左侧 Dock 卡片在锚点右侧；右侧 Dock 卡片在锚点左侧（沿用 `floating_side_rect`）。
- 自由停放的 `Detached Blob` 锚点默认卡片在下方；下方不足时翻到上方；两者都不足时按现有浮动规则在工作区内调整锚点位置，收起后恢复 `Placement`。
- 锚点与卡片在主轴方向中心对齐（横排对中心 X，竖排对中心 Y）；仅在工作区边缘钳制导致宽度不足/越界时偏移，间隙仍为 8 DIP。

### 4.2 锚点胶囊规则

1. 锚点 `Target.rect` 始终取未展开的紧凑布局尺寸与位置；**禁止**使用 `unified_size` 拉宽/拉高。
2. 展开期间锚点不吸收、不缩成 Idle、不隐藏；包括单单元 Dock（`segments.len() == 1`）也保持原胶囊。
3. 锚点内保留全部 Compact 内容；**不执行**跨 Blob 的 Key 迁移扣除，不省略任何元素。Compact 与 Expanded 是两棵独立呈现树，同一个 Key 可以同时在锚点和卡片各渲染一次，回调仍按各自路径/呈现解析。
4. 锚点不参与零净距/液桥耦合；与卡片同簇时也不建立 `Coupling`。
5. 锚点外观：
   - 默认 Solid / Acrylic / Liquid Glass 材质继续作用于锚点胶囊；
   - 悬停、按下、选中、分段交互、分页/Wheel 切换逻辑保持现状；
   - 展开后的活动单元在锚点中保持原紧凑读数，作为常驻状态入口。
6. 锚点位置仅允许在卡片无空间时按现有 `Detached` 避让规则临时下移（横排）或左/右移，收起后恢复；不得因展开而重新居中或改变停靠边距。

### 4.3 展开卡几何规则

1. 卡片矩形由现有 `floating_rect` / `floating_side_rect`（净距 `8 DIP`）计算；`card_rect` / `card_side_rect` 的零净距路径不得再用于任何 Expanded 目标。
2. 卡片是独立 `BlobId::Expanded(anchor)`，`floating = true`；与锚点无 `Coupling`。
   - `Target.floating = true`；
   - `Frame::rebuild` 对 `b.floating` 跳过所有液桥/一体卡片耦合；
   - 删除 `span.1 >= span.0 - 0.5 && gap.abs() < 0.5 && span.0 > 34.5` → `k = 28` 的一体卡片分支或确保其不可达并清理。
3. 展开卡沿用插件的 `ExpandedViews` Slot 布局、`ExpandedSize` 与现有 `layout::expanded` 尺寸约束；卡片自身不拉伸内容去填满高度，多余空间按现有布局规则居中/留白。
4. 卡片不使用 `absorbed` 逻辑；`Target.absorbed` 在分离展开下恒为 `false`。
5. 缩窄规则：工作区宽度不足时卡片宽度取 `min(preset.width, monitor_width_dip - 32)`，高度不变；插件布局按现有协议收到实际可用宽度完成收缩/省略。
6. 间隙中不得出现液体填充、连接描边或锚点拉宽形成的暗区；阴影可以自然衰减进入间隙（两层独立阴影叠加），但不得把间隙填成实体。

### 4.4 多层/多单元场景

- Dock 中有多个单元时，展开其中任意一个：锚点保持多单元胶囊完整宽度与所有单元位置；卡片出现在胶囊外侧 8 DIP；首次展开不移动/不重算已有分段坐标。
- 单击同胶囊内另一单元：锚点不动；展开卡切换到新单元内容，卡片几何按 `spring.morph.retarget` 平滑调整尺寸；旧内容按现有内容过渡规则退出。
- 单击当前已展开单元或锚点本体：收起卡片，保留锚点胶囊。
- 锚点被整体拖动（若现行展开期间允许）：卡片随锚点相对位置重算，保持同一侧与 8 DIP 间隙并夹在工作区内；不允许独立拖动展开卡。
- 展开卡不参与 Dock 融合、不参与 Placement、不被拖出；`peek` 紧凑临时单元仍按旧规则滑入胶囊。

---

## 5. 材质、背景与层次规范

### 5.1 宿主面板表面（唯一默认）

展开卡所有像素由宿主统一负责：

1. 纯黑外观（`material = solid`）下卡片轮廓内为不透明实色底层 `panel.base = #06080D`；轮廓边缘仅由 1 物理像素 SDF 抗锯齿过渡。
2. 纯黑外观下不采样桌面纹理：展开卡内部不读取 `backdrop_tex`，不执行模糊、折射、色散、棱镜高光、桌面亮度抑制或边缘玻璃辉光。
3. 亚克力 / 液态玻璃外观下，展开卡与 Compact/锚点共用同一材质着色路径（桌面采样、模糊、折射/色散、着色、遮罩与高光），采样不可用时使用同一回退外观；插件 `expanded.background` 作为主题层直接叠在材质表面之上。
4. 卡片不使用展开专用材质因子或额外玻璃收边；只允许：
   - 单层外轮廓内切描边（见 3.2）；
   - 独立双层解析环境阴影（外阴影 + 接触阴影）；
   - 纯黑外观下的背景罩染或材质外观下的插件主题背景（5.3）；
   - `prominent` 强调色描边（顶部 60% → 底部 30%，与外轮廓内切）。
5. 卡片背景内部不得出现宿主添加的二级透明卡片、嵌套圆角容器或第二层投影（插件既有内部布局在首阶段不改）。

### 5.2 与全局材质开关的关系

- 全局 `material = solid | acrylic | glass` 同时作用于**紧凑胶囊 / 锚点 / 展开卡**。
- 纯黑外观下展开卡为实色面板；亚克力/液态玻璃下与紧凑胶囊共用材质路径，同一内容的卡片主体随材质与桌面变化（玻璃与亚克力外观不同）。
- 锚点与展开卡若为 Glass/Acrylic，按原流程采样桌面；采样区域覆盖所有可见材质表面的并集（见 6.3）。
- 材质切换时锚点与展开卡同步更新材质；纯黑/隐藏释放采样纹理。

### 5.3 插件全幅背景 → 背景罩染

插件 `ExpandedViews.background`（`Slot::Background`）继续接收并按原布局绘制到独立内容层；宿主不得忽略它（保持天气、额度等插件的识别度），但**不得让它直接决定卡片底色或成为透明玻璃底**。

合成公式（预乘 BGRA，卡片局部坐标，轮廓覆盖 `cover` 内）：

```text
base_rgb   = #06080D 的 sRGB 分量（非预乘 0..1）
base_a     = 1.0

bg_premul  = 背景内容层在该像素的预乘 RGB
bg_a       = 背景内容层 alpha
wash_a     = clamp(bg_a * WASH_MAX, 0, WASH_MAX)
wash_rgb   = bg_premul * WASH_MAX

panel_rgb  = base_rgb * (1.0 - wash_a) + wash_rgb
panel_a    = 1.0
```

其中 `WASH_MAX = 0.30`。效果：

- 插件背景是纯白时，最亮结果约为 `base` 与 30% 白混合（约 `#505257`），白字对比度仍 ≥ 7:1；亮色天气天空、额度渐变只作为低对比度氛围色。
- 插件背景透明/缺失时得到纯面板底色 `#06080D`。
- 背景罩染只在所属展开卡轮廓内生效（SDF 裁剪），不向锚点、间隙或相邻 Blob 溢出。
- 背景内容层中不得承载必须阅读的正文/操作（沿用插件契约：`expanded.background` 只作装饰；正文和操作在 Slot 内）。

### 5.4 文字与层级

- 正文、标题、读数、按钮全部沿用现有前景色、字号、字重与 Slot 布局；面板底色保证无需额外局部渐变遮罩即可读。
- 卡片内禁止新增嵌套玻璃/圆角卡片视觉；宿主自有的页面指示、边框等使用单一低对比度线性元素。
- 插件内部的现有卡片（例如额度插件已有内层布局）首阶段保持原样渲染；其视觉清理属于后续独立插件任务，不纳入本方案，不得在本方案中修改插件仓库。

---

## 6. 渲染与着色器实现规格

### 6.1 表面角色标记

在 SDF 渲染路径为每个 Blob 标记表面角色（推荐显式字段，便于测试与后续扩展）：

```text
enum SurfaceRole {
  Compact = 0,  // 使用全局 VisualMaterial（Solid/Acrylic/Glass）与桌面采样
  Panel   = 1,  // 分离展开卡：纯黑外观走实色面板 + 背景罩染；亚克力/玻璃跟随全局材质
}
```

- `SurfaceRole::Panel` 判定条件：`SceneBlob.id` 为 `BlobId::Expanded(_)` 且 `SceneBlob.floating == true`。所有分离展开卡在场景中必须满足该条件。
- 可将角色作为 `Blob` 常量字段（如 `uint role`）传入着色器；同步更新 `crates/island-win/src/render/surface.rs` 的 `Blob` / `Constants` 布局和 `size_of::<Constants>()` 断言，并保持 `#[repr(C)]` 与 HLSL `cbuffer` 完全一致。
- 不推荐复用 `style` 全局字段或 `background` 高位打包作为隐藏约定；若采用位标记必须在代码中集中封装并有断言测试。

### 6.2 着色器分支

在 `blob.hlsl` 的逐组输出处按 `role` 与 `style.x` 分支：仅纯黑外观（`style.x == 0`）的 `Panel` 走实色面板并在材质/回溯采样之前短路；亚克力/液态玻璃的 `Panel` 走下方通用材质分支：

```hlsl
// 伪代码；在现有最近的 Blob 计算得到 cover / d / shade / ink / rim 后：
if (role == PANEL && style.x == 0) {
    // 纯黑外观：不读取 backdrop_tex，不调用 sample_backdrop，不做折射/色散/光带
    float3 base = float3(0.0235, 0.0314, 0.0510); // #06080D 归一化 sRGB 分量，与宿主面板着色约定一致
    float bg_a = saturate(decor_alpha);            // 来自 content.Load(background layer)
    float wash_a = bg_a * WASH_MAX;                // WASH_MAX = 0.30；最大有效透明度 0.30
    float3 wash_rgb = decor * WASH_MAX;            // decor 为预乘背景层 RGB
    float3 rgb = base * (1.0 - wash_a) + wash_rgb;
    // bg_a == 0 时 wash_a = wash_rgb = 0，结果即纯面板底色

    float3 stroke_rgb = stroke * rim;              // 内切 1 物理像素描边
    float4 ink = content.Load(int4(position.xy, group, 0));
    float ink_a = ink.a * cover;
    float panel_a = cover * b.opacity;             // 入场/退场透明度
    float3 premul = rgb * panel_a * (1.0 - ink_a) + ink.rgb * cover + stroke_rgb * (1.0 - ink_a);
    float4 layer = float4(premul, panel_a * (1.0 - ink_a) + ink_a);
    layer.a += shade * (1.0 - layer.a);
    result = layer + result * (1.0 - layer.a);
}
```

实现约束：

- 上述为合成关系，不要求逐字复制；必须满足不变量：
  1. 纯黑外观下 `backdrop_tex` 不在 Panel 分支被绑定采样；亚克力/液态玻璃下与 Compact 共用材质采样；
  2. 纯黑外观下 Panel 轮廓内 alpha 为 `b.opacity`（稳定后为 1）且底色满足 5.3 罩染公式；材质外观下遵循材质路径的透明度与合成规则；
  3. 纯黑外观下背景罩染权重 ≤ `0.30`；材质外观下插件主题背景完整叠在材质之上；
  4. 阴影 `shade` 只使用该 Blob 自己的 `key/contact` 参数，不合并锚点阴影；
  5. 内描边、内容纹理与背景都严格裁剪在 SDF 轮廓 `cover` 内；
  6. `prominent` 的强调色描边通过现有 `stroke` 输出机制生效，颜色与透明度规则不变。
- Solid 路径与 Compact 材质路径保持既有像素基线；删除展开专用材质因子与重复的玻璃参数/分支，面板材质外观复用 Compact 路径。
- 保留背景预乘合成修复、`style.w` 缩放修复和覆盖层采样修复。

### 6.3 桌面采样范围

- `material != Solid` 时，后台桌面采样线程服务所有可见材质表面（紧凑胶囊、锚点胶囊与展开卡）；裁剪区域包围这些表面的并集及外扩 `72` 物理像素，**包括 `Panel` 展开卡**。
- 仅存在展开卡材质时也须启动采样并覆盖卡片；纯黑材质或隐藏时停止采样并释放纹理。
- 渲染侧 `backdrop_view` 传给所有包含可见材质 Blob 的簇，Panel 与其他 Blob 共用绑定；不新增捕获方式。
- 截图/录屏 `WDA_EXCLUDEFROMCAPTURE` 临时切换与覆盖层暂停逻辑保持现状，不得回退。

---

## 7. 交互、命中与动效规格

### 7.1 命中与点击

1. **展开区**定义为：
   - 锚点胶囊命中区（原 Compact 命中规则，含其容差）；
   - 展开卡命中区（SDF 内，可见且不透明度 ≥ `0.65`）；
   - 两者之间的**连接走廊**：从锚点面向卡片的一边到卡片面向锚点的一边，宽度取 `min(anchor_axis_width, card_axis_width)`（横排取宽，竖排取高），覆盖中间的 8 DIP 间隙与阴影空白；
   - 以上整体外扩 `12 DIP` 作为悬停容错边界。
2. 指针在走廊/锚点/卡片之间移动时**不得**触发展开收起（即使跨越透明间隙）；仅当指针离开上述容错边界并持续 `450 ms` 时才收起。
3. 单击锚点：
   - 单击当前已展开单元或锚点本体（无其他命中）→ 收起；
   - 单击同胶囊其他单元 → 切换展开对象，卡片内容更新；
   - 锚点自身按钮/滚动等子命中优先，沿用现有逻辑。
4. 单击展开卡内容区：
   - 有命中操作（按钮、分页器、开关、滑块、正文滚动等）按原逻辑处理；
   - 点击卡片空白区不收起；外部点击行为沿用当前策略（岛外点击是否收起按现有 `CollapseTrigger`/策略保留）。
5. 卡片入场过程中不透明度 `< 0.65` 时，卡片内部不接受指针/键盘命中；稳定或达到阈值后接受。退场开始后立即撤销卡片命中。
6. 键盘焦点、Tab 顺序、Esc 收起、点击外按收起、全屏隐藏、`prominent` 抢占等行为保持现有语义；焦点环按锚点/卡片真实几何绘制，不绘制在两卡之间的连接轮廓上。

### 7.2 动效参数

所有弹簧使用现有二阶解析解弹簧实现（`visual-and-motion.md` §2.1/§2.2），不得引入逐帧欧拉或阻塞等待。

| 动作 | 锚点胶囊 | 展开卡 | 弹簧/时间 | 备注 |
| --- | --- | --- | --- | --- |
| 展开（Activity / Transient / Alert） | 位置/宽高不变（仅避让时位移） | 最终矩形不变形；`scale 0.94→1.00`，沿朝向锚点方向偏移 `8→0 DIP`，`opacity 0→1` | 几何/缩放 `spring.morph.expand`（`0.42 s / 0.78`）；透明度 `spring.content`（`0.28 s / 1.00`）；内容自身仍可由插件过渡驱动 | 卡片内容首帧按最终布局测量；不得因缩放重排文字 |
| 切换同锚点内容/档位 | 不变 | 卡片矩形用 `spring.morph.retarget`（`0.38 s / 0.82`）；内容按现有 `blur/fade` 过渡 | 保持阅读位置规则 | 不重新触发入场缩放/位移 |
| 收起 | 不变 | 先撤命中；`scale 1.00→0.96`，向锚点方向偏移 `0→6 DIP`，`opacity→0` | `spring.morph.collapse`（`0.34 s / 0.88`）；透明度可 `0.16 s / 1.00` 退出或沿用同参数；按现有 0.16 s 内容退场规则实现 | 退场结束后释放该卡内容与临时 GPU 资源 |
| 被新展开/`prominent` 抢占 | 不变 | 旧卡退场，新卡入场；无共享轮廓/液桥 | 同上 | banner 回队与计时语义不变 |
| 指针离开容错区 | 不变 | 保持展开，直到 `450 ms` 计时结束 | 沿用现有阅读保护 | 移出后指针回到锚点/卡片/走廊则取消计时 |
| 降低动态效果 | 不变 | 取消缩放与位移；卡片 `opacity 0↔1` 临界阻尼 | `0.10 s / 1.00`（或沿用宿主降低动态内容过渡参数） | 间隙仍为 8 DIP；不做形变过渡 |

动效不变量：

- 锚点在展开/收起中不做宽度/高度弹簧、不拉宽、不吸收；分段槽位不因展开而重新换算局部坐标。
- 卡片位置/尺寸在展开开始即锁定为最终目标（除切换档位）；入场只做整体透明度和缩放/位移，避免文字在形变中抖动。
- 降低动态效果不改变几何目标与 8 DIP 间隙。
- 收起/抢占/隐藏同帧取消尚未完成的卡片内容渲染与输入命中，防止陈旧输入落入已隐藏卡片。

### 7.3 与现有 Alert / Transient / Peek 规则的关系

| 对象 | 展开/呈现形态 | 本方案要求 |
| --- | --- | --- |
| Activity Expanded | 独立展开卡 | 全部改为分离展开；锚点不变 |
| `banner` / `prominent` Alert | 独立展开卡 | 几何与业务语义不变；材质统一改为实色面板表面，背景罩染规则统一；`prominent` 保留强调色描边；`stamp` 优先级不变 |
| `peek` Alert | 紧凑临时单元 | 保持原有滑入/替换/展开抑制逻辑，不改为浮卡 |
| Transient Compact | 原临时胶囊 | 外观/交互保持现有规则 |
| Transient Expanded | 独立展开卡 | 使用同一 `Panel` 表面与 8 DIP 间距；Compact 锚点保留；内容迁移关闭；其余行为（外部关闭、来源结束、抢占）不变 |
| 菜单 / 焦点环 / 探针 | 原有路径 | 不改结构；焦点环几何按新标签更新测试 |

> 说明：`banner`/`prominent` 在现有实现中已有 `floating` 路径；本方案主要将其表面从材质/玻璃调优统一为 `Panel` 实色规则，并确保它与 Activity/Transient 共用同一套几何、命中、阴影和背景罩染规范。

---

## 8. 代码改造清单（按文件）

> 以下路径均相对 `E:\nodelane-island`。实现前先确认当前分支/未提交 WIP 已备份；按项目约束「一个 worktree 只做一个任务」，建议从当前工作区建立独立任务分支并记录备份补丁。

### 8.1 核心几何与状态机

| 文件 | 当前问题/职责 | 目标改动 | 验收 |
| --- | --- | --- | --- |
| `crates/island-core/src/geometry.rs` | 已有 `floating_rect` / `floating_side_rect`（8 DIP）与统一卡片 `card_rect` / `card_side_rect`（0 DIP） | 将 `floating_*` 作为所有展开目标的唯一几何入口；确认下方/上方翻转、侧边方向、工作区 8 DIP 钳制与现有 `fit_rect` 行为；无调用后删除 `card_rect` / `card_side_rect` 及相关 helper，避免零净距路径残留 | 几何单测覆盖四边 Dock、Detached、窄工作区、0/负数空间、8 DIP 间隙、翻转 |
| `crates/island-core/src/stage/composition.rs` | `targets()` 区分 `unified` / `absorbed` / `floating`；Activity 目前走统一卡片拉宽与零净距；`attach_gap` 6/8；锚点吸收与分段重算 | 对 `Owner::Activity(_)`、非 `peek` 的 Alert、Transient Expanded 全部按分离展开生成 `Expanded` 目标：`floating=true`、`unified=false`、`absorbed=false`；锚点 `rect` 保持原紧凑布局尺寸与位置；删除 `unified_size`、`card_layout` 相关拉宽/分段平移、`attach_gap` 非 8 分支、锚点吸收路径。保留 Alert 的优先级/停留/抢占计算与 `side_readout`/侧边预览语义 | `Target` 断言：锚点矩形==未展开时；卡片=`floating_rect`/`floating_side_rect`；间隙=8；无 `absorbed`；`Owner` 优先级不变 |
| `crates/island-core/src/stage/segments.rs` | `omit_migrated()` 按迁移 Key 从锚点扣除节点 | 分离展开不再调用迁移扣除；锚点保留全部 Compact 节点。若跨 Blob 迁移无其他调用方，按项目约束清理迁移相关分支/测试夹具和文档残留；若保留底层能力，确保分离展开必经路径 `migration=None` 且有回归测试 | 展开状态下锚点完整布局保持不变（节点数/Key/宽度/位置不变） |
| `crates/island-core/src/stage/transient.rs` | Transient Expanded 目标当前 `floating: false`（部分路径） | 统一改为分离展开 `floating=true`；Compact/Peek 不动；确认 Transient 专属锚点/落地逻辑仍按现有行为运行 | Transient 展开/收起/外部关闭测试通过 |
| `crates/island-core/src/scene.rs` | `Frame::rebuild` 仅对 `b.floating` 跳过耦合；仍保留一体卡片 `k=28` 分支与 `absorbed`/吸附相关字段 | 所有 Expanded 均为 `floating=true`；删除 `k=28` 一体卡片分支及失效的 `absorbed` 路径/字段（若无其他调用方）；确保 Expanded 与 Anchor 无 `Coupling`，各自保留独立轮廓、阴影和层级；保留 `peek`、拖动、Detached 合体逻辑不变 | 场景单测：无 Coupling；卡片/锚点各自轮廓；z 序稳定；隐藏/退场正确剔除 |
| `crates/island-core/src/stage.rs` | `Target`/`SegmentPlan`/`Body.floating` 等 | 更新字段注释和语义；删除无用的 unified/absorbed 字段或标注其仅用于内部 Extend 等剩余路径；确保 UI 线程动画/命中只读快照 | 编译无 dead_code/clippy 告警 |
| `crates/island-core/src/content.rs` | 内容层、背景层 `Slot::Background`、迁移/内容过渡 | 保持 Expanded 内容布局与背景层输出；关闭仅在迁移时使用的跨 Blob 内容移动路径；确认背景层仍可作为独立层被渲染器读取（Panel 罩染输入）；内容进入/退场仍由现有 `spring.content` 控制 | 内容层测试：背景存在/缺失/滚动、分页、正文滚动正常 |

### 8.2 Windows 渲染与着色器

| 文件 | 当前问题/职责 | 目标改动 | 验收 |
| --- | --- | --- | --- |
| `crates/island-win/src/render/surface.rs` | `Blob` 常量结构、背景层计数、`style` 材质参数；上一轮有 `panel` 几何因子依赖 | 新增 `SurfaceRole`/`role` 字段（若选择其他编码须集中封装）；`Constants::from_cluster` 根据 `b.id` 与 `b.floating` 判定 Panel；同步 `size_of` 断言；删除展开态材质专用参数（若不再需要） | 结构布局测试/编译期断言通过；Panel role 只在 Expanded+floating 上置位 |
| `crates/island-win/src/render/blob.hlsl` | 逐组 SDF、材质采样、预乘背景、展开玻璃 `panel` 因子 | 实现 `Panel` 分支：不采样 backdrop、不折射/模糊；panel base `#06080D`、背景罩染 `WASH_MAX=0.30`、内描边、独立阴影、内容合成；保留 Compact 的 Solid/Acrylic/Glass 原有公式与像素基线；删除展开态 `panel` 材质因子/强遮罩/折射收边分支 | 像素回归：Panel 对多材质一致、alpha/背景公式、白字对比度、无背景采样；Compact 原有材质像素测试不变 |
| `crates/island-win/src/render.rs` | 计算 `backdrop_active`、裁剪桌面捕获区域、绑定 backdrop 纹理 | 捕获区域仅按需要材质的 Compact/非 Panel Blob 计算；Panel 不触发捕获，不接收/不依赖 backdrop view；保持截图排除与覆盖层暂停逻辑 | 场景测试：仅 Panel 时无采样；Compact+Panel 时捕获区域不含卡片包围盒；材质切换正确释放/复用纹理 |
| `crates/island-win/src/render/backdrop.rs` | 桌面采样线程、区域裁剪、覆盖层暂停 | 延续现有实现；如捕获范围改由调用方提供，补充最小/空区域保护与测试；不引入新捕获方式（不引入 DDA） | 空区域/极小区域不采样、不阻塞；现有截图覆盖层测试通过 |
| `crates/island-win/src/region.rs` / `crates/island-core` 输入区域 | 输入窗口/命中使用轮廓与容差 | 确保输入区域覆盖锚点、卡片以及两者之间连接走廊（命中判定用逻辑区，不要求窗口填充间隙）；透明间隙不拦截桌面点击（除了命中容错区按现有输入策略）；焦点环/菜单不误扩到卡片 | 命中测试：走廊移动不收起；间隙外点击穿透/收起符合规范；四边 Dock 几何一致 |
| `crates/island-win/src/smoke.rs` | 冒烟场景断言统一卡片零净距/`k>=27.5`/接缝 alpha | 更新为分离展开断言：间隙 8 DIP、间隙无实体填充、无 Coupling、锚点宽度不变、卡片独立阴影/alpha、材质切换卡片像素一致；更新 `check_ink` 允许内容不再迁移（锚点与卡片各自出现相同 Key 内容） | 冒烟测试全套通过 |

### 8.3 测试与夹具改造

现有测试大量断言了统一卡片/A+B/展开玻璃行为，必须逐项改为新契约，而不是删除覆盖：

- `crates/island-core/tests/stage_input*.rs`、`tests/stage_input/edges.rs`、`reduced_motion.rs`、`regressions.rs`、`toggle.rs`、`transitions.rs`、`tests/density.rs`：
  - "attached expansion" 相关 fixture 改为分离展开；
  - 删除零净距、`k=28`、锚点拉宽/吸收、迁移元素隐藏、展开体与锚点同轮廓等断言；
  - 新增：锚点矩形不变、间隙 8、无耦合、翻转/避让、命中走廊、收起延迟、Alert 抢占/队列、Transient 展开、reduced motion 下间隙仍 8 且无缩放位移。
- `crates/island-win/src/app/tests.rs`、`app/tests/collapse.rs`：
  - 点击/离开/阅读保护/自动隐藏/全屏/最大化/焦点/菜单/键盘导航测试按新几何调整；
  - 注意当前环境已知的窗口最大化夹具失败与本次无关，不要在无把握时改业务条件掩盖环境差异。
- `crates/island-win/src/render/tests`、`render/tests/preview.rs`、`render/tests/regressions.rs`、`navigation/*`：
  - 更新统一卡片零间隙/阴影/描边像素断言；
  - 新增 Panel 材质/背景罩染/独立阴影/角色判定测试（见第 9 节）。
- `crates/island-core` 布局测试：确认 Expanded Views 布局尺寸与 Slot 不变；迁移相关测试如无其他用途随实现删除。

---

## 9. 验收与测试矩阵

### 9.1 新增必须覆盖的自动化测试

1. **几何与状态机**
   - Activity 展开：锚点 rect 等于展开前紧凑 rect；卡片 rect 等于 `floating_rect`/`floating_side_rect`；净距精确 `8.0 DIP`；`Frame::clusters` 中无锚点-卡片 Coupling。
   - 四边 Dock（Top/Bottom/Left/Right）、任务栏 Dock、Detached 锚点：卡片方向、主轴对齐、工作区 8 DIP 钳制、上下翻转、窄屏宽度收缩。
   - 单单元 Dock、多单元 Dock：展开前后锚点宽度/分段坐标不变；不吸收、不隐藏；点击其他单元切换卡片。
   - Transient Expanded、banner、prominent：均走分离展开；banner 回队/计时、prominent 抢占/强调色描边不变；peek 仍无缝滑入。
   - 降低动态效果：卡片最终几何与全动效相同（间隙 8）；无缩放/位移弹簧；内容仅透明度过渡。

2. **命中与交互**
   - 指针从锚点移动到卡片，经过 8 DIP 间隙及外扩 12 DIP 容错区：不收起；离开容错区 450 ms 后收起。
   - 点击卡片空白不收起；点击锚点当前单元收起；点击同胶囊其他单元切换；Esc/外部点击/全屏隐藏行为符合现有规则。
   - 卡片入场不透明度 `< 0.65` 时点击卡片位置不命中卡片操作；退场后无陈旧点击。
   - 锚点/卡片/走廊之外的透明区域不拦截桌面输入（按现有输入区域规则验证）。

3. **渲染像素**
   - 纯黑外观下 Panel 表面 alpha 稳定后不透明；背景罩染满足 5.3 公式，纯白 `expanded.background` 最亮约 `#505257`；不读取 `backdrop_tex`，注入黑白分屏桌面像素不变。
   - 亚克力/液态玻璃外观下 Panel 跟随全局材质：无桌面纹理时保持半透明回退且玻璃与亚克力像素不同；注入黑白分屏桌面时卡片内部随桌面明暗变化且材质采样覆盖；带不透明插件背景（如天气天空主题）时背景完整显示、不被 30% 罩染压暗。
   - 捕获范围测试：纯黑材质不采样；仅 Panel 的亚克力/液态玻璃场景启动采样且包围卡片外扩 72px；Compact+Panel 捕获并集包含两者。
   - 锚点 Compact 材质测试保持通过（Solid 基线、Acrylic/Glass 透射与色彩关系）。
   - 阴影与描边：Panel 独立双层阴影与锚点 Compact 阴影分开计算；间隙内无实体填充；`prominent` 强调色内描边 1px。
   - 背景层裁剪：`Slot::Background` 不溢出 Panel 轮廓到锚点/间隙；滚动背景在卡片内正常循环、降低动态静止。

4. **性能与帧循环**
   - 静止时展开卡 + 锚点零提交/零唤醒（沿用 `idle`/冒烟断言）。
   - 纯黑材质时桌面采样线程不启动；亚克力/液态玻璃下仅 Panel 或 Compact+Panel 均启动采样，捕获矩形覆盖所有可见材质表面并外扩 72px（测试裁剪 rect）。
   - UI 线程不因卡片入场/切换增加堆分配或日志格式化（沿用现有基准/约束）。

### 9.2 视觉验收矩阵与截图要求

至少生成并人工核对以下组合的前后截图（目标为 `target/` 下测试产物或 PR 附图，不提交二进制到源码目录，除非项目惯例要求）：

| 维度 | 覆盖 |
| --- | --- |
| 桌面背景 | 纯黑、纯白、高对比文字/亮色网页、照片/复杂彩色桌面、半白半黑分割 |
| 材质 | Solid / Acrylic / Liquid Glass（验证锚点材质变化、Panel 不变） |
| 尺寸与结构 | Activity S/M/L/XL、Weather/额度/统计面板、Transient Expanded、banner、prominent、强提醒 XL |
| 停靠位置 | Top / Bottom / Left / Right、任务栏、Detached、多单元胶囊、单单元 Dock |
| 动态效果 | 全动效 / 降低动态效果；展开、切换、收起中间帧；抢占/排队 |
| DPI | 100% / 150% / 200%（至少 100/200 检查像素对齐与间隙清晰） |
| 插件 | 使用未修改的天气、额度、统计、媒体插件验证实际内容；确认插件仓库 `git status` 干净 |

验收通过标准：

- 展开卡背景无桌面亮带、无模糊断层、无横向条带；任何亮/复杂桌面下正文清晰。
- 锚点与卡片轮廓分离清楚，间隙干净，无液桥/拉宽/合并残留。
- 阴影独立、无穿透、无错位；强调色描边只出现在主提醒卡。
- 锚点 Compact 原有材质/玻璃仍正常；切换到不同全局材质时展开卡主体不变。

### 9.3 必须运行的命令

在宿主仓库根目录按 `AGENTS.md` / `README.md` 要求执行并报告结果：

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

以及既有的宿主视觉/联测入口（按当前仓库说明与 CI 配置为准）；插件仓库只读检查：

```powershell
git -C E:\island-plugins status --short
git -C E:\island-plugins rev-parse HEAD   # 应为 0888320 或任务开始时确认的上游基线
```

---

## 10. 文档、ADR 与插件契约同步

实现代码的同时必须完成以下文档变更；过期条目必须删除/改写，不能并存矛盾规则：

1. **新增 ADR**：`docs/adr/0017-detached-solid-expanded-panels.md`
   - 记录决策：展开内容统一为「常驻锚点胶囊 + 独立展开卡」，无液桥/无锚点吸收/无跨 Blob 迁移；纯黑外观下 Panel 为实色面板且不采样桌面、背景 30% 罩染；亚克力/液态玻璃下跟随全局材质与桌面采样，插件主题背景完整显示。
   - 列出被取代的决策点（原 `0008` 中附着液桥展开、锚点吸收、元素跨 Blob 迁移与统一卡片相关条款）。
2. **修订 `docs/adr/0008-display-model-channels-attached-expansion.md`**：
   - 保留 Channel、打扰等级、Alert 仲裁、Alert 锚点与排队语义；
   - 把“附着展开与液态迁移”改为/链接到分离展开决策；删除与零净距、`k=28`、锚点拉宽/吸收、迁移一致的旧描述；明确 Alert/Activity/Transient 共用分离展开。
3. **修订 `docs/adr/0010-seamless-multi-segment-fusion.md`**（如涉及展开耦合）：保留多单元胶囊无缝融合与拖动撕裂；明确展开体不再与锚点耦合。
4. **修订 `docs/design/visual-and-motion.md`**：
   - §1.6 材质：删除将展开面板作为玻璃/亚克力面板的所有数值与“展开态深底/边缘光带”条目；明确材质仅作用于 Compact/锚点/小面积表面；新增 Panel 实色表面与 30% 背景罩染公式/数值、Panel 阴影/描边；
   - §2.7：改为分离展开几何、8 DIP 间隙、无耦合、无极迁移、锚点常量、切换/收起规则；
   - §2.8：Alert 的浮卡视觉统一为 Panel 表面；保留 `prominent` 强调色描边与停留/抢占；
   - §4.1：阴影表保留 Expanded 阴影并明确 Panel 独立阴影；§5.1：降低动态下的间隙改为 8 DIP、无缩放位移；§2.4 状态转场表同步替换统一卡片/液桥表述。
5. **修订 `docs/design/plugin-presentation.md`** 与插件 API 文档（宿主仓 `docs/plugin-api/views/` 中关于 `expanded.background` 的说明）：
   - 明确 `expanded.background` 是低对比度装饰罩染（最多 30%），不承载正文/操作，不决定卡片透明度；正文/操作必须放在 Slot 中（同步 `docs/plugin-api/views/canvas.md#全幅背景`、`docs/plugin-api/views/index.md`）；
   - 明确展开卡底色由宿主拥有，插件不得依赖卡片透明/玻璃效果；
   - 首阶段不要求插件改代码，但后续插件改版应避免内层嵌套厚卡片（仅作指导，不改变现有契约）。
6. **更新 `GLOSSARY.md`**：
   - 新增/修订「锚点胶囊」「展开卡」「分离展开」「面板表面」「背景罩染」「间隙」；
   - 修订「液桥」「簇」中“锚点与展开体之间为常驻液桥”的条目；保留多单元胶囊融合、拖动撕裂、Alert/peek 的液桥语义。
7. **检查旧文档残留**：搜索 `k = 28`、`零净距`、`吸收`、`迁移`、`一体卡片`、`展开体与锚点`、`悬挂` 等关键词，确保 `docs/`、`README.md`、截图说明与测试注释均更新，不留下与新方案冲突的规范。

---

## 11. 分阶段实施顺序与每步完成定义

> 每个阶段结束都要能编译、通过本阶段新增测试；不要在未更新测试的情况下进入下一阶段。

### Phase 0：基线与备份

- 记录宿主工作区状态；备份当前未提交 WIP 补丁到 `target/`（不入库）。
- 确认 `E:\island-plugins` 干净上游，不再修改。
- 建立任务分支/worktree（遵守“一 worktree 一任务”）。
- 输出本阶段改动清单与保留/丢弃决策。

**完成定义**：后续修改不丢失任何用户未提交改动；插件仓库状态为空。

### Phase 1：核心几何与分离展开

- 修改 `geometry.rs`、`stage/composition.rs`、`segments.rs`、`stage/transient.rs`、`scene.rs`、`stage.rs`。
- 完成锚点不变量、8 DIP 间隙、无耦合、无迁移扣除。
- 更新核心测试并新增几何/状态机测试。

**完成定义**：`cargo test -p island-core --locked` 通过；所有 Expanded 均为分离展开；无 `k=28`、锚点拉宽/吸收/迁移隐藏残留。

### Phase 2：渲染表面与背景罩染

- 修改 `surface.rs`、`blob.hlsl`、`render.rs`（必要时 `backdrop.rs`）。
- 实现 `SurfaceRole::Panel` 的纯黑实色面板合成、背景罩染 `0.30`、独立阴影/描边；亚克力/液态玻璃下复用 Compact 材质路径并参与桌面采样。
- 清理展开专用材质因子与重复玻璃分支；保留 Compact 材质与桌面采样修复。
- 更新 render 回归测试并新增 Panel 跟随材质、插件主题背景与捕获范围测试。

**完成定义**：`cargo test -p island-win --lib render::tests --locked` 通过；纯黑 Panel 不采样且保持实色；亚克力/液态玻璃 Panel 跟随材质与桌面采样，插件主题背景完整显示。

### Phase 3：交互、命中与动效

- 更新输入区域/命中走廊/透明度阈值/收起保护/切换与抢占。
- 更新锚点切换、卡片切换、Transient/Alert 联测、键盘焦点与降低动态。
- 更新 `island-win` app 测试与 `smoke.rs` 断言。

**完成定义**：交互/动效测试通过；指针跨间隙不收起；静止零帧零唤醒；降低动态符合 7.2。

### Phase 4：视觉验收与文档同步

- 生成 9.2 截图矩阵并人工核对。
- 完成第 10 节 ADR/规范/术语/插件文档更新。
- 运行第 9.3 命令，整理检查结果与独立 QA 复核清单。

**完成定义**：所有验收项通过；文档不再互相冲突；QA 复核通过后可提交。

---

## 12. 风险、决策锁定与边界说明

1. **锚点内容不迁移（已锁定）**：Compact 与 Expanded 同时显示同一活动的紧凑摘要与完整卡片。这是参考图“常驻状态 + 独立内容卡”的核心；实现时不要试图把 Compact 元素迁走或吸收锚点。若产品后续要求元素唯一，仅可调整锚点内部呈现，不得恢复跨 Blob 液态迁移/锚点吸收。
2. **插件背景的视觉强度**：纯黑外观下 `WASH_MAX = 0.30` 是固定常量；亚克力/液态玻璃外观下插件 `expanded.background` 作为主题层完整叠在材质表面之上，不新增用户设置。
3. **插件内层卡片不清理**：插件仓库已还原且禁止改动；额度等插件内部原有的卡片会作为卡片内容继续显示。宿主保证外层面板表面、对比度与材质规则；去嵌套是后续插件任务。
4. **卡片跟随材质但不做专属玻璃分支**：纯黑外观下 Panel 不绑定桌面采样；亚克力/液态玻璃下与 Compact 共用同一材质采样与折射路径。若未来增加展开专属材质效果，必须先更新本规格与 ADR。
5. **当前环境依赖**：不依赖 DXGI Desktop Duplication；材质采样使用现有 GDI/破坏性修复路径。纯黑外观下所有降级（无桌面纹理、远程桌面、安全桌面）Panel 像素不变；材质外观下采样失败使用半透明回退外观。
6. **高 DPI/分数缩放**：卡片的 8 DIP 间隙、1 物理像素描边、SDF 抗锯齿沿用 `surface.rs` 物理像素换算；测试至少覆盖 100%/200%，避免 DIP 与 px 混算。
7. **现有失败测试**：当前分支可能已有与窗口最大化夹具、沙箱权限或已知偶发相关的失败；实现者需区分环境问题与本任务回归，不得把无关失败当通过或改动业务逻辑掩盖。

---

## 13. 交付物清单（Definition of Done）

- [x] `SurfaceRole::Panel` 落地：纯黑外观为实色面板且不采样桌面；亚克力/液态玻璃下跟随全局材质并参与桌面采样。
- [x] 纯黑外观下背景罩染 `WASH_MAX = 0.30` 生效；材质外观下插件主题背景完整叠在材质之上且不溢出轮廓。
- [ ] 所有 Expanded（Activity、Transient、banner/prominent）均为锚点常驻 + 8 DIP 独立卡片；无 `unified`、无 `k=28`、无锚点拉宽/吸收、无跨 Blob 迁移扣除。
- [ ] `peek`、紧凑胶囊拖拽/融合/撕裂、Alert 排队/计时/抢占、焦点/键盘/外部点击行为保持不变。
- [ ] 命中走廊覆盖 8 DIP 间隙与 12 DIP 容差；透明度阈值 0.65 生效；收起延迟 450 ms。
- [ ] 降低动态效果无缩放/位移，间隙仍 8 DIP；静止零帧零唤醒；无新增依赖/线程/逐帧分配。
- [ ] `E:\island-plugins` 保持干净 `0888320`，无插件改动、包、截图清单变更。
- [ ] `docs/adr/0017-detached-solid-expanded-panels.md` 新增，`0008` / `0010`、`visual-and-motion.md`、`plugin-presentation.md`、`plugin-api` 背景说明、`GLOSSARY.md` 全部同步，无旧规则残留。
- [ ] 自动化测试（核心/渲染/交互/性能）与 9.2 视觉矩阵全部通过，并附上修改前后截图与检查报告，由独立 QA 复核。
