# Code Wiki 设计文档（MVP 定稿 · v2 探索式工作台）

本文档定义 Klado「AI + 代码索引自动生成 Code Wiki」功能的正式设计与 MVP 实施规格。方案基于当前仓库已有基础设施——代码索引引擎（`src/code_index/`）、Agentic AI 架构（`src/ai/`）、多池任务调度（`src/tasks.rs`）、Markdown 视图（`src/markdown_view.rs`）、全局搜索面板（`src/code_palette_view.rs`）与只读分支浏览（`src/browse_view.rs`）进行增量演进。

---

## 1. 目标、已确认决策与非目标

### 1.1 核心目标

传统技术文档在代码演进中极易腐烂，而纯目录树式的 Code Wiki 又存在两大致命体验障碍：一是视觉单调、堆字阅读负担重；二是强迫开发者“自顶向下”从大纲猜目录，**当开发者只想立刻查看某一个具体类或方法的文档、调用链和设计约束时，目录里没有对应页面便无从下手**。

Klado 作为本地桌面 Git 客户端，具备全库 AST 符号与调用图谱（SQLite + FTS5）、无工作区副作用的 Commit 快照读取和精确 Diff 能力，适合将 Code Wiki 打造成**「自顶向下架构阅读 + 自底向上代码探索」双轮驱动的活文档工作台**：

- **图谱先行**：先用本地代码索引做确定性模块聚类与骨架提取（0 Token），再基于真实结构规划大纲与按章撰写。
- **任意类/方法直达（Symbol Wiki Lens）**：不依赖目录大纲单独立页，通过全维搜索、代码符号树或从源码视图反查，随时进入任意类/方法的聚焦视图——0 Token 秒出签名、成员表、交互式调用链泳道与所属模块摘录，按需一键触发轻量 AI 深度解读并缓存。
- **可核验与双向往返**：正文引文经目标 Commit Tree 与快照索引双重校验，支持在「宏观模块 ↔ 类/方法聚焦 ↔ 分支浏览源码行」之间无损穿梭。
- **精准防过期**：基于页面自身 `base_commit_oid` 与 `HEAD` 的 Git Diff hunk 区间重叠及 base 快照调用关系，在本地、0 Token 识别受变更影响的文档，支持按章增量更新。

### 1.2 已确认产品决策

以下决策已全部确认，作为 MVP 的固定边界：

1. **生成基准定位**：默认只维护**当前分支最新状态**（以当前分支 `HEAD` Commit 为快照基准，随提交本地增量标脏；不做多分支并存切换）。
2. **首次进入与外发确认**：首次进入某仓库的 Wiki 时，自动完成 **0 Token 的快照索引与本地图谱聚类**，用户即可先浏览模块骨架、搜索或查看任意类/方法的 0 Token 聚焦视图；在**首次向外部 AI 发送源码前**，于页面内停在一步轻量确认（「开始生成目录大纲与总览」，说明发送范围与敏感文件拒读保护），确认结果持久化至 `wiki_state.ai_authorized`。确认后自动规划大纲并自动生成「项目总览」页；其余章节保持未生成态，由用户**按需点击单页生成**或**手动触发批量队列生成**。
3. **四维自由入口与 Symbol Wiki Lens**：
   - 入口 1：**全维实时搜索**（Wiki 顶栏搜索框与 `Ctrl+P` 联动），实时分组检索「代码类与方法（直达符号聚焦） / Wiki 章节 / 源码文件」；
   - 入口 2：**左栏双视角切换**：「架构目录」↔「类与方法（按文件分组展开符号树）」；
   - 入口 3：**从代码视图反查 Wiki**：在分支浏览读取源码时，可通过顶栏或文件符号列表一键「在 Wiki 中解读」，带着文件/类/方法上下文直接切入对应 Wiki 视图；
   - 入口 4：**模块文档右侧速查**：宽窗模块阅读页右侧提供「页内目录 TOC & 本页核心类/方法」，点任意符号直接下钻至 Symbol Wiki Lens。
4. **Markdown 渲染与图表策略**：MVP 在 `src/markdown_view.rs` 中**直接补齐基础 GFM 表格渲染**、内部链接点击、标题锚点采集与解析块缓存；**仅禁用 Mermaid 代码块**，架构与调用关系改由本地代码图谱驱动的交互式依赖卡片 / 调用链泳道呈现。
5. **双向源码跳转体验（方案 A）**：点击源码引文、页尾源码证据或 Symbol Lens「打开源码」时，**直接切换到现有「分支浏览」视图**（允许覆盖当前 tab 旧的 `BrowseState`，不维护双份浏览状态），自动打开目标快照文件、居中滚动并高亮目标行区间；顶栏提供**「返回 Wiki」**入口，无损回到刚才阅读的模块页或符号聚焦页及原滚动位置。
6. **三栏舒适阅读视觉**：摆脱单一文字堆积，采用 Hero 速览带、宽松行高与适中行宽、Callout 约束警示块、GFM 表格、交互式调用泳道以及宽窗右侧轻量化 TOC / 符号速查栏（窄窗自动折叠为双段切换）。

### 1.3 MVP 明确不做（Non-Goals）

以下能力明确排除在 MVP 之外，仅在数据结构和模块接口中预留演进位：

- 不支持多分支 / 多 Tag 多套 Wiki 并存切换。
- 不支持超大型 Monorepo 超过 16 页 / 14 簇的细粒度拆分（预留「按子目录范围生成」扩展位）。
- 不做富文本 / 所见即所得 Wiki 编辑器，不做正文历史回滚（`previous_markdown`）或大纲“已移除页面回收区”。
- 不在 GPUI 中自研 Mermaid / SVG 图表布局渲染器。
- 不在 MVP 中通过 `src/code_index/mcp.rs` 对外暴露 Wiki 工具，也不接入 `review_agent` 评审上下文。
- 不在 MVP 中为 `markdown_view.rs` 的围栏代码块接入 `syntect` 语法高亮，也不提供导出 Markdown 文件目录或同步外部企业 Wiki。
- 遵循 `src/code_index/discover.rs` 的 `excluded_name` 规则，`.` 开头隐藏目录（如 `.github`）、符号链接和子模块不进入代码快照索引，并在覆盖说明中透明告知。
- 不将 `code-wiki/` 纳入 `src/storage.rs` 的便携迁移（与 `code-index/`、`ai-reviews/` 保持一致，视为可再生派生缓存）。
- 不新增全局「启用 Code Wiki」回退配置开关（与 `Workflow` / `CommitGraph` 入口策略一致）。

---

## 2. 总体架构与模块边界

### 2.1 端到端数据流

```mermaid
flowchart TD
    Head["当前分支 HEAD Commit"] --> Snapshot["ensure_commit_index 构建/复用 HEAD 快照"]
    Snapshot --> Cluster["阶段 1：本地图谱聚类与模块画像（0 Token）"]
    Snapshot --> Search["全维本地搜索（FTS5 符号 / Wiki / 文件）"]
    BrowseRev["分支浏览 / 代码反查入口"] --> Lens["Symbol Wiki Lens（0 Token 签名+成员+调用链+模块摘录）"]
    Search -->|"命中类/方法"| Lens
    Search -->|"命中章节"| View["MainMode::Wiki 三栏工作台"]
    Cluster --> Gate{"首次外发确认？"}
    Gate -->|"未确认 / 未配 AI"| SkeletonView["展示纯图谱骨架 + 自由使用 0 Token 符号聚焦"]
    Gate -->|"已确认"| Outline["阶段 2：AI 规划目录大纲（JSON 容错解析 + 校验）"]
    Outline --> Store[("code-wiki/repo_key/wiki.db")]
    Outline --> Overview["阶段 3a：自动生成总览页 + 独立短请求提炼术语表"]
    Overview --> Pages["阶段 3b：单页按需 / 批量串行 Agentic 生成"]
    Lens -->|"按需触发（4 轮紧预算）"| SymAi["单符号 AI 深度解读 → wiki_symbol_notes"]
    SymAi --> Verify["阶段 4：引文机器校验（Git Tree + 快照 index.db）"]
    Pages --> Verify
    Verify --> Store
    Head --> Diff["git2 Diff hunk + 页面 base 快照调用图"]
    Store --> Diff
    BaseSnap["页面 base_commit_oid 快照"] --> Diff
    Diff --> Stale["本地过期标脏（Direct / Indirect / Touched / OutlineDrift）"]
    Store --> View
    View --> Lens
    Lens -->|"打开源码（方案 A）"| Browse["MainMode::Browse 定位快照文件并高亮行（无损返回 Wiki）"]
    View -->|"klado-src://（方案 A）"| Browse
```

