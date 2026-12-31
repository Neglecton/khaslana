# Code Wiki 视觉与交互设计规范（组合方案）

本文档沉淀 Klado Code Wiki 的视觉语言与交互标准，融合 [VoltAgent/awesome-design-md](https://github.com/VoltAgent/awesome-design-md) 中三份高契合度设计系统的文档与工作台精华，并完整映射到 Klado 现有双主题与 9 色动态强调色体系（`src/ui/theme.rs`）：

| 参考来源 | 引入维度 | 舍弃项（不照搬） |
| --- | --- | --- |
| **Nuxt** (`design-md/nuxt/DESIGN.md`) | 三栏文档骨架、暗/亮层级、6/8/10/12px 紧凑圆角、10% 柔底 + 细框标签、左轨激活 TOC、文末 `Previous / Next` 翻页卡、`kbd` 快捷键帽 | 固定绿色品牌色、营销 Hero 发光带 |
| **Mintlify** (`design-md/mintlify/DESIGN.md`) | 开发者长文阅读密度、标题与行高节奏、结构化属性行（`property-row` + 类型徽章 + 行号右对齐）、轻量化代码块与内联代码 | 全圆角药丸主按钮、纯亮色无暗黑适配 |
| **Cursor** (`design-md/cursor/DESIGN.md`) | AI Agent 阶段时间线柔和色板（`Thinking` / `Read` / `Grep` / `Edit`）、零阴影 1px 细线面板 | 暖米黄独立画布、橙色固定主按钮 |

---

## 1. 主题与色彩映射原则

严禁在 Wiki 业务视图中新增零散十六进制颜色，所有视觉色均通过 `src/ui/theme.rs` 的 `rgb()` / `rgba()` 语义 token 消费：

| 语义角色 | 映射 Token | 说明 |
| --- | --- | --- |
| 工作台环境底 / 面板表面 | `WB_ENV` / `WB_PANEL` / `WB_SECTION_HEADER` | 与主壳层完全一致，浅/深双主题自动适配 |
| 细分隔线与弱边框 | `BORDER_MUTED` / `BORDER_STRONG` | 优先用 1px 细线和留白分隔内容，避免层层套卡片或逐行加阴影 |
| 主强调与选中状态 | `PRIMARY` / `PRIMARY_SUBTLE` / `PRIMARY_BUTTON_BG` | 跟随 9 套动态主题色，每屏只留 1 个高权重主动作按钮 |
| 快捷键键帽 (`kbd`) | `WIKI_KBD_BG` / `WIKI_KBD_BORDER` | 浅沉底色 + 细框等宽字，用于标注 `Ctrl+P`、`Ctrl+F` 等快捷键 |
| 右栏 TOC 导轨 | `WIKI_TOC_RAIL`（默认） / `PRIMARY`（激活） | 2px 左侧垂直导轨，减少按钮边框噪声 |
| AI 阶段胶囊（Cursor 语义色） | `WIKI_STAGE_THINKING_*`（暖桃）、`WIKI_STAGE_READ_*`（柔蓝）、`WIKI_STAGE_GREP_*`（薄荷绿）、`WIKI_STAGE_EDIT_*`（薰衣草紫） | 仅用于 AI 规划/生成进度面板及查证轨迹，不替代系统主操作色 |

---

## 2. 排版尺度与阅读节奏（`comfortable_reading`）

仅作用于 Code Wiki 的舒适阅读路径（`src/markdown_view.rs` 中 `comfortable_reading == true`），不影响 AI 评审与发版说明：

| 元素 | 字号 / 行高 | 间距与结构特征 |
| --- | --- | --- |
| 页面标题（模块 / 符号 / 文件） | `22px` / `30px`（模块）；`20px` / `28px`（符号）；`18px` / `26px`（文件） | 取消沉重底色框 Hero，顶部配轻量面包屑，底缘用 1px `BORDER_MUTED` 过渡至正文 |
| Markdown `H1` | `20px` Bold | 段前 `14px` |
| Markdown `H2` | `16.5px` Bold | 段前 `18px` + 顶部 `1px BORDER_MUTED` 细横线 + `12px` 顶内边距，形成清晰的章节换气点 |
| Markdown `H3` | `14.5px` Semibold | 段前 `12px` |
| Markdown 正文与列表 | `14px` / `23px` | 行间 `4px`，块间 `16px`，常规最大行宽 `760px`（聚焦阅读模式 `1080px`） |
| Callout 引用块 | `13.5px` / `22px` | `WB_SECTION_HEADER` 柔底 + 1px `BORDER_MUTED` 细框 + 左缘 3px `PRIMARY` 强调边 + `RADIUS_MD` |
| 代码块与行内代码 | `12.5px` / `19px`（`Consolas`） | 顶部语言条（语言小写标识 + 复制按钮），1px `BORDER_MUTED` 细框，无阴影 |

---

## 3. 三栏工作台与交互约束

### 3.1 顶部工具栏（单主 CTA + 溢出收纳）

- **左区**：`Code Wiki` 图标与标题 + 紧凑 `@oid` 分支芯片 + 全维搜索输入框（附带 `Ctrl+P` / `Ctrl+F` 键帽提示）。
- **右区**：严格控制视觉权重——
  1. 最多 **1 个** `Primary` 主动作按钮（活跃任务时为「取消」，空闲时按优先级显示「更新过期页 (N)」或「生成全部 (N)」）；
  2. 「页内查找」图标按钮（`Ctrl+F`）；
  3. 「更多操作」下拉菜单（整合低频动作：重新规划大纲、导出 Markdown、清除 Wiki 数据），确保中英文与窄窗下均不发生横向挤压溢出。

### 3.2 左栏（双视角虚拟树）

- 维持「知识目录 / 工程目录」分段切换与独立筛选/折叠/键盘焦点；行高 `30px`，采用 `list_row_surface` 轻柔选中态与左侧状态标识，不增加每行边框或阴影。

### 3.3 中栏（连续阅读流）

- **模块页**：
  - 顶部轻量面包屑（支持回溯父级/后退）+ 操作组（主动作、复制 Markdown、重写/拆分、最大化阅读）；
  - 紧凑的模块上下游依赖条（仅在存在真实图谱边时显示）；
  - 虚拟化 Markdown 正文（保持 `reader.rs` 行级虚拟化与 `Ctrl+F` 精确定位）；
  - 页尾「本页源码证据」改为 **Mintlify `property-row` 紧凑行**（标签 + 等宽路径行号 + 右侧小按钮），大幅降低垂直占用同时保留大列表虚拟化；
  - 文末新增 **Nuxt `card-pager` 上一页 / 下一页卡片**，按知识目录前序提供线性连续阅读跳转。
- **Symbol Wiki Lens**：
  - 顶部面包屑 + 开放源码 / AI 深度解读 / 最大化；
  - 轻量化签名头（类型微章 + 等宽大标题 + 限定名 + 细框签名代码块）；
  - 成员方法表改用 **Mintlify `property-row`**（等宽签名 + 类型微章 + 右对齐行号，1px 行间分隔）；
  - 1 跳调用拓扑保留三列交互式下钻（`Callers → Current → Callees`），去粗硬边框，强化方向箭头与层次对比；
  - AI 深度解读卡改用左缘强调条 + 柔和细框，避免四边高饱和描边压迫阅读。
- **文件概览（Project File Overview）**：
  - 补齐结构化页头（等宽文件路径 + 语言 / 提交 / 符号数 / 依赖数元数据胶囊）；
  - 关联知识目录、文件内符号（`property-row`）、直接依赖与被引用统一卡片内细线分组。

### 3.4 右栏（单面板双分区 TOC 导轨 + 核心符号）

- 合并原拆分的两个独立 `floating_panel` 为 **1 个 `floating_panel()`** 内的上下分区（1px 细线分隔）。
- **本页目录（On This Page）**：移除 12 项硬截断并接入纵向滚动；取消沉重按钮边框，改用 **2px 左侧竖轨**，当前定位章节左轨高亮 `PRIMARY`、文字加粗，按 H1/H2/H3 清晰缩进。
- **本页核心符号（Key Symbols）**：紧凑等宽符号行，带微型圆点标识，悬停轻柔提亮，点击直达 Symbol Wiki Lens。

---

## 4. AI 规划与生成过程反馈（Cursor 阶段胶囊）

- 活跃任务进度卡片（`ActiveWikiJob::progress_panel`）按活动阶段渲染语义胶囊：
  - `Queued`：中性浅灰
  - `Working` / `Waiting` / 读文件查询：柔蓝（`WIKI_STAGE_READ_*`）
  - `Thinking`：暖桃（`WIKI_STAGE_THINKING_*`）
  - `Receiving` / 检索命中：薄荷绿（`WIKI_STAGE_GREP_*`）
  - `Apply` / 组织阶段：薰衣草紫（`WIKI_STAGE_EDIT_*`）
- 查证轨迹按工具动词标记紧凑微型动作标签（`read` / `grep` / `sym` / `tree`），提供一键展开/收起开关，避免后台执行期间过度挤压下方文档视口。

---

## 5. 防回归红线（Do's & Don'ts）

- **全量双语 i18n**：所有新增按钮、菜单、tooltip、可访问标签、翻页标题、徽章均进入对应 `ui_resources/wiki_*_messages.rs` 并加入 `ALL_MESSAGES` 校验。
- **不破坏共享视图与虚拟化**：Markdown 排版升级严格限定 `comfortable == true`；`reader.rs` 保留 `index == 0` 页头与 `1..=rows.len()` 索引偏移不变，确保超长文档虚拟化与 `jump_to_heading` / `Ctrl+F` 定位精确。
- **无硬编码颜色与溢出**：所有新色对均经 `theme_tokens!` 定义浅/深值；中英文长文案在窄窗（`< 900px` / `< 1180px`）下保持控件可达且不挤压正文。
