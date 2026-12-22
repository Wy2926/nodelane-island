# 分离展开与实色面板表面

## 背景

旧方案将 Activity / Transient 的展开体与锚点胶囊融为一体：锚点拉宽、零净距、`k = 28 DIP` 液桥耦合，并从锚点向展开体做跨 Blob 内容迁移。提醒浮卡虽然早已独立，但几何与层次仍与展开面板分裂。另有旧材质路径在展开卡上叠加专属的材质因子与收边参数，与紧凑胶囊的呈现不一致。

> 2026-12-22 修订：纯黑外观下展开卡保持不透明深色面板；用户切换为亚克力或液态玻璃时，展开卡跟随同一全局材质并参与桌面采样，使弹出的卡片与紧凑胶囊一致响应外观材质，同时让天气等插件的 `expanded.background` 主题背景完整显示。

## 决策

1. **所有展开内容统一为分离展开**：Activity Expanded、Transient Expanded、`banner` / `prominent` Alert 都采用「常驻锚点胶囊 + 独立展开卡」。
   - 锚点胶囊保持未展开时的紧凑尺寸、位置、分段布局与全部内容；不拉宽、不吸收、不隐藏，单单元 Dock 也保留。
   - 展开卡是独立 `BlobId::Expanded`，`floating = true`；沿锚点主轴中心对齐、向工作区内侧展开，固定净距 `GAP = 8 DIP`，四边 Dock、任务栏、Detached 与 Transient 一致。上下空间不足时按现有浮动规则翻转或在 Detached 锚点避让下移；宽屏不足时按 `min(尺寸宽, monitor_width_dip - 32)` 收窄。
   - 锚点与展开卡不建立 `Coupling`，没有常驻液桥；各自使用独立轮廓、阴影、命中区与 Z 序。`peek` 临时单元、更多行、拖动撕裂与飞行合体仍沿用原有液桥规则。
   - 展开与收起只改变展开卡自身：入场 `scale 0.94→1`、朝锚点位移 `8→0 DIP`、`opacity 0→1`（`spring.morph.expand` + `spring.content`）；退场先撤销命中，再 `scale→0.96`、位移 `0→6 DIP`、`opacity→0`（`spring.morph.collapse`）。目标矩形在展开开始时固定，收起途中重新展开从当前弹簧状态续接。降低动态效果时几何不变、无缩放位移，只做 `0.10 s` 临界透明度过渡。
2. **展开卡使用宿主统一的面板表面（Panel Surface），并跟随外观材质**：
   - 新增 `SurfaceRole::Panel`，仅用于 `BlobId::Expanded(_)` 且 `floating == true` 的展开卡。
   - 纯黑外观（`material = solid`）：Panel 底色为不透明 `#06080D`；不读取 `backdrop_tex`，不执行模糊、折射、色散、桌面亮度抑制或玻璃高光。
   - 亚克力 / 液态玻璃外观（`material = acrylic | glass`）：Panel 与 Compact/锚点共用同一材质着色路径与桌面采样，不再使用实色面板分支；仅存在展开卡时也会启动采样。
   - 纯黑外观下插件 `expanded.background` 作为低对比度背景罩染：`WASH_MAX = 0.30`，`wash_a = clamp(bg_a * 0.30, 0, 0.30)`，`wash_rgb = bg_premul * 0.30`，`panel_rgb = base_rgb * (1 - wash_a) + wash_rgb`，结果 `alpha = 1`（乘以入场/退场 `b.opacity`）。纯白背景最亮约为 `#505257`。亚克力/液态玻璃下 `expanded.background` 作为插件主题层直接叠在材质表面之上、正文之下（不再受 `30%` 上限压暗），严格裁剪在卡片内轮廓。
   - 内切 `1` 物理像素描边（顶部 `#FFFFFF24` → 底部 `#FFFFFF0C`；`prominent` 使用强调色 `60% → 30%`）与 Expanded 双层解析阴影沿用既有表；阴影仅由卡片自身计算，不与锚点合并。
   - 桌面捕获裁剪区域包围所有可见材质表面（紧凑胶囊、锚点胶囊与展开卡）的并集并外扩 `72` 物理像素；纯黑材质不启动采样，切换纯黑或隐藏时停止采样并释放纹理。
3. **关闭跨 Blob 内容迁移**：锚点与展开卡各自持有独立内容树，同一 Key 可同时在两处渲染；不扣除锚点节点、不移动墨迹。Key 仍用于同一呈现内部的内容过渡、控件身份、滚动阅读位置和动作路由。
4. **命中与保护**：
   - 展开卡仅在可见（`Presence::Live`）且不透明度 `≥ 0.65` 时接受指针与键盘命中；入场低于阈值不命中，退场/抢占/隐藏同帧撤销命中与内容。
   - 锚点始终可交互。离开保护区为锚点矩形、卡片矩形与两者间连接走廊（相对边与重叠轴宽，退化时保留中心最小宽）的并集外扩 `12 DIP`；离开后按 `450 ms` 延迟收起。
   - 切换同锚点内容/档位时卡片矩形用 `spring.morph.retarget`，不重放入场缩放与位移；焦点环按锚点/卡片各自真实几何绘制。

## 被取代的决策点

本 ADR 取代 [ADR-0008](0008-display-model-channels-attached-expansion.md) 中以下旧条款，并修订 [ADR-0010](0010-seamless-multi-segment-fusion.md) 中把展开体与锚点耦合的描述：

- 锚点与展开体零净距、`k = 28 DIP` 一体卡片轮廓与共用描边/阴影；
- 锚点拉宽/拉高、分段重算与单单元锚点吸收；
- 锚点与展开卡之间的常驻液桥与跨 Blob 内容迁移；
- 展开面板专属的材质因子、展开专用高光/颗粒/折射收边与“Panel 永远忽略全局材质”的旧条款；
- 降低动态效果下锚点与卡片 `6 DIP` 净距及锚点收窄。

保留不变：Channel 与打扰等级、Alert 排队/抢占/TTL/回执、`peek` 临时单元、紧凑胶囊拖拽/融合/撕裂、Placement 持久化、菜单/焦点/快捷键语义、插件 API 与插件包基线。

## 后果

- `island-core` 删除 `card_rect` / `card_side_rect` 与 `unified` / `absorbed` / `k=28` 路径；`floating_rect` / `floating_side_rect` 成为所有展开卡唯一几何入口，且 `expanded_limits` 按主轴 `8 + 34 + 8 + 8 = 58 DIP` 预留。
- 常规 Expanded-XL 从停靠边缘向内最多占用 `8 + 34 + 8 + 260 = 310 DIP`；常规卡片宽度仍为 `380 DIP`、`XL` 为 `480 DIP`。
- `island-win` 的 `Blob` / `Constants` 着色器布局增加 `role` 与对齐填充；HLSL 仅在纯黑外观下对 Panel 短路材质采样，亚克力/液态玻璃与 Compact 共用材质分支。背景捕获裁剪与 `backdrop_active` 覆盖包括 Panel 在内的所有可见材质表面。
- 插件无需改动；`expanded.background` 在纯黑外观下是最大 `30%` 的装饰罩染，在亚克力/液态玻璃下是材质表面之上的插件主题层；仍应保持低对比度，正文与操作必须留在 Slot 内。
- 文档与测试以[分离展开规格](../design/detached-expanded-cards.md)为准，旧统一卡片/玻璃展开断言全部更新。