### 2.2 模块职责划分

领域层严格保持无 GPUI 依赖，全部错误使用 `GitError::Localized` + 领域 i18n 资源（参照 `snapshot.rs`），不使用硬编码 `GitError::Message`：

| 模块路径 | 职责 | 复用或衔接的现有实现 |
| --- | --- | --- |
| `src/ai/agent_loop.rs`（抽离） | 共享 Agentic 多轮工具循环：`ToolBudget`、流式重试与退避、触顶收尾指令、超额 `tool_call_id` 补齐、取消检查点 | 从 `src/ai/review_agent.rs` 抽离，供 AI 评审与 Wiki 共用，消除双套循环 |
| `src/ai/commit_tools.rs`（抽离） | 参数化的固定 Commit 只读代码与索引工具集（预算、文案描述、敏感文件拒读列表可配置） | 从 `src/ai/review_index.rs` 与 `review_agent.rs` 抽离；明确排除 `get_blame`/`get_file_history`/`read_diff` |
| `src/code_index/snapshot.rs`（微调） | 将「评审索引」专用报错文案通用化为「提交快照索引」；新增快照目录 GC 函数 | 保留 `ensure_commit_index` 与 `database_lock` 并发保护 |
| `src/wiki/mod.rs` | 领域类型、状态机与总编排入口 | `crate::types::{GitError, Result}` |
| `src/wiki/cluster.rs` | 读取快照 `index.db`，执行确定性聚类、测试/生成代码降权与模块画像提取 | `src/code_index/store.rs`、`coverage.rs`、`queries.rs` |
| `src/wiki/symbol_lens.rs` | **0 Token 符号聚焦视图组装**：读取签名/docstring、成员方法列表、1 跳调用链泳道、所属模块反查与正文相关摘录，以及全维分组搜索查询 | `code_index::{symbol_detail, trace_calls_page, search_symbols_with_options}` + `wiki_page_deps` |
| `src/wiki/prompt.rs` | 大纲规划、总览撰写、术语表提炼、单页撰写、过期页增量修补、**单符号微解读** 6 套提示词与约束 | 固定绑定 `wiki_state.language` 输出语言 |
| `src/wiki/agent.rs` | 大纲规划器、总览与单页生成器、单符号 AI 深度解读器、串行批量队列与限流/重试策略 | 复用 `ChatClient`、`agent_loop.rs`、`commit_tools.rs` |
| `src/wiki/citations.rs` | 引文 URI 编解码、Git Tree/索引核验、`browse_file_content` 同口径行号校验与 `into_offset_iter` 原文区间降级 | `git2::Repository`、`src/code_index/queries.rs`、`pulldown-cmark` |
| `src/wiki/staleness.rs` | 基于 `page.base_commit_oid..HEAD` hunk 重叠、base 快照 1 跳调用、单符号缓存标脏与大纲漂移计算 | `git2` Diff、`code_index::impacted_symbols_for_files` |
| `src/wiki/store.rs` | 独立 SQLite 持久化（`<数据目录>/code-wiki/<repo_key>/wiki.db`）、FTS5 搜索、防碰撞校验与进程锁自愈 | 复用 `crate::ai::review_store::repo_key`、`database_process_lock` |
| `src/tasks.rs`（微调） | 新增独立 1 线程的 `TaskKind::Wiki` 池 | 与 `TaskKind::Ai`（评审 3 线程）彻底隔离 |
| `src/markdown_view.rs`（扩展） | 启用 `ENABLE_TABLES` 补基础 GFM 表格；`MdInlineSpan` 增加 `link`；采集 Heading TOC 锚点；支持 `Vec<MdBlock>` 缓存与可选交互渲染 | 保留现有 `render_markdown` 兼容，不影响 AI 评审 |
| `src/browse_view.rs` / `src/main.rs`（扩展） | `BrowseState` 增加 `return_mode`、`pending_file`、`highlight_lines`；内容行高亮、「返回 Wiki」与**「在 Wiki 中解读」反查入口** | 复用 `BrowseTarget` 与 `browse-content-scroll` |
| `src/code_palette_view/`（扩展） | `Ctrl+P` 全局搜索新增 Code Wiki 模式入口与符号直达 Wiki 动作 | 与 Wiki 顶部全维搜索共用本地分组查询 |
| `src/wiki_view.rs` + `src/ui_resources/wiki_view_messages.rs` | `MainMode::Wiki` 三栏工作台（左双视角栏 + 中模块/符号画布 + 右 TOC/符号速查栏）、队列控制、切分支横幅、双语 i18n | `RepoTabState`、进程级任务注册表、`src/chrome_view.rs` |

---

## 3. 四段式核心生成管线与符号聚焦视图

### 3.1 阶段 1：快照索引与确定性本地聚类（0 Token）

#### 快照构建与边界处理

- 通过 `code_index::commit_index_path` 与 `code_index::ensure_commit_index` 为目标 `HEAD` Commit 构建或复用只读快照库（`code-index-snapshots/<repo_key>/<commit_oid>/index.db`）。
- **边界规则**：
  - **unborn HEAD / 空仓库**：直接展示空状态“仓库暂无提交，无法生成 Code Wiki”。
  - **并发冲突（`WouldBlock`）**：同提交正在被 AI 评审或其他任务建库时，自动指数退避重试（最多 5 次、总等待上限约 15 秒），期间 UI 显示「排队等待索引」；仍被占用时返回明确可重试提示。
  - **排队等待 `index_task_pool()`**：由于索引池为单线程，若工作区全量索引正在运行，Wiki 线程在进入等待前通过 `UiEvent` 展示「排队等待代码索引完成」。
  - **进度提示**：当前 `snapshot.rs` 传入空进度回调，MVP 初期在建快照阶段展示不确定进度动画与当前阶段提示（可选顺手为 `ensure_commit_index` 补传轻量回调）。
  - **超限降级（`MAX_INDEX_FILES = 50_000`）**：当仓库文件数超过 `MAX_INDEX_FILES` 导致快照索引失败时，不直接阻断整个功能，自动降级为「纯目录骨架模式（有限深度遍历顶层 3 层目录 + 读取顶层清单文件）」并在顶部明确提示“文件数超出索引上限，已切换为目录模式；类与方法符号聚焦暂不可用”。

#### 确定性两级聚类算法（`src/wiki/cluster.rs`）

全部中间集合按路径/名称字典序稳定排序，确保**相同输入永远产出完全一致的聚类结果**（便于单测与缓存）：

1. **测试代码与第三方/生成代码识别**：
   - 识别测试路径（`tests/`、`__tests__/`、`spec/`、`*_test.*`、`*.test.*`、`*.spec.*`、`test_*.py`、`*Tests.cs`、`*Test.java` 等）以及第三方/生成目录（`vendor/`、`third_party/`、`generated/`、`dist/`、`build/`、`*.pb.*`、`*.generated.*`）。
   - **处理策略**：第三方/生成文件在聚类权重中降权（不计入入口/枢纽统计）；测试文件**不计入生产代码的入口与 fan-in 权重**，并在目录归约时默认并入对应生产模块或折叠为模块的「测试覆盖统计」，避免测试调用推高工具函数热度或水出一堆独立测试页。
2. **目录归约（Bottom-Up Coalescing）**：
   - 从 `nodes` 读取全部 `File` 节点按目录树统计非测试代码文件数与符号数。
   - 自底向上合并过碎目录：若子目录代码文件数 `< 3` 且符号数 `< 15`，合并回父目录；根目录散落文件归入 `(root)`。
3. **超大目录确定性细分（Coupling Split）**：
   - 当单一目录代码文件数 `> 25`（例如扁平 `src/` 目录）时，执行确定性分组：
     1. 按文件名主干提取首词根（按 `_`、`-` 及驼峰首段切分并转小写，例如 `repository_actions.rs` / `repository_core.rs` → `repository`），相同词根且文件数 `>= 2` 先聚为初始小组；
     2. 剩余孤立文件按与各小组之间的 `IMPORTS`（权重 2）+ `CALLS`（权重 1）边总和并入耦合最高的小组（平手按字典序取第一个）；无耦合边者统一归入该目录的 `misc` 组；
     3. 仍过碎的小组按同样耦合规则合并，直至子簇数量合理。
4. **簇数量收敛与画像提取**：
   - 最终候选模块收敛至 **`4 ~ 14` 个**（极小仓库允许 `1 ~ 3` 个）。每个 `ModuleCluster` 包含：
     - `id`、`suggested_name`、`root_prefixes`、`file_count`、`test_file_count`、`symbol_count`
     - `top_files`（按“符号数 + 非测试边数”降序 Top 15）
     - `entry_symbols`（非测试 `Function`/`Method` 中外部非测试入边 > 0 或入边 = 0 且出边最高的 Top 8）
     - `hub_symbols`（排除测试调用后的 fan-in Top 8）
     - `key_types`（核心 `Struct`/`Class`/`Trait`/`Interface`/`Enum` Top 12）
     - `outbound_deps` / `inbound_deps`（跨模块真实 `IMPORTS`/`CALLS` 边计数与代表符号）
     - `coverage_summary`（未解析/跳过文件数、主要未覆盖扩展名）
5. **非 12 种 AST 语言降级**：若非测试 AST 符号总数 `< 10`，自动切换 `ClusterMode::DirectoryFallback`，按目录归约 + 顶层声明文件（`README*`、`Cargo.toml`、`package.json`、`pyproject.toml`、`go.mod`、`pom.xml` 等）生成骨架，并显式标出覆盖局限。

### 3.2 阶段 2：目录大纲规划（低 Token）

- **输入**：`RepoClusterGraph` 紧凑摘要（≤ 24K chars）+ 顶层元信息文件（≤ 6K chars，自动经过敏感文件过滤）。
- **JSON 提取与校验**：由于 `ChatClient` 不支持 `response_format`/`json_schema`，采用**「提示词强约束 JSON 格式 + 容错提取（剥离 ` ```json ` 围栏、截取首个配对完整 `{...}` 对象）+ `serde` 本地反序列化与业务校验 + 最多重试 2 次（回传具体字段错误让模型自纠）」**。
- **MVP 页面类型收敛**：只保留两种 `kind`：
  - `overview`（必选且唯一，固定 `slug = "overview"`，排第一位）
  - `module`（绑定一个或多个 `cluster_ids`，核心主流程直接融入总览与对应模块页，**MVP 不设独立 `flow` 类型**）
- **本地强制规范化规则**：
  1. 总页数钳制在 **`1 ~ 16` 页**；
  2. `slug` 规范化为 `[a-z0-9-]`；若标题全为中文/非 ASCII 导致规范化为空，回退为 `module-1` / `module-2`；发生重名冲突时追加 `-2`、`-3`；
  3. `parent_slug` 必须指向已存在节点、层级最大为 2（顶层 + 一级子页）、检测并断开环，非法引用一律挂回根节点；
  4. `owned_files` 与 `focus_symbols` 分别对照目标 Commit Tree 与快照 `nodes` 表过滤剔除幻觉项，并将绑定 `cluster_ids` 的核心文件自动补齐到 `owned_files`。
- **大纲重建语义统一**：MVP 不设“合并大纲 + 已移除页面回收区”，所有大纲更新入口（「重新规划大纲」「按当前分支重新规划」「结构漂移提示」）均收敛为**「重新规划大纲」（需二次确认，明确提示会重置当前目录与页面）**。

### 3.3 阶段 3：总览先行、术语表与章节级 Agentic 生成

#### 首次确认后的自动推进

1. 大纲落盘后，目录树立刻显示全部页面（`overview` 置为 `Generating`，其余为 `Pending`）。
2. 自动生成 `overview` 页并落盘；
3. 总览成功后，立即发起一次**独立、无工具的短请求**，基于总览正文与目录大纲提炼 ≤ 1.5KB 的 **`glossary_summary`**（全库术语表与各模块一句话边界职责），写入 `wiki_state`。若该短请求失败，术语表留空并记录日志，**不影响总览页的 `Ready` 状态**。
4. 其余页面保持 `Pending`，由用户点击单页「生成本页」或点击「生成全部」进入串行后台队列。

#### 单页 Agentic 生成与预算护栏

- 共用抽离后的 `src/ai/agent_loop.rs` 与 `src/ai/commit_tools.rs`，仅开放绑定目标 Commit 的 7 个只读工具：`get_file_tree`、`read_lines`、`search_code`、`search_symbols`、`get_symbol_detail`、`trace_path`、`check_index_coverage`。
- 明确排除：`get_blame`、`get_file_history`（依赖当前 HEAD/工作区）与 `read_diff`（依赖分支比较上下文）。
- 初始上下文预喂：`glossary_summary` + 当前页绑定的 `ModuleCluster` 完整画像 + 其他页 `(slug, title, summary)` 目录表。
- **单页预算参数（参数化注入共享循环与工具截断器）**：
  - `WIKI_PAGE_MAX_TOOL_ROUNDS = 12`
  - `WIKI_PAGE_MAX_TOOL_CALLS = 16`
  - `WIKI_PAGE_MAX_TOOL_RESULT_CHARS = 6_000`
  - `WIKI_PAGE_MAX_TOTAL_TOOL_CHARS = 80_000`
- **空正文 / 截断拦截**：沿用 `validate_generated_content` 与流结束检查；任何截断或空正文均判为 `Failed`，绝不覆盖已有合法正文。

#### 过期页两种刷新模式

- **增量修补（默认）**：向 Agent 提供旧版正文 + 受影响文件在 `page.base_commit_oid..HEAD` 的精简 Diff（超预算则给变更文件列表与变更 hunk 摘要，由 Agent 按需 `read_lines`），要求保持章节结构、仅修订过时内容与引文。
- **完全重写**：抛弃旧正文，按当前 `HEAD` 快照执行标准单页生成。
- **重生成期间的阅读体验**：单页重新生成时，数据库保留旧正文与旧引文，UI 继续渲染旧正文并在顶部显示生成进度条；只有新正文通过校验落盘后才原子替换。

#### 批量队列策略

- **串行执行**：单仓库批量队列按目录顺序逐页执行，每完成一页立刻单事务落盘并通知 UI 刷新。
- **失败容错**：单页失败不中断整个队列，记录该页错误后继续下一页，队列结束后在顶栏汇总「完成 X 页，失败 Y 页（可单独重试）」。
- **限流保护**：遇到 HTTP 429 或明确限流错误时执行指数退避重试；若连续 3 页失败，自动暂停剩余队列并提示用户检查模型额度或网络，避免空耗请求。
- **取消与重启**：点击取消仅中断当前进行页并保留已完成页；应用重启后不自动续跑未完队列，保留 `Pending` 状态由用户手动继续。

### 3.4 阶段 4：引文协议、编码一致与原文区间降级（0 Token）

#### 内部 URI 协议与百分号编码

| 协议格式 | 用途 | 编码与交互规则 |
| --- | --- | --- |
| `klado-src://<encoded_rel_path>#L<start>[-L<end>]` | 指向目标 Commit 文件或行区间 | 相对路径中空格、`#`、`%` 及非 ASCII 字符必须百分号编码；点击经方案 A 跳转分支浏览并高亮行 |
| `klado-sym://<encoded_qualified_name>` | 指向快照索引中的类/方法符号 | 符号限定名含泛型 `<`、`>`、空格、impl 块等特殊字符时统一百分号编码；**正文点击默认切入 Symbol Wiki Lens 聚焦视图**（页尾证据与 Lens 顶部提供「打开源码」按钮直达分支浏览） |
| `klado-wiki://<slug>` | 指向当前 Wiki 站内章节 | 仅允许 `[a-z0-9-]`；**渲染时**对照当前大纲动态校验，避免大纲变化后遗留死链 |

#### 校验、行号一致性与原文区间降级（`src/wiki/citations.rs`）

1. **解码与分行口径一致**：对 `klado-src://` 校验行号上限时，必须复用与 `browse_file_content` 完全相同的编码探测、lossy 解码和 CRLF 分行逻辑，确保 GBK / Big5 / CRLF 文件不会出现“校验通过但跳转错行”。
2. **敏感文件拦截**：凡命中敏感文件拒读清单的路径，在引文校验阶段也直接判为无效并剥离链接。
3. **源码与符号校验**：
   - `klado-src://`：拒绝绝对路径与 `..` 穿越；校验目标 Commit Tree 中 Blob 存在且 `1 <= start <= total_lines`（若 `end > total_lines` 且 `start` 合法，钳制 `end = total_lines`；`start` 越界则判无效）。
   - `klado-sym://`：解码后查快照 `nodes` 表精确匹配 `qualified_name`（未精确命中但按短名仅存在唯一候选时自动规范化），同时取出其真实 `(file_path, start_line, end_line)` 与对应 `blob_oid`。
4. **原文区间替换（不破坏格式）**：使用 `pulldown_cmark::Parser::into_offset_iter` 定位所有无效链接或非法协议链接的精确字节区间，直接按逆序在原始 Markdown 字符串上替换为纯文本/行内代码，绝不重新序列化整篇 Markdown。
5. **外链安全策略**：
   - `file://`、`javascript:`、`data:`、`vbscript:` 等非白名单协议一律视为非法，直接降级为纯文本（防范代码仓中的提示注入诱导可执行跳转）；
   - `http://` / `https://` 外部链接在 MVP 中默认不直接无确认跳转（降级为带 URL 的可读文本，或在点击时经确认后才调用系统浏览器打开）。
6. **证据与依赖落盘**：通过校验的 `klado-src://` 与 `klado-sym://` 去重汇总存入 `verified_citations_json`；同时将全部 `owned_file`、`cited_file`（含行区间与 `blob_oid`）、`cited_symbol`（含 `file_path`、`start_line`、`end_line`、`blob_oid`）在**同一 SQLite 事务**内写入 `wiki_page_deps`。

### 3.5 提示词输出与语言一致性约束

- **排版约束**：
  - 允许使用标题、列表、引用块（用于核心约束 Callout）、围栏代码块、**GFM 表格**（用于职责表、状态表、配置表等）；
  - **显式禁止输出 ` ```mermaid ` 代码块**（依赖拓扑由界面图谱卡片与调用泳道展示）；
  - 限制模块页篇幅在精炼可读范围（中文约 600~1800 字，英文等价篇幅），单符号微解读控制在约 300~700 字，避免流水账贴大段源码；
  - 提供清晰的 `klado-src://`、`klado-sym://`、`klado-wiki://` 合法示例与禁用外链说明。
- **全站语言锁定**：
  - 首次生成大纲（或首次触发单符号 AI 解读）时记录当前 UI 语言为 `wiki_state.language`；
  - 后续任意模块页生成、批量生成、增量修补或单符号 AI 深度解读，均显式构造 `TaskLanguages { system: prompt_pref.resolve(ui_lang), output: wiki_state.language }`，**绝不因用户切换应用 UI 语言而让同一份 Wiki 混排中英文**；
  - 当检测到当前 UI 语言与 `wiki_state.language` 不同时，仅在顶栏显示轻量提示并提供「按当前语言重新生成（二次确认）」操作。

### 3.6 类/方法聚焦视图（Symbol Wiki Lens）与按需 AI 微解读

为彻底解决“想看具体某个类或方法的文档，但目录大纲里没有对应页”的问题，新增领域模块 `src/wiki/symbol_lens.rs`：

1. **0 Token 即时视图组装（无需等待 AI，也无需 `ai_authorized = 1`）**：
   - 输入：目标符号 `qualified_name`（或从文件/分支浏览反查时按行号命中最小包围符号）+ 目标快照 `index.db`（优先当前 `HEAD` 快照，若未构建则自动复用已有最新快照，均无时按需走 `ensure_commit_index`）。
   - 组装内容（`SymbolLensModel`）：
     - **身份与签名**：`symbol_detail` 返回的 `label`（`Struct`/`Class`/`Trait`/`Interface`/`Enum`/`Function`/`Method`）、`qualified_name`、`file_path:start_line..=end_line`、`signature`、`docstring`；
     - **类/结构体成员方法表**：沿 `DEFINES_METHOD` 边（或同文件所属容器定义）提取成员方法清单（含方法名、签名、行号），点击任意方法直接切换聚焦该方法的 Lens；
     - **1 跳交互式调用拓扑泳道**：调用 `trace_calls_page(..., depth=1, limit=12)` 获取 `callers`（上游调用方）与 `callees`（下游被调方），每项附带调用文件路径与行号；点击任意上下游节点即可连续下钻漫游，内存维护面包屑与前进/后退历史栈；
     - **归属模块反查与正文摘录**：先查 `wiki_page_deps` 中直接命中该 `qualified_name` 或 `file_path` 的模块页（未命中时按 `cluster_json` 路径前缀归属）；若所属模块页已生成，自动检索包含该符号名或文件名的段落作为「所属模块文档摘录」展示，并提供一键跳转完整模块页。
2. **按需「AI 深度解读此符号」（Micro-Wiki）**：
   - 当用户需要超出签名与调用图的深层设计意图、状态约束和边界条件时，可点击「AI 深度解读此符号」；
   - **前置守卫**：若 `wiki_state.ai_authorized == 0`，同样复用一次性外发轻确认；复用敏感文件拒读清单；
   - **紧预算约束**：`SYMBOL_NOTE_MAX_TOOL_ROUNDS = 4`、`SYMBOL_NOTE_MAX_TOOL_CALLS = 6`、`SYMBOL_NOTE_MAX_TOOL_RESULT_CHARS = 5_000`、`SYMBOL_NOTE_MAX_TOTAL_TOOL_CHARS = 24_000`；初始上下文直接注入符号源码片段（≤ 200 行）、1 跳 callers/callees 摘要及 `glossary_summary`，模型通常 1~3 轮即可高质量完成；
   - **调度与持久化**：走同一独立 1 线程 `TaskKind::Wiki` 池与进程级任务注册表，落盘至 `wiki_symbol_notes` 表并经 `citations.rs` 校验引文；后续再次打开该符号时直接秒读缓存，并在代码变更时自动标脏提示刷新。
3. **全维本地分组搜索（Wiki 顶栏搜索与 `Ctrl+P` 共用）**：
   - 输入关键词后走 `TaskKind::Short` 并行查询三路本地数据（0 Token）：
     1. **类与方法符号**：`code_index::search_symbols_with_options`（FTS5，Top 10），附带归属模块名，点击直达 Symbol Wiki Lens；
     2. **Wiki 章节**：查询 `wiki_pages_fts`（标题 + 摘要 + 正文，Top 8），点击打开模块文档；
     3. **源码文件**：匹配快照文件树并关联 `owned_file` 归属模块（Top 8），点击按该文件核心入口符号打开聚焦视图或进入所属模块页。

---

## 4. 分支语义、不可达提交与精准过期标脏

### 4.1 「当前分支最新状态」与工作区边界

- Wiki 只跟踪当前分支最新状态，始终基于 `HEAD` Commit 快照，不受工作区未提交修改干扰。
- 当工作区变更（复用已有 `RepositorySnapshot.changes`）命中当前页或当前聚焦符号的依赖文件时，仅在页头显示弱提示「工作区有未提交修改，文档反映最新提交」，不触发 Commit 级标脏。

### 4.2 切分支保护策略

当仓库当前分支名（或 detached HEAD）与 `wiki_state.branch_name` 不一致时，**不自动覆盖旧文档**：

1. 允许继续只读浏览原 Wiki，且源码跳转按页面自身的 `base_commit_oid` 准确打开快照，不会错行；
2. 顶部展示条件提示横幅：`当前文档基于 <old_branch>@<short_oid>，当前分支为 <new_branch>@<new_short_oid>（差异 N 个文件）`，提供两个动作：
   - **「同步到当前分支」**：保留现有目录和未受影响页面，将 `wiki_state.branch_name` 更新为当前分支并立即按新 `HEAD` 标脏；
   - **「重新规划大纲」**：二次确认后按当前分支 `HEAD` 重新聚类并规划大纲。

### 4.3 触发时机与 HEAD OID 解析

- 现有 `RepositorySnapshot.head` 仅存储分支名而不含 OID；因此在 `staleness.rs` 后台短任务（`TaskKind::Short`）启动时，直接由 `git2::Repository::open` 解析当前 `HEAD` 的真实 Commit OID，与内存上次标脏缓存的 `last_checked_head_oid` 比对，未变化则直接短路返回。
- **触发时机**：
  1. 用户切换进入 `MainMode::Wiki` 时；
  2. 当前仓库刷新完成且 `wiki.db` 文件存在时（**无 `wiki.db` 的仓库不做任何标脏 IO**），更新模块页的过期计数以驱动导航入口状态点；
  3. **`wiki_symbol_notes` 的标脏按需懒计算**：仅在用户打开某个具体符号的 Symbol Wiki Lens 时，对比该条 `symbol_note.base_commit_oid` 与当前 `HEAD` 算其是否过期，避免仓库每次刷新遍历全部历史符号笔记。

### 4.4 基准提交不可达与变基/合并进行中

- **变基 / 合并进行中**：当 `snapshot.merge_in_progress || snapshot.rebase_in_progress` 为真时，HEAD 处于临时中间态，**暂停自动标脏并禁用生成/刷新操作**（按钮禁用态给出明确原因提示）。
- **基准提交不可达**：因 `rebase`、`amend`、`reset`、`force push` 后触发 `git gc`，或浅克隆缺失对象，导致 `repo.find_commit(base_commit_oid)` 失败时：
  - 将该页（或该符号缓存）标记为 **`PageStaleness::BaseUnavailable`**（提示“基准提交已不可达，建议完全重写”）；
  - 该页源码跳转按钮禁用并说明原因；
  - 标脏循环捕获该页错误继续处理其他页面，**不中断整库标脏**。

### 4.5 精准过期判定（本地、0 Token、通常亚秒级）

对每个 `status = Ready` 的页面，以页面自身的 `base_commit_oid` 对比当前 `HEAD`（若两者相同直接判为 `Fresh`）：

1. **Diff Hunk 计算**：对 `base_commit_oid..HEAD` 执行 `diff_tree_to_tree`（仅展开与当前页依赖文件相交的文件 patch），收集每个受影响文件的变更类型（新增/删除/重命名/修改）、变更总行数以及所有 `DiffHunk` 的 **`old_start..old_start+old_lines`（即 `base` 侧旧行号区间）**。
2. **四级精确状态**：
   - **`Direct`（直接过期，默认进入「仅看过期」筛选）**：满足以下任一条件：
     1. 某条 `cited_file` 被删除/重命名，或其引用的 `[start_line, end_line]` 与 diff hunk 的 `base` 行区间存在重叠（无行号引文则文件改动即命中）；
     2. 某条 `cited_symbol` 所在文件被删除/重命名，或其定义行区间 `[start_line, end_line]` 与 diff hunk 的 `base` 行区间重叠；
     3. 某条 `owned_file` 被删除、重命名，或单文件变更行数超过大幅变动阈值（如变更行数 `>= 30` 且占该文件总行数 `>= 15%`）。
   - **`Indirect`（关联过期，默认进入「仅看过期」筛选）**：未触发 `Direct`，但页面存在 `cited_symbol` 依赖时，**直接读取该页已存在的 `base_commit_oid` 快照库**（绝不触发 `HEAD` 全量建库！），调用 `impacted_symbols_for_files` 查询本次 `changed_files` 中定义的符号及其 1 跳调用方，与本页 `cited_symbol` 求交集；若命中则标为 `Indirect` 并记录波及符号清单。若 `base` 快照已被清理缺失，静默跳过此步，仅保留 `Direct`/`Touched` 结果。
   - **`Touched`（轻度波及，默认不进入「仅看过期」筛选）**：仅命中 `owned_file` 的小幅修改（未触碰任何正文的 `cited_file` / `cited_symbol` 区间，且未达大幅变动阈值），例如修改 5000 行 `src/main.rs` 的几行无关代码；仅在页面信息处弱提示“所属模块有小幅提交”，避免总览与枢纽页常年误报标红。
   - **`OutlineDrift`（仓库级大纲漂移提示）**：对比 `wiki_state.outline_commit_oid` 与当前 `HEAD`，若新增/删除代码文件数占原总数 `>= 15%`（且绝对数量 `>= 5`），或新增包含代码文件的顶层源码目录，在顶栏显示非阻断提示“仓库结构变化较大，建议重新规划大纲”。
3. **单符号缓存（`wiki_symbol_notes`）标脏规则**：打开符号聚焦页时，若其 `base_commit_oid != HEAD`，直接检查该符号自身 `(file_path, start_line..=end_line)` 与 `diff_tree_to_tree` hunk 的 `base` 区间是否重叠（或文件被删/重命名）→ 命中判 `Direct`；若 `base_commit_oid` 不可达判 `BaseUnavailable`；若旧快照已由 GC 清理则仅保留 hunk 判定，不触发重建旧快照。

---

## 5. 持久化、并发注册表与数据生命周期

### 5.1 独立 SQLite 数据库与连接约束

- **存储路径**：`<active_data_dir>/code-wiki/<repo_key>/wiki.db`（与主库 `klado.sqlite3` 隔离，**零工作区文件写入**）。
- **连接强制配置**：每次打开连接必须执行：
  - `PRAGMA journal_mode = WAL;`
  - `PRAGMA foreign_keys = ON;`（保障 `ON DELETE CASCADE` 生效）
  - `PRAGMA busy_timeout = 10000;`
- **防哈希碰撞校验**：`repo_key` 为 32 位 FNV-1a 小写折叠哈希，打开已有 `wiki.db` 时必须将 `wiki_state.repo_path`（规范化大小写与尾斜杠后）与当前仓库路径比对；若不匹配则拒绝读取并报错提示，绝不串读其他仓库的 Wiki。
- **原子写入与 Schema 版本**：通过 `PRAGMA user_version` 管理 `WIKI_SCHEMA_VERSION = 1`；单页正文、引文明细、FTS5 索引与 `wiki_page_deps` 必须在**同一事务**内更新。

### 5.2 表结构 DDL

```sql
-- 1. 当前仓库唯一活跃 Wiki 状态（单行表，id 恒为 1）
CREATE TABLE IF NOT EXISTS wiki_state (
    id                 INTEGER PRIMARY KEY CHECK (id = 1),
    repo_path          TEXT NOT NULL,
    branch_name        TEXT NOT NULL,
    outline_commit_oid TEXT NOT NULL,     -- 规划大纲时的 Commit OID（用于 OutlineDrift）
    language           TEXT NOT NULL,     -- 全站锁定输出语言（zh-CN / en）
    ai_authorized      INTEGER NOT NULL DEFAULT 0, -- 0=未确认外发，1=已确认
    model              TEXT NOT NULL DEFAULT '',
    glossary_summary   TEXT NOT NULL DEFAULT '',
    cluster_json       TEXT NOT NULL DEFAULT '{}',
    outline_json       TEXT NOT NULL DEFAULT '{}',
    updated_at_millis  INTEGER NOT NULL
);

-- 2. 模块与总览 Wiki 页面表（仅保留 overview / module 两种类型）
CREATE TABLE IF NOT EXISTS wiki_pages (
    slug                    TEXT PRIMARY KEY,
    parent_slug             TEXT,
    order_index             INTEGER NOT NULL,
    title                   TEXT NOT NULL,
    kind                    TEXT NOT NULL, -- 'overview' | 'module'
    summary                 TEXT NOT NULL DEFAULT '',
    cluster_ids_json        TEXT NOT NULL DEFAULT '[]',
    owned_files_json        TEXT NOT NULL DEFAULT '[]',
    focus_symbols_json      TEXT NOT NULL DEFAULT '[]',
    status                  TEXT NOT NULL, -- 'pending' | 'generating' | 'ready' | 'failed'
    base_commit_oid         TEXT NOT NULL DEFAULT '',
    language                TEXT NOT NULL DEFAULT '',
    model                   TEXT NOT NULL DEFAULT '',
    prompt_version          INTEGER NOT NULL DEFAULT 1,
    markdown                TEXT NOT NULL DEFAULT '',
    verified_citations_json TEXT NOT NULL DEFAULT '[]',
    invalid_citations_json  TEXT NOT NULL DEFAULT '[]',
    error_message           TEXT NOT NULL DEFAULT '',
    generated_at_millis     INTEGER NOT NULL DEFAULT 0,
    updated_at_millis       INTEGER NOT NULL
);

-- 3. 页面与源码的依赖倒排表（支撑 hunk 重叠判定、base 快照关联过期与代码反查模块）
CREATE TABLE IF NOT EXISTS wiki_page_deps (
    page_slug  TEXT NOT NULL REFERENCES wiki_pages(slug) ON DELETE CASCADE,
    dep_kind   TEXT NOT NULL, -- 'owned_file' | 'cited_file' | 'cited_symbol'
    dep_key    TEXT NOT NULL, -- 相对路径（file）或 qualified_name（symbol）
    file_path  TEXT NOT NULL DEFAULT '', -- cited_symbol 的定义文件；file 类同 dep_key
    start_line INTEGER NOT NULL DEFAULT 0, -- 1-based，0 表示整文件级
    end_line   INTEGER NOT NULL DEFAULT 0, -- 1-based，0 表示整文件级
    blob_oid   TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (page_slug, dep_kind, dep_key, start_line, end_line)
);

CREATE INDEX IF NOT EXISTS idx_wiki_deps_lookup
    ON wiki_page_deps (dep_kind, dep_key);
CREATE INDEX IF NOT EXISTS idx_wiki_deps_file
    ON wiki_page_deps (file_path);

-- 4. 单符号 AI 深度解读缓存表（Symbol Wiki Lens 按需生成）
CREATE TABLE IF NOT EXISTS wiki_symbol_notes (
    qualified_name          TEXT PRIMARY KEY,
    symbol_name             TEXT NOT NULL,
    symbol_kind             TEXT NOT NULL, -- 'Struct' | 'Class' | 'Function' | 'Method' | ...
    file_path               TEXT NOT NULL,
    start_line              INTEGER NOT NULL DEFAULT 0,
    end_line                INTEGER NOT NULL DEFAULT 0,
    blob_oid                TEXT NOT NULL DEFAULT '',
    module_slug             TEXT NOT NULL DEFAULT '',
    base_commit_oid         TEXT NOT NULL DEFAULT '',
    language                TEXT NOT NULL DEFAULT '',
    model                   TEXT NOT NULL DEFAULT '',
    prompt_version          INTEGER NOT NULL DEFAULT 1,
    status                  TEXT NOT NULL, -- 'generating' | 'ready' | 'failed'
    markdown                TEXT NOT NULL DEFAULT '',
    verified_citations_json TEXT NOT NULL DEFAULT '[]',
    invalid_citations_json  TEXT NOT NULL DEFAULT '[]',
    error_message           TEXT NOT NULL DEFAULT '',
    generated_at_millis     INTEGER NOT NULL DEFAULT 0,
    updated_at_millis       INTEGER NOT NULL
);

-- 5. Wiki 章节全文搜索索引（服务顶栏与 Ctrl+P 全维搜索）
CREATE VIRTUAL TABLE IF NOT EXISTS wiki_pages_fts USING fts5(
    slug UNINDEXED,
    title,
    summary,
    markdown,
    tokenize='unicode61 remove_diacritics 2'
);
```

### 5.3 运行态与进程级任务注册表

- **进程级活跃任务表（位于 `RepositoryView`，而非 `RepoTabState`）**：
  - 结构：`active_wiki_jobs: HashMap<String, ActiveWikiJob>`（以 `repo_key` 为键），记录 `job_id`、`repo_path`、`target`（模块批量队列或单符号 `qualified_name`）、`queue`、`current_target`、`phase_message`、`streaming_preview`、`cancel_flag: Arc<AtomicBool>`。
  - **解决关闭页签重开问题**：单仓库互斥以进程级注册表为准；用户关闭仓库页签后重新打开时，新建的 `WikiTabState` 自动按 `repo_key` 从注册表重新挂接正在运行的进度，绝不会启动重复批次或误改状态。
- **跨进程锁与安全的 `generating` 自愈**：
  - 参照 `code_index::jobs::database_process_lock`，为每个 `wiki.db` 维护同目录 `.lock` 文件锁；任务开始前获取锁、结束后释放。
  - 打开 `wiki.db` 时，**仅在「本进程 `active_wiki_jobs` 中无该仓库任务」且「能非阻塞拿到库级进程锁」的前提下**，才把上次崩溃遗留的 `wiki_pages` / `wiki_symbol_notes` 中 `status = 'generating'` 修正为 `ready`（若有旧正文）或 `pending`/`failed`（若无旧正文）。
- **每仓库 UI 态（位于 `RepoTabState.wiki: WikiTabState`）**：
  - 仅存纯展示态与缓存：`loaded`、`loading`、`load_generation`、`state`、`pages`、`left_tab (Outline | Symbols)`、`active_view (Module(slug) | Symbol(qualified_name))`、`nav_history`、`symbol_lens_model`、`filter_stale_only`、`staleness_by_slug`、`outline_drift`、`branch_mismatch`、`markdown_cache: Option<(String, u64, Arc<Vec<MdBlock>>)>`。
  - 所有异步回传 `UiEvent` 均校验 `(repo_key, job_id / load_generation)`；异常与 panic 均由 `TaskExecutor` 统一 `catch_unwind` 兜底清理注册表并复位状态。

### 5.4 独立线程池与调度隔离

- 在 `src/tasks.rs` 新增 **`TaskKind::Wiki`（独立 1 线程 rayon 池 `khaslana-wiki`）**：
  - 与 `TaskKind::Ai`（AI 评审 3 线程）、`TaskKind::Short`、`TaskKind::Long` 彻底隔离，Wiki 批量生成与单符号微解读绝不会饿死评审或 Git 网络操作；
  - 全局 1 线程同时天然串行化多仓库 Wiki 生成，防止多个仓库并发打爆模型 RPM 限流。
- 读库、标脏、0 Token Symbol Lens 组装与全维本地搜索走 `TaskKind::Short`；快照索引构建复用 `code_index::index_task_pool()`。

### 5.5 快照与 Wiki 数据生命周期管理

- **快照目录 GC（`code-index-snapshots/<repo_key>/`）**：
  - 每次为某仓库新建快照成功或清理 Wiki 时，顺带触发一次轻量 GC（单仓库保留上限如 **8 个快照目录**，按最后访问时间 LRU 淘汰）；
  - **严格保护集合（永不删除）**：
    1. 该仓库 `wiki_pages` 中当前任意页面 `base_commit_oid` 与 `wiki_state.outline_commit_oid` 引用的快照；
    2. 当前仓库 `HEAD` 对应的快照；
    3. 当前无法通过 `try_lock()` 取得 `database_lock` / 进程锁的快照（避免误删正在运行的 AI 评审或另一实例所用快照）。
  - **防 GC 失效约束**：零散的 `wiki_symbol_notes.base_commit_oid` **不加入强制保护集合**，避免用户在不同历史提交查看过符号后永久钉死大量旧快照；其旧快照被淘汰后按 §4.5 静默降级为纯 hunk 标脏。
- **用户手动清理**：在 Wiki 页面操作菜单中提供**「清除本仓库 Wiki 数据」**（需二次确认：若该仓库无活跃任务，删除其 `wiki.db` 并触发一次孤立快照 GC）。
- **便携迁移边界**：`code-wiki/` 暂不纳入 `storage.rs` 便携迁移，与 `code-index/`、`ai-reviews/` 保持一致。

---

## 6. UI 交互、视觉规范与双向跳转

> 交互视觉方向已在高保真可交互原型（v2 探索式工作台）中验证确认，M2.5 将据此固化精确尺寸、间距与深浅主题对比度作为 M3/M4 视觉验收基准。

### 6.1 四维入口与 `MainMode::Wiki` 影响面

新增 `MainMode::Wiki` 及探索入口时，需同步更新以下位置：

- `src/main.rs`：`MainMode` 枚举、`ContextNavigatorPreferences::is_visible` / `toggle`、`render` 主分支、`set_main_mode`（进入 Wiki 时触发加载与标脏，切离 Browse 时统一清除 `return_mode`）；
- `src/chrome_view.rs`：`navigator_mode_entries`、`navigator_mode_label`、`context_navigator_supported_mode`（Wiki 自带双视角左栏，不展开全局分支 Context Navigator，保留左侧 48px 窄条）；存在 `Direct`/`Indirect` 过期模块页时显示克制状态点；
- `src/code_palette_view/`：`Ctrl+P` 命令面板接入「Code Wiki」模式与全维分组搜索结果（符号直达 Symbol Wiki Lens、章节直达模块页）；
- `src/browse_view.rs`：分支浏览顶栏与文件符号列表提供「在 Wiki 中解读」反查入口，带着当前文件/符号身份直接切入 `MainMode::Wiki`；
- `src/tests/main.rs` 与 `src/tests/chrome_view.rs`：同步更新模式枚举与导航单测。

### 6.2 三栏舒适阅读工作台布局

视觉表面、圆角与控件高度严格对齐 `src/ui/theme.rs` 与现有壳层（24px 窗口圆角、60px 顶栏、48px 导航窄条、10px 面板圆角）：

- **顶部搜索与操作条**：
  - 左侧：基准快照标签（`<branch> @ <short_oid>`）+ 覆盖率说明；内置显著的**全维快速搜索栏**（点击或按 `Ctrl+P` 实时分组搜类/方法/Wiki/文件）；条件展示切分支横幅 / 结构漂移提示 / 语言不一致提示。
  - 右侧：主操作按钮（「生成全部」或「更新过期页(N)」，批量运行中切为「取消」+ 进度计数）、次操作菜单（「重新规划大纲」「清除本仓库 Wiki 数据」）。
- **左栏（双视角导航，`~250px`）**：
  - 顶部 Segmented Tab 切换 **「架构目录」↔「类与方法」** + 栏内快速过滤触发条；
  - 「架构目录」视角：支持「全部 / 仅看过期(N)」筛选（含 `Direct`、`Indirect`、`BaseUnavailable`，不含 `Touched`），每项显示文件/符号计数与清晰状态徽标；
  - 「类与方法」视角：按源码文件分组展开 `Struct` / `Class` / `Trait` / `Function` / `Method` 列表（带类型色标与已缓存 `AI` 微标），点击任意项直接进入 Symbol Wiki Lens。
- **中栏（主阅读画布，固定滚动句柄 `wiki-content-scroll`）**：
  - **阅读节奏与层次**：主内容区限制舒适行宽（如 `max_w ~ 760px` 居中）、正文字号与行高放宽（`13px / 1.7`），段落与标题留足呼吸间距；
  - **模块文档视图**：
    - **Hero 渐变速览头**：页面分类标签、大标题（`18~20px` 粗体）、一句话 TL;DR、核心文件/符号数与下游模块跳转芯片、操作按钮（增量更新 / 复制 Markdown / 完全重写）；
    - **Callout 约束警示卡**（左侧主题/信息色竖条）打破纯文字疲劳；
    - **结构化模块依赖区（替代 Mermaid）** 与 **GFM 表格**；
    - **页尾「源码证据（Verified Sources）」**：标准 Kit Button 卡片，支持键盘完整操作。
  - **类/方法聚焦视图（Symbol Wiki Lens）**：
    - 顶部面包屑（`项目总览 / 所属模块 / 符号名`）+ 「打开源码 :L行号」+ 「AI 深度解读此符号」；
    - Hero 身份签名卡（类型色标 + 文件行号 + 0 Token 徽标 + docstring + 完整签名代码块）；
    - AI 深度解读卡（未生成时为轻量引导条；生成后带左侧主题色条展示设计意图与防回归约束，缓存复用）；
    - **交互式调用拓扑泳道**（左「被谁调用」→ 中「当前焦点符号」→ 右「调用了谁」，点击任意节点连续下钻漫游）；
    - 成员方法表格（点击某方法直接下钻看单方法聚焦页）；
    - 所属模块文档摘录卡（一键跳回完整模块文档）。
  - **未授权外发 / 未配 AI 态**：首次进入展示 0 Token 模块骨架与一次性轻确认卡，且**始终允许自由使用搜索与 0 Token Symbol Wiki Lens**。
- **右栏（轻量化阅读锚点栏，`~210px`，仅宽窗显示）**：
  - 模块文档态：上区为 **「本页目录（On This Page TOC）」**（点击滚动至对应小节），下区为 **「本页核心类/方法」** 卡片列表（点击直接切入 Symbol Wiki Lens）；
  - Symbol Lens 态：可隐藏右栏把空间让给 3 列调用链泳道，保持画布舒展。
- **窄窗响应式**：
  - 逻辑宽度低于宽窗阈值时自动收起右侧 TOC 栏，并将左栏与中栏合并为顶部的 **「目录 / 符号树」↔「文档」** 分段切换；宽表格提供横向滚动，次要按钮收入溢出菜单，保证中英文零裁切。

### 6.3 `markdown_view.rs` 扩展设计

- **开启 GFM 表格**：`parse_markdown_blocks` 开启 `Options::ENABLE_TABLES`，`MdBlock` 新增 `Table { alignments, headers, rows }`，渲染层用 GPUI `div` 网格 + 表头底色 + 细边框 + 单元格内联样式与链接 + 超宽横向滚动。
- **Heading 锚点与 Callout 观感**：解析 `MdBlock::Heading` 时记录稳定锚点索引，暴露纯函数提取页面 TOC 清单供右栏渲染与点击定位；强化 `MdBlock::Quote` 的左侧色条与浅底色层次，用于渲染架构约束 Callout。
- **链接与解析缓存**：
  - `MdInlineSpan` 增加 `pub link: Option<String>` 并纳入 `style_key()`；
  - 暴露 `render_markdown_blocks(blocks, on_link)`，由 `WikiTabState` 按 `(target_id, content_hash)` 缓存 `Arc<Vec<MdBlock>>`，消除每帧重解析；原有 `render_markdown(source)` 签名与行为不变。
  - 正文链接优先采用 `gpui-pre 0.3.5` 的 `InteractiveText::on_click(ranges)` + `tooltip`；流式预览态传入 `on_link = None` 禁用点击，重生成期间保留旧正文可读。

### 6.4 双向跳转闭环细节（方案 A + 代码反查）

#### 方向一：Wiki → 代码（方案 A 源码跳转）

1. **解析跳转目标**：
   - `klado-src://`（正文与页尾证据）以及 Symbol Lens 顶部的「打开源码」均解析为 `WikiJumpTarget { commit_oid, display_name: format!("{} @ {}（Wiki 快照）", branch, short_oid), path, lines }`；
   - 页面或符号处于 `BaseUnavailable` 时禁用跳转并提示原因。
2. **定向进入 `MainMode::Browse`（允许覆盖旧会话）**：
   - 在 `BrowseState` 增加 `return_mode: Option<MainMode>`、`pending_file: Option<PathBuf>`、`pending_highlight_lines: Option<RangeInclusive<usize>>`、`highlight_lines: Option<RangeInclusive<usize>>`；
   - 允许覆盖当前 tab 原有 `BrowseState`（同 `commit_oid` 且 `Tree` 模式直接复用文件树），强制 `list_mode = BrowseListMode::Tree` 与 `view_mode = BrowseViewMode::Content`；
   - 自动展开父目录、选中文件，内容加载完成后调用 `scroll_to_item(start_row_0based, ScrollStrategy::Center)` 居中定位并高亮目标行区间（手动切文件时清空高亮）。
3. **无损返回 Wiki**：
   - `browse.return_mode == Some(MainMode::Wiki)` 时，浏览页顶栏左侧优先显示 **「返回 Wiki」** 按钮；点击直接切回 `MainMode::Wiki` 并清除 `return_mode`，**精准保留当前是在模块页还是 Symbol Lens、以及 `wiki-content-scroll` 滚动位置**；
   - 通过导航窄条切至其他模式时由 `set_main_mode` 统一清除 `return_mode`。

#### 方向二：代码 → Wiki（Bottom-Up 反查）

- 在 `MainMode::Browse`（后续可扩展至工作区 Diff）浏览任意源码文件时：
  - 顶栏提供 **「在 Wiki 中解读」** 入口（命中当前聚焦符号时直达该符号的 Symbol Wiki Lens；未选特定符号时按文件反查所属模块文档或文件首符号）；
  - 同步展示文件内符号快捷列表（从快照索引读取，0 Token），点击某类/方法旁的「Wiki →」直接切入其 Symbol Wiki Lens，实现与代码阅读无缝衔接。

### 6.5 键盘可访问性与 i18n

- **键盘等价路径**：因 `gpui-pre 0.3.5` 的 `InteractiveText` 不支持 Tab 聚焦，明确分工：正文内联链接作为鼠标快捷通道；**页尾「源码证据」、模块依赖芯片、调用链泳道节点与右侧核心符号卡片全部使用 Kit Button**，完整支持 Tab/Shift+Tab、Enter/Space 与中英文可访问标签。
- **国际化**：新增 `src/ui_resources/wiki_view_messages.rs` 与领域错误消息资源，所有 UI 文案、空状态、禁用原因、横幅、弹窗、tooltip 与可访问标签均同步提供简体中文与英文，禁止硬编码。

---

## 7. 隐私、安全与成本控制

1. **首次外发源码轻确认**：
   - 进入 Wiki 仅运行本地 0 Token 索引、聚类、全维搜索与 Symbol Wiki Lens；首次触发任何外部 AI 请求（大纲+总览，或单符号 AI 深度解读）前须经用户一次轻确认，结果持久化至 `wiki_state.ai_authorized`。
2. **敏感文件拒读清单（硬守卫）**：
   - 在共享 `commit_tools.rs`（`read_lines` / `search_code`）与 `citations.rs` 中统一内置拒读规则（不依赖 `.gitignore`）：
     - 环境变量与密钥文件：`.env`、`.env.*`（放行 `.env.example` / `.env.sample` / `.env.template`）、`*.pem`、`*.key`、`*.p12`、`*.pfx`、`*.jks`、`*.keystore`、`id_rsa*`、`id_ed25519*`、`*.kdbx`；
     - 凭据与令牌文件：`*credentials*`、`*secret*`、`.npmrc`、`.pypirc`、`.netrc`、`*service-account*.json`。
3. **透明成本预估（无 `usage` 字段下的兜底）**：
   - 因 `ChatClient` 当前不解析模型返回的 token `usage`，所有成本保护基于确定性字符与轮次上限；
   - 点击「生成全部」或「批量更新过期页」前弹出轻量确认框，明确展示待生成页数、单页最坏上限（12 轮 / 80K 工具上下文）与随时可取消保留已完成页的说明；单符号 AI 深度解读明确标注紧预算（最多 4 轮 / 24K 上下文）。

---

## 8. 实施里程碑、测试与验收矩阵

### 8.1 分阶段里程碑

| 阶段 | 交付内容 | 核心验收标准 |
| --- | --- | --- |
| **M1：领域底座、Symbol Lens 数据层与快照 GC** | `src/wiki/{mod,cluster,symbol_lens,citations,staleness,store}.rs`（含 `wiki_symbol_notes`、`wiki_pages_fts`）、快照通用文案与 GC、`src/tests/wiki/`（经 `#[path]` 挂载） | 临时 Git 仓库 + 真实快照单测全绿：聚类确定性与测试/vendor 过滤、`MAX_INDEX_FILES` 降级、0 Token Symbol Lens 组装与全维分组搜索、引文编码/行号口径/敏感拒读/原文区间降级、hunk 重叠与 base 快照 1 跳标脏、符号笔记懒标脏、不可达提交与防碰撞校验、快照 GC 保护集 |
| **M2：共享 Agent 循环与生成引擎** | 抽离 `src/ai/agent_loop.rs` & `commit_tools.rs`、实现 `src/wiki/{prompt,agent}.rs`（含单符号 4 轮微解读）、新增 `TaskKind::Wiki` 池 | **AI 评审回归测试全绿**（预算触顶、重试退避、`tool_call_id` 配对与取消）；Mock HTTP 测试覆盖大纲容错 JSON 重试、总览独立术语表（含失败降级）、全站语言锁定、单页与单符号紧预算、增量修补、429 退避与连续失败暂停 |
| **M2.5：视觉规格定稿（基于 v2 原型）** | 以 v2 可交互原型为基线，固化三栏尺寸、Hero/Callout/GFM 表格/调用泳道样式、深浅色对比度与窄窗断点规格并签收 | 视觉规范清晰落定，作为 M3/M4 实机验收基准 |
| **M3：Markdown 扩展与探索式 Wiki UI 闭环** | `markdown_view.rs`（GFM 表格 + 链接 + TOC 锚点 + 缓存）、`MainMode::Wiki`、`src/wiki_view.rs`（左双视角 + 中模块/Symbol Lens + 右 TOC/符号速查）、顶栏与 `Ctrl+P` 全维搜索、进程级任务注册表、双语 i18n | 首次骨架 + 轻确认 + 总览自动生成、按需单页与批量队列、0 Token 任意类/方法漫游与按需 AI 深度解读、关闭页签重开挂接进度、切分支横幅、复制 Markdown、清除数据；`cargo check --all-targets` & `cargo build --release` 零错误零警告 |
| **M4：双向跳转、实机验收与边界同步** | `BrowseState` 行高亮/居中滚动/`return_mode` 无损返回 + 「代码 → Wiki」反查入口、实机 UI 验收、更新 `AGENTS.md` §4 架构边界表 | 「模块 ↔ 符号聚焦 ↔ 分支浏览源码行」双向无损穿梭、高亮居中准确；完成深浅主题、中英文、窄窗与 DPI 实机验收并记录证据 |

### 8.2 构建与验收矩阵

- **必备命令检查**：
  - `cargo check --all-targets`
  - `cargo test --lib --bin klado --quiet`
  - `cargo build --release`（默认 `target/release`，零错误零警告）
  - `git diff --check`
- **UI 实机验收重点（不可仅以单测替代）**：
  - 深浅主题下的 Hero 速览带、Callout、GFM 表格、调用链泳道、符号类型色标、分支浏览高亮行与过期徽标对比度；
  - 简体中文与英文切换（英文长文案在顶栏、双视角 Tab、Symbol Lens 工具条与窄窗下无裁切溢出）；
  - 键盘导航（全维搜索框、页尾源码证据、调用链泳道与右侧符号卡片 Tab/Enter/Space 完整可达、模态 Esc 隔离）；
  - 后台生成期间关闭页签重开、切换仓库、切回工作区再返回 Wiki 的进度挂载与状态一致性；
  - 「搜索/代码反查 → Symbol Wiki Lens → 连续点击调用链下钻 → 打开源码高亮行 → 返回 Wiki」完整探索链路无损往返。

---

## 9. 后续演进预留（MVP 之后）

- **MCP 生态暴露**：在 `src/code_index/mcp.rs` 增加只读读取 `wiki.db` 的 `get_wiki_outline`、`read_wiki_page`、`read_symbol_note`、`search_wiki`。
- **反哺 AI 代码评审**：在 `review_agent.rs` 增加按需工具 `read_module_wiki`，利用 `wiki_page_deps` 反查改动文件所属模块文档。
- **工作区 Diff 反查扩展**：将分支浏览中的「在 Wiki 中解读」反查入口延伸至工作区变更 Diff、历史提交与追溯（Blame）视图。
- **导出与高亮增强**：为 `markdown_view.rs` 围栏代码块接入 `syntect` 高亮；提供「导出为 Markdown 目录」（自动把内部锚点转为相对路径，并将模块依赖卡片导出为标准 Mermaid 代码块）；为超大 Monorepo 增加「按子目录范围生成」能力。
