//! 工作流模板可视化创建/编辑器。
//!
//! 架构分两层：
//! - **纯数据层**（无 GPUI 依赖，可单测）：`WorkflowEditorData` 持有字符串/布尔
//!   形态的编辑数据，`build_workflow_definition` / `workflow_editor_file_name` /
//!   `workflow_step_draft_summary`、反映射 `workflow_editor_data_from_definition`
//!   与预设构造都在这层。
//! - **UI 状态层**：`WorkflowEditorState` 包一层文本框（`TextFieldState` 需要
//!   GPUI Context 构造，无法进纯数据层），经 `sync_from_fields` 回写纯数据层。
//!
//! 小白化设计：步骤类型下拉按「常用 6 种在前、高级 5 种在后」排序；空步骤
//! 列表时展示预设模板卡片一键载入；inputs / vars 收进「高级」折叠区；每个
//! 参数字段带中文说明与 placeholder。文本槽跨步骤类型复用（如 checkout 切到
//! merge 时分支名保留），避免小白误切类型清空已填内容。
//!
//! 编辑已有模板（v2）：模板列表右键「编辑此模板 / 复制为副本」。原文件含
//! JSON5 注释时先弹确认（序列化保存会丢失注释与排版），副本不弹确认——
//! 原文件不动，强制另存新文件名。

#[path = "workflow_editor_resources.rs"]
mod messages;

use std::fs;
use std::path::{Path, PathBuf};

mod v2;
mod document;
mod visual;
mod inputs;

use gpui::{Context, IntoElement, Window, div, prelude::*, px};
use khaslana::{
    RemoteBranchGuardAction, WorkflowDefinition, WorkflowInputDefinition, WorkflowInputKind, WorkflowInputOption, WorkflowStep,
    parse_workflow_json5,
};

use crate::{
    FieldId, RepositoryView, TextFieldState,
    ui::components::{dialog_actions, dialog_panel_size, glass_menu, section_title},
    ui::theme::{self as ui_theme, rgb},
    ui_helpers::{ScrollbarMode, menu_separator, placeholder_row, scrollable_frame_when},
    workflow_view::workflow_templates_dir,
};

// ---------------------------------------------------------------------------
// 纯数据层
// ---------------------------------------------------------------------------

/// 编辑器文本字段的可寻址标识：由 `field` / `field_mut` / `focused_field`
/// 据此路由到 `WorkflowEditorState` 内的具体输入框。动态索引字段（步骤
/// 参数/输入变量/自定义变量）不进 `DEDICATED_FIELDS`（那份表只放静态字段）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkflowEditorFieldId {
    /// 模板显示名。
    Name,
    /// 保存文件名（不含扩展名）。
    FileName,
    /// 第 N 个步骤的某个文本参数槽。
    StepParam { step: usize, slot: WorkflowStepSlot },
    /// 第 N 个输入变量的某一部分。
    InputPart {
        index: usize,
        part: WorkflowInputPart,
    },
    /// 第 N 个自定义变量的键或值。
    VarPart { index: usize, key: bool },
    /// AI 功能需求描述输入框（多行）。
    AiDescription,
    /// 添加步骤选择器的搜索框。
    PickerSearch,
}

/// 输入变量编辑行的子字段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkflowInputPart {
    /// 变量名（inputs 的 key）。
    Key,
    /// 显示名（label）。
    Label,
    /// 说明文字（description，运行页输入框下方展示）。
    Description,
    /// 默认值（default）。
    Default,
    OptionLabel(usize),
    OptionValue(usize),
}

/// 步骤文本参数槽。槽跨步骤类型复用：切换步骤类型时同槽位值保留。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WorkflowStepSlot {
    StepId,
    Uses,
    Arguments,
    SaveAs,
    Server,
    Tool,
    ToolArguments,
    Script,
    JsInput,
    Skill,
    Task,
    Tools,
    /// checkout / merge / assertBranch / push 的目标分支。
    Branch,
    /// fetch / pull / push / guardRemoteBranch 的远端名。
    Remote,
    /// createBranch 的新分支名。
    Name,
    /// createBranch 的起点。
    From,
    /// filterBranches 的输出变量名。
    Output,
    /// filterBranches 的正则。
    Pattern,
    /// filterBranches 的日期格式。
    DateFormat,
    /// filterBranches 的日期捕获组名。
    DateGroup,
    /// filterBranches 的月数阈值（字符串形态，与领域层一致）。
    OlderThanMonths,
    /// deleteBranches 的分支列表。
    Branches,
}

impl WorkflowStepSlot {
    /// 槽的中文显示名（表单 label）。
    pub(crate) fn label(self) -> &'static str {
        khaslana::ui_i18n::text(self.label_message())
    }

    pub(crate) fn label_message(self) -> khaslana::ui_i18n::UiMessage {
        match self {
            Self::StepId => messages::STEP_ID,
            Self::Uses => messages::ACTION_NAME,
            Self::Arguments => messages::ADVANCED_ARGUMENTS_JSON5_OBJECT,
            Self::SaveAs => messages::OUTPUT_VARIABLE_OPTIONAL,
            Self::Server => messages::MCP_SERVER,
            Self::Tool => messages::TOOL_NAME,
            Self::ToolArguments => messages::TOOL_ARGUMENTS_JSON5_OBJECT,
            Self::Script => messages::JAVASCRIPT_SCRIPT,
            Self::JsInput => messages::SCRIPT_INPUT_JSON5,
            Self::Skill => messages::SKILL_NAME,
            Self::Task => messages::TASK_DESCRIPTION,
            Self::Tools => messages::ALLOWED_TOOLS_JSON5_ARRAY,
            Self::Branch => messages::BRANCH,
            Self::Remote => messages::REMOTE_LEAVE_BLANK_FOR_DEFAULT,
            Self::Name => messages::NEW_BRANCH_NAME,
            Self::From => messages::STARTING_POINT_LEAVE_BLANK_FOR_HEAD,
            Self::Output => messages::OUTPUT_VARIABLE_NAME,
            Self::Pattern => messages::BRANCH_NAME_REGEX_WITH_DATE_CAPTURE_GROUP,
            Self::DateFormat => messages::DATE_FORMAT,
            Self::DateGroup => messages::DATE_CAPTURE_GROUP_NAME,
            Self::OlderThanMonths => messages::AGE_THRESHOLD_IN_MONTHS,
            Self::Branches => messages::BRANCH_LIST_ONE_PER_LINE_OR,
        }
    }

    /// 槽的 placeholder 示例。
    pub(crate) fn placeholder(self) -> khaslana::ui_i18n::UiMessage {
        match self {
            Self::StepId => messages::E_G_BROWSER_STEP,
            Self::Uses => messages::E_G_JS_RUN_SKILL_RUN,
            Self::Arguments => messages::PLACEHOLDER_OBJECT,
            Self::SaveAs => messages::E_G_BROWSERRESULT,
            Self::Server => messages::E_G_BROWSER_EDGE,
            Self::Tool => messages::E_G_BROWSER_TYPE,
            Self::ToolArguments => messages::PLACEHOLDER_OBJECT,
            Self::Script => messages::PLACEHOLDER_SCRIPT,
            Self::JsInput => messages::PLACEHOLDER_OBJECT,
            Self::Skill => messages::INSTALLED_SKILL_NAME,
            Self::Task => messages::DESCRIBE_THE_TASK_REFERENCES_ARE_SUPPORTED,
            Self::Tools => messages::E_G,
            Self::Branch => messages::E_G_MASTER,
            Self::Remote => messages::E_G_ORIGIN,
            Self::Name => messages::E_G_FEATURE_LOGIN,
            Self::From => messages::E_G_MASTER,
            Self::Output => messages::E_G_STALE,
            Self::Pattern => messages::PLACEHOLDER_PATTERN,
            Self::DateFormat => messages::PLACEHOLDER_DATE_FORMAT,
            Self::DateGroup => messages::PLACEHOLDER_DATE_GROUP,
            Self::OlderThanMonths => messages::E_G_2,
            Self::Branches => messages::E_G_3,
        }
    }
}

/// 步骤类型元数据：`op_name` 与 `WorkflowStep` 的 serde tag 一致；
/// `all()` 的顺序即下拉展示顺序（常用 6 种在前、高级 5 种在后）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkflowStepKind {
    Invoke,
    Checkout,
    Fetch,
    Pull,
    CreateBranch,
    Merge,
    Push,
    GuardRemoteBranch,
    EnsureClean,
    AssertBranch,
    FilterBranches,
    DeleteBranches,
}

impl WorkflowStepKind {
    /// 步骤类型的 serde tag（与 `WorkflowStep` 的 op 值一致）。
    pub(crate) fn op_name(self) -> &'static str {
        match self {
            Self::Invoke => "invoke",
            Self::Checkout => "checkout",
            Self::Fetch => "fetch",
            Self::Pull => "pull",
            Self::CreateBranch => "createBranch",
            Self::Merge => "merge",
            Self::Push => "push",
            Self::GuardRemoteBranch => "guardRemoteBranch",
            Self::EnsureClean => "ensureClean",
            Self::AssertBranch => "assertBranch",
            Self::FilterBranches => "filterBranches",
            Self::DeleteBranches => "deleteBranches",
        }
    }

    /// 由 op 名反查步骤类型。
    pub(crate) fn from_op_name(op: &str) -> Option<Self> {
        if op == "invoke" { return Some(Self::Invoke); }
        Self::all().into_iter().find(|kind| kind.op_name() == op)
    }

    /// 步骤类型的中文显示名。
    pub(crate) fn display_name(self) -> &'static str {
        khaslana::ui_i18n::text(self.display_name_message())
    }

    pub(crate) fn display_name_message(self) -> khaslana::ui_i18n::UiMessage {
        match self {
            Self::Invoke => messages::EXTENSION_ACTION,
            Self::Checkout => messages::SWITCH_BRANCH,
            Self::Fetch => messages::FETCH,
            Self::Pull => messages::PULL,
            Self::CreateBranch => messages::CREATE_BRANCH,
            Self::Merge => messages::MERGE_BRANCH,
            Self::Push => messages::PUSH,
            Self::GuardRemoteBranch => messages::CHECK_REMOTE_BRANCH,
            Self::EnsureClean => messages::ENSURE_CLEAN_WORKING_TREE,
            Self::AssertBranch => messages::ASSERT_CURRENT_BRANCH,
            Self::FilterBranches => messages::FILTER_LOCAL_BRANCHES,
            Self::DeleteBranches => messages::DELETE_LOCAL_BRANCHES,
        }
    }

    /// 简短说明（类型下拉/参数区的辅助文案）。
    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Invoke => khaslana::ui_i18n::text(messages::INVOKE_MCP_JAVASCRIPT_SKILL_OR_A_REGISTERED_ACTION),
            Self::Checkout => khaslana::ui_i18n::text(messages::SWITCH_TO_THE_SPECIFIED_LOCAL_BRANCH),
            Self::Fetch => khaslana::ui_i18n::text(messages::FETCH_REMOTE_REFERENCES_WITHOUT_MERGING),
            Self::Pull => khaslana::ui_i18n::text(messages::PULL_AND_MERGE_REMOTE_UPDATES_FOR_THE_CURRENT_BRANCH),
            Self::CreateBranch => khaslana::ui_i18n::text(messages::CREATE_A_BRANCH_FROM_A_STARTING_POINT_AND_OPTIONALLY_SWITCH),
            Self::Merge => khaslana::ui_i18n::text(messages::MERGE_THE_SPECIFIED_BRANCH_INTO_THE_CURRENT_BRANCH),
            Self::Push => khaslana::ui_i18n::text(messages::PUSH_THE_CURRENT_BRANCH_TO_THE_REMOTE),
            Self::GuardRemoteBranch => khaslana::ui_i18n::text(messages::CONTINUE_OR_STOP_DEPENDING_ON_WHETHER_A_REMOTE_BRANCH_EXISTS),
            Self::EnsureClean => khaslana::ui_i18n::text(messages::STOP_IF_THE_WORKING_TREE_HAS_UNCOMMITTED_CHANGES),
            Self::AssertBranch => khaslana::ui_i18n::text(messages::STOP_WITH_AN_ERROR_IF_THE_CURRENT_BRANCH_DIFFERS_FROM),
            Self::FilterBranches => khaslana::ui_i18n::text(messages::FILTER_LOCAL_BRANCHES_BY_REGEX_AND_OUTPUT_AN_ARRAY_VARIABLE),
            Self::DeleteBranches => khaslana::ui_i18n::text(messages::DELETE_A_BATCH_OF_LOCAL_BRANCHES_DRY_RUN_SUPPORTED),
        }
    }

    /// 「常用」分组的步骤数（`all()` 前 N 个），下拉菜单据此分组展示。
    pub(crate) const COMMON_COUNT: usize = 6;

    /// 该步骤类型在表单中出现的文本槽（顺序即渲染顺序）。
    pub(crate) fn slots(self) -> &'static [WorkflowStepSlot] {
        match self {
            Self::Invoke => v2::INVOKE_SLOTS,
            Self::Checkout => &[WorkflowStepSlot::Branch],
            Self::Fetch => &[WorkflowStepSlot::Remote],
            Self::Pull => &[WorkflowStepSlot::Remote],
            Self::CreateBranch => &[WorkflowStepSlot::Name, WorkflowStepSlot::From],
            Self::Merge => &[WorkflowStepSlot::Branch],
            Self::Push => &[WorkflowStepSlot::Branch, WorkflowStepSlot::Remote],
            Self::GuardRemoteBranch => &[WorkflowStepSlot::Branch, WorkflowStepSlot::Remote],
            Self::EnsureClean => &[],
            Self::AssertBranch => &[WorkflowStepSlot::Branch],
            Self::FilterBranches => &[
                WorkflowStepSlot::Output,
                WorkflowStepSlot::Pattern,
                WorkflowStepSlot::DateFormat,
                WorkflowStepSlot::DateGroup,
                WorkflowStepSlot::OlderThanMonths,
            ],
            Self::DeleteBranches => &[WorkflowStepSlot::Branches],
        }
    }

    /// 全部步骤类型，按「常用在前、高级在后」排序（下拉顺序）。
    pub(crate) fn all() -> [Self; 11] {
        [
            Self::Checkout,
            Self::Fetch,
            Self::Pull,
            Self::CreateBranch,
            Self::Merge,
            Self::Push,
            Self::GuardRemoteBranch,
            Self::EnsureClean,
            Self::AssertBranch,
            Self::FilterBranches,
            Self::DeleteBranches,
        ]
    }

    /// 某槽在该步骤类型下是否必填（保存校验与红点标记共用）。
    pub(crate) fn slot_required(self, slot: WorkflowStepSlot) -> bool {
        match self {
            Self::Invoke => matches!(slot, WorkflowStepSlot::StepId | WorkflowStepSlot::Uses),
            Self::Checkout => slot == WorkflowStepSlot::Branch,
            Self::Fetch => false,
            Self::Pull => false,
            Self::CreateBranch => slot == WorkflowStepSlot::Name,
            Self::Merge => slot == WorkflowStepSlot::Branch,
            Self::Push => false,
            Self::GuardRemoteBranch => slot == WorkflowStepSlot::Branch,
            Self::EnsureClean => false,
            Self::AssertBranch => slot == WorkflowStepSlot::Branch,
            Self::FilterBranches => matches!(
                slot,
                WorkflowStepSlot::Output
                    | WorkflowStepSlot::Pattern
                    | WorkflowStepSlot::OlderThanMonths
            ),
            Self::DeleteBranches => slot == WorkflowStepSlot::Branches,
        }
    }
}

/// 步骤布尔参数标识（交互层用，对应 `WorkflowEditorStepData` 的开关字段）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkflowStepFlag {
    CreateCheckout,
    PushSetUpstream,
    GuardFetch,
    FilterSkipCurrent,
    DeleteDryRun,
    DeleteSkipCurrent,
}

/// 单个步骤的编辑数据：类型 + 文本槽值 + 布尔/枚举参数。
#[derive(Clone, Debug)]
pub(crate) struct WorkflowEditorStepData {
    pub(crate) invoke: v2::InvokeEditorData,
    pub(crate) kind: WorkflowStepKind,
    pub(crate) branch: String,
    pub(crate) remote: String,
    pub(crate) name: String,
    pub(crate) from: String,
    pub(crate) output: String,
    pub(crate) pattern: String,
    pub(crate) date_format: String,
    pub(crate) date_group: String,
    pub(crate) older_than_months: String,
    pub(crate) branches: String,
    /// createBranch 的创建后切换。
    pub(crate) checkout: bool,
    /// push 的建立上游跟踪。
    pub(crate) set_upstream: bool,
    /// guardRemoteBranch 的先 fetch 刷新。
    pub(crate) guard_fetch: bool,
    /// guardRemoteBranch 的远端分支存在时策略。
    pub(crate) on_exists: RemoteBranchGuardAction,
    /// guardRemoteBranch 的远端分支缺失时策略。
    pub(crate) on_missing: RemoteBranchGuardAction,
    /// filterBranches 的排除当前分支。
    pub(crate) filter_skip_current: bool,
    /// deleteBranches 的试运行。
    pub(crate) delete_dry_run: bool,
    /// deleteBranches 的跳过当前分支。
    pub(crate) delete_skip_current: bool,
}

impl WorkflowEditorStepData {
    /// 按类型创建默认步骤，高级步骤的字段给出贴近直觉的初值。
    pub(crate) fn new(kind: WorkflowStepKind) -> Self {
        Self {
            invoke: v2::InvokeEditorData::default(),
            kind,
            branch: String::new(),
            remote: String::new(),
            name: String::new(),
            from: String::new(),
            output: "stale".to_string(),
            pattern: String::new(),
            date_format: "%Y%m%d".to_string(),
            date_group: "date".to_string(),
            older_than_months: String::new(),
            branches: String::new(),
            checkout: true,
            set_upstream: true,
            guard_fetch: true,
            on_exists: RemoteBranchGuardAction::Fail,
            on_missing: RemoteBranchGuardAction::Continue,
            filter_skip_current: true,
            delete_dry_run: true,
            delete_skip_current: true,
        }
    }

    /// 读取文本槽的当前值。
    pub(crate) fn slot_value(&self, slot: WorkflowStepSlot) -> &str {
        match slot {
            WorkflowStepSlot::StepId | WorkflowStepSlot::Uses | WorkflowStepSlot::Arguments
            | WorkflowStepSlot::SaveAs | WorkflowStepSlot::Server | WorkflowStepSlot::Tool
            | WorkflowStepSlot::ToolArguments | WorkflowStepSlot::Script | WorkflowStepSlot::JsInput | WorkflowStepSlot::Skill
            | WorkflowStepSlot::Task | WorkflowStepSlot::Tools => self.invoke.value(slot),
            WorkflowStepSlot::Branch => &self.branch,
            WorkflowStepSlot::Remote => &self.remote,
            WorkflowStepSlot::Name => &self.name,
            WorkflowStepSlot::From => &self.from,
            WorkflowStepSlot::Output => &self.output,
            WorkflowStepSlot::Pattern => &self.pattern,
            WorkflowStepSlot::DateFormat => &self.date_format,
            WorkflowStepSlot::DateGroup => &self.date_group,
            WorkflowStepSlot::OlderThanMonths => &self.older_than_months,
            WorkflowStepSlot::Branches => &self.branches,
        }
    }

    /// 写入文本槽。
    pub(crate) fn set_slot_value(&mut self, slot: WorkflowStepSlot, value: String) {
        match slot {
            WorkflowStepSlot::StepId | WorkflowStepSlot::Uses | WorkflowStepSlot::Arguments
            | WorkflowStepSlot::SaveAs | WorkflowStepSlot::Server | WorkflowStepSlot::Tool
            | WorkflowStepSlot::ToolArguments | WorkflowStepSlot::Script | WorkflowStepSlot::JsInput | WorkflowStepSlot::Skill
            | WorkflowStepSlot::Task | WorkflowStepSlot::Tools => self.invoke.set(slot, value),
            WorkflowStepSlot::Branch => self.branch = value,
            WorkflowStepSlot::Remote => self.remote = value,
            WorkflowStepSlot::Name => self.name = value,
            WorkflowStepSlot::From => self.from = value,
            WorkflowStepSlot::Output => self.output = value,
            WorkflowStepSlot::Pattern => self.pattern = value,
            WorkflowStepSlot::DateFormat => self.date_format = value,
            WorkflowStepSlot::DateGroup => self.date_group = value,
            WorkflowStepSlot::OlderThanMonths => self.older_than_months = value,
            WorkflowStepSlot::Branches => self.branches = value,
        }
    }

    /// 由编辑数据构建领域步骤。调用方（`build_workflow_definition`）已先行
    /// 校验必填槽非空，此处空字符串按空串透传（可选字段会转为 None）。
    fn build_step(&self) -> WorkflowStep {
        let optional = |value: &str| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        match self.kind {
            WorkflowStepKind::Invoke => unreachable!("扩展动作由 V2 构建器校验"),
            WorkflowStepKind::Checkout => WorkflowStep::Checkout {
                branch: self.branch.trim().to_string(),
            },
            WorkflowStepKind::Fetch => WorkflowStep::Fetch {
                remote: optional(&self.remote),
            },
            WorkflowStepKind::Pull => WorkflowStep::Pull {
                remote: optional(&self.remote),
            },
            WorkflowStepKind::CreateBranch => WorkflowStep::CreateBranch {
                name: self.name.trim().to_string(),
                from: optional(&self.from),
                checkout: self.checkout,
            },
            WorkflowStepKind::Merge => WorkflowStep::Merge {
                branch: self.branch.trim().to_string(),
            },
            WorkflowStepKind::Push => WorkflowStep::Push {
                remote: optional(&self.remote),
                branch: optional(&self.branch),
                set_upstream: self.set_upstream,
            },
            WorkflowStepKind::GuardRemoteBranch => WorkflowStep::GuardRemoteBranch {
                remote: optional(&self.remote),
                branch: self.branch.trim().to_string(),
                fetch: self.guard_fetch,
                on_exists: self.on_exists,
                on_missing: self.on_missing,
            },
            WorkflowStepKind::EnsureClean => WorkflowStep::EnsureClean,
            WorkflowStepKind::AssertBranch => WorkflowStep::AssertBranch {
                branch: self.branch.trim().to_string(),
            },
            WorkflowStepKind::FilterBranches => WorkflowStep::FilterBranches {
                output: self.output.trim().to_string(),
                pattern: self.pattern.trim().to_string(),
                date_format: self.date_format.trim().to_string(),
                date_group: self.date_group.trim().to_string(),
                older_than_months: self.older_than_months.trim().to_string(),
                skip_current: self.filter_skip_current,
            },
            WorkflowStepKind::DeleteBranches => WorkflowStep::DeleteBranches {
                branches: self.branches.trim().to_string(),
                dry_run: self.delete_dry_run,
                skip_current: self.delete_skip_current,
            },
        }
    }
}

/// 输入变量编辑行数据。
#[derive(Clone, Debug)]
pub(crate) struct WorkflowEditorInputRowData {
    pub(crate) kind: WorkflowInputKind,
    pub(crate) options: Vec<WorkflowInputOption>,
    pub(crate) key: String,
    pub(crate) label: String,
    /// 运行页输入框下方的说明文字（领域层 `description` 字段）。
    pub(crate) description: String,
    pub(crate) default_value: String,
    pub(crate) required: bool,
}

/// 自定义变量编辑行数据。
#[derive(Clone, Debug)]
pub(crate) struct WorkflowEditorVarRowData {
    pub(crate) key: String,
    pub(crate) value: String,
}

/// 编辑器纯数据层（可单测）：所有编辑值以字符串/布尔形态持有。
#[derive(Clone, Debug)]
pub(crate) struct WorkflowEditorData {
    pub(crate) version: u32,
    pub(crate) name: String,
    pub(crate) file_name: String,
    pub(crate) require_clean_worktree: bool,
    pub(crate) steps: Vec<WorkflowEditorStepData>,
    /// 当前选中编辑的步骤下标（UI 层同步维护）。
    pub(crate) selected_step: usize,
    pub(crate) inputs: Vec<WorkflowEditorInputRowData>,
    pub(crate) vars: Vec<WorkflowEditorVarRowData>,
    /// 编辑器内错误提示（保存校验失败时显示，弹窗不关闭）。
    pub(crate) error: Option<String>,
    /// 编辑目标文件：None = 新建语义（写模板目录 + file_name）；
    /// Some = 编辑已有模板（文件名未变时原路径覆盖，改名后写新路径）。
    /// 「复制为副本」载入内容但置 None，强制另存新文件。
    pub(crate) editing_path: Option<std::path::PathBuf>,
}

impl Default for WorkflowEditorData {
    fn default() -> Self {
        Self {
            version: 1,
            name: String::new(),
            file_name: String::new(),
            require_clean_worktree: true,
            steps: Vec::new(),
            selected_step: 0,
            inputs: Vec::new(),
            vars: Vec::new(),
            error: None,
            editing_path: None,
        }
    }
}

/// inputs/vars 键的保留字前缀校验（与领域层 `validate_definition` 的内建命名空间一致）。
fn workflow_editor_key_reserved(key: &str) -> bool {
    key.starts_with("git.") || key.starts_with("run.") || key.starts_with("date:")
}

/// 轻量启发式扫描 JSON5 文本是否含注释（`//` 行注释或 `/* */` 块注释）。
/// 跳过字符串字面量（单引号/双引号 + 反斜杠转义），避免把 URL `https://`
/// 之类的内容误判为注释；字符串里写 `//` 造成的误报只会多弹一次
/// 「保存将丢失注释」确认，安全方向正确。纯函数，可单测。
pub(crate) fn workflow_content_has_comments(content: &str) -> bool {
    let bytes = content.as_bytes();
    let mut index = 0;
    // 字符串内状态：Some(引号字节) 表示当前在对应引号的字符串字面量里。
    let mut string_quote: Option<u8> = None;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(quote) = string_quote {
            if byte == b'\\' {
                // 转义序列跳过下一个字符（含转义引号）
                index += 2;
                continue;
            }
            if byte == quote {
                string_quote = None;
            }
            index += 1;
            continue;
        }
        match byte {
            b'"' | b'\'' => {
                string_quote = Some(byte);
                index += 1;
            }
            b'/' if index + 1 < bytes.len() && bytes[index + 1] == b'/' => return true,
            b'/' if index + 1 < bytes.len() && bytes[index + 1] == b'*' => return true,
            _ => index += 1,
        }
    }
    false
}

/// 由已解析的领域定义反向构建编辑器数据（编辑/复制入口）。
/// 11 种步骤逐字段回填：`Option<String>` 空值映射为空串，布尔/枚举直接透传；
/// inputs 含 description 完整往返。纯函数，可单测。
pub(crate) fn workflow_editor_data_from_definition(
    definition: &WorkflowDefinition,
    file_stem: &str,
) -> Result<WorkflowEditorData, String> {
    if !matches!(definition.version, 1 | 2) {
        return Err(khaslana::ui_i18n::encode(messages::THE_VISUAL_EDITOR_ONLY_SUPPORTS_V1_AND_V2_TEMPLATES, &[]));
    }
    let optional = |value: &Option<String>| value.clone().unwrap_or_default();
    let steps = definition
        .steps
        .iter()
        .map(|step| {
            let mut editor = WorkflowEditorStepData::new(
                WorkflowStepKind::from_op_name(step_op_name(step))
                    .unwrap_or(WorkflowStepKind::Checkout),
            );
            match step {
                WorkflowStep::Invoke { id, uses, arguments, save_as } => {
                    editor.kind = WorkflowStepKind::Invoke;
                    editor.invoke = v2::InvokeEditorData::from_step(id, uses, arguments, save_as);
                }
                WorkflowStep::Checkout { branch } => editor.branch = branch.clone(),
                WorkflowStep::Fetch { remote } => editor.remote = optional(remote),
                WorkflowStep::Pull { remote } => editor.remote = optional(remote),
                WorkflowStep::CreateBranch {
                    name,
                    from,
                    checkout,
                } => {
                    editor.name = name.clone();
                    editor.from = optional(from);
                    editor.checkout = *checkout;
                }
                WorkflowStep::Merge { branch } => editor.branch = branch.clone(),
                WorkflowStep::Push {
                    remote,
                    branch,
                    set_upstream,
                } => {
                    editor.remote = optional(remote);
                    editor.branch = optional(branch);
                    editor.set_upstream = *set_upstream;
                }
                WorkflowStep::GuardRemoteBranch {
                    remote,
                    branch,
                    fetch,
                    on_exists,
                    on_missing,
                } => {
                    editor.remote = optional(remote);
                    editor.branch = branch.clone();
                    editor.guard_fetch = *fetch;
                    editor.on_exists = *on_exists;
                    editor.on_missing = *on_missing;
                }
                WorkflowStep::EnsureClean => {}
                WorkflowStep::AssertBranch { branch } => editor.branch = branch.clone(),
                WorkflowStep::FilterBranches {
                    output,
                    pattern,
                    date_format,
                    date_group,
                    older_than_months,
                    skip_current,
                } => {
                    editor.output = output.clone();
                    editor.pattern = pattern.clone();
                    editor.date_format = date_format.clone();
                    editor.date_group = date_group.clone();
                    editor.older_than_months = older_than_months.clone();
                    editor.filter_skip_current = *skip_current;
                }
                WorkflowStep::DeleteBranches {
                    branches,
                    dry_run,
                    skip_current,
                } => {
                    editor.branches = branches.clone();
                    editor.delete_dry_run = *dry_run;
                    editor.delete_skip_current = *skip_current;
                }
            }
            Ok(editor)
        })
        .collect::<Result<Vec<_>, String>>()?;

    let inputs = definition
        .inputs
        .iter()
        .map(|(key, input)| WorkflowEditorInputRowData {
            kind: input.kind,
            options: input.options.clone(),
            key: key.clone(),
            label: optional(&input.label),
            description: optional(&input.description),
            default_value: optional(&input.default),
            required: input.required,
        })
        .collect();

    let vars = definition
        .vars
        .iter()
        .map(|(key, value)| WorkflowEditorVarRowData {
            key: key.clone(),
            value: value.clone(),
        })
        .collect();

    Ok(WorkflowEditorData {
        version: definition.version,
        name: definition.name.clone().unwrap_or_default(),
        file_name: file_stem.to_string(),
        require_clean_worktree: definition.defaults.require_clean_worktree,
        steps,
        selected_step: 0,
        inputs,
        vars,
        error: None,
        editing_path: None,
    })
}

/// 把 AI 生成的 JSON5 文本解析并回填到编辑器数据（AI 创建/编辑的落地步骤）。
///
/// - 先剥 AI 可能添加的 markdown 代码块围栏，再走标准解析 + 校验；
/// - 替换 name / require_clean_worktree / steps / inputs / vars；
/// - 保留调用方语义字段：`editing_path`、`error` 不动；`file_name` 仅在
///   原为空时按 AI 给的显示名推导；有 inputs/vars 时自动展开高级区，
///   方便用户检查 AI 写的变量。
/// - 解析/校验失败返回中文错误（含原始解析信息与重试引导）。
pub(crate) fn apply_ai_generated_to_editor_data(
    data: &mut WorkflowEditorData,
    json5_text: &str,
) -> Result<(), String> {
    let cleaned = khaslana::strip_code_fence(json5_text.trim());
    let definition = parse_workflow_json5(&cleaned)
        .map_err(|err| khaslana::ui_i18n::format(messages::AI_OUTPUT_IS_NOT_A_VALID_WORKFLOW_TEMPLATE_RETRY_OR, &[("err", &(err).to_string())]));

    let mut generated = match definition {
        Ok(definition) => {
            // file_name 已填则以它为准；为空时用 AI 给的显示名推导主干。
            let stem_hint = if data.file_name.trim().is_empty() {
                definition.name.clone().unwrap_or_default()
            } else {
                data.file_name.clone()
            };
            workflow_editor_data_from_definition(&definition, &stem_hint)?
        }
        Err(err) => return Err(err),
    };

    if data.version == 1 && generated.version == 2 {
        return Err(khaslana::ui_i18n::encode(messages::THE_CURRENT_TEMPLATE_IS_V1_CREATE_A_V2_TEMPLATE_TO, &[]));
    }
    generated.version = data.version;
    let file_name_empty = data.file_name.trim().is_empty();
    let editing_path = data.editing_path.clone();
    let error = data.error.take();

    *data = WorkflowEditorData {
        // AI 未提供名称时保留编辑器当前文件名（新建模式为空则由用户填写）。
        file_name: if file_name_empty && !generated.name.is_empty() {
            slug_from_display_name(&generated.name)
        } else {
            data.file_name.clone()
        },
        editing_path,
        error,
        ..generated
    };
    Ok(())
}

/// 由显示名推导保守的文件名主干：仅保留字母数字/连字符/下划线/中文，
/// 其余替换为连字符；结果可能仍不合法（如全符号），保存时由
/// `workflow_editor_file_name` 兜底校验。
fn slug_from_display_name(display_name: &str) -> String {
    let mut slug = display_name
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>();
    slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "ai-template".to_string()
    } else {
        slug
    }
}

/// 读取领域步骤的 serde op tag（反映射分发用，与 `WorkflowStepKind::op_name` 对应）。
fn step_op_name(step: &WorkflowStep) -> &'static str {
    match step {
        WorkflowStep::Invoke { .. } => "invoke",
        WorkflowStep::Checkout { .. } => "checkout",
        WorkflowStep::Fetch { .. } => "fetch",
        WorkflowStep::Pull { .. } => "pull",
        WorkflowStep::CreateBranch { .. } => "createBranch",
        WorkflowStep::Merge { .. } => "merge",
        WorkflowStep::Push { .. } => "push",
        WorkflowStep::GuardRemoteBranch { .. } => "guardRemoteBranch",
        WorkflowStep::EnsureClean => "ensureClean",
        WorkflowStep::AssertBranch { .. } => "assertBranch",
        WorkflowStep::FilterBranches { .. } => "filterBranches",
        WorkflowStep::DeleteBranches { .. } => "deleteBranches",
    }
}

/// 由编辑数据构建工作流定义，逐项给出中文校验错误。
/// 返回 `Err(中文错误)` 时调用方把错误展示在编辑器内且不关闭弹窗。
pub(crate) fn build_workflow_definition(
    data: &WorkflowEditorData,
) -> Result<WorkflowDefinition, String> {
    if data.steps.is_empty() {
        return Err(khaslana::ui_i18n::encode(messages::AT_LEAST_ONE_STEP_IS_REQUIRED, &[]));
    }
    let steps = data
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            for &slot in step.kind.slots() {
                if step.kind.slot_required(slot) && step.slot_value(slot).trim().is_empty() {
                    return Err(khaslana::ui_i18n::encode_with_messages(messages::STEP_IS_MISSING,
                        &[("index", &(index + 1).to_string())],
                        &[("kind", &khaslana::ui_i18n::encode(step.kind.display_name_message(), &[])),
                          ("slot", &khaslana::ui_i18n::encode(slot.label_message(), &[]))]));
                }
            }
            if step.kind == WorkflowStepKind::Invoke {
                if data.version != 2 {
                    return Err(khaslana::ui_i18n::encode(messages::EXTENSION_ACTIONS_REQUIRE_A_V2_TEMPLATE, &[]));
                }
                step.invoke.build().map_err(|error| khaslana::ui_i18n::encode_with_messages(messages::STEP, &[("arg0", &(index + 1).to_string())], &[("error", &error)]))
            } else {
                Ok(step.build_step())
            }
        })
        .collect::<Result<Vec<_>, String>>()?;

    let mut inputs = std::collections::BTreeMap::new();
    for (index, input) in data.inputs.iter().enumerate() {
        let key = input.key.trim();
        if key.is_empty() {
            return Err(khaslana::ui_i18n::encode(messages::INPUT_VARIABLE_HAS_NO_NAME, &[("arg0", &(index + 1).to_string())]));
        }
        if workflow_editor_key_reserved(key) {
            return Err(khaslana::ui_i18n::encode(messages::INPUT_VARIABLE_USES_A_RESERVED_PREFIX_GIT_RUN_DATE_CHOOSE, &[("key", key)]));
        }
        if inputs.contains_key(key) {
            return Err(khaslana::ui_i18n::encode(messages::DUPLICATE_INPUT_VARIABLE, &[("key", &(key).to_string())]));
        }
        let label = input.label.trim();
        let description = input.description.trim();
        let default = if input.kind == WorkflowInputKind::Textarea { input.default_value.as_str() } else { input.default_value.trim() };
        inputs.insert(
            key.to_string(),
            WorkflowInputDefinition {
                kind: input.kind,
                options: if input.kind == WorkflowInputKind::Select { input.options.clone() } else { Vec::new() },
                label: (!label.is_empty()).then(|| label.to_string()),
                description: (!description.is_empty()).then(|| description.to_string()),
                default: (!default.is_empty()).then(|| default.to_string()),
                required: input.required,
            },
        );
    }

    let mut vars = std::collections::BTreeMap::new();
    for (index, var) in data.vars.iter().enumerate() {
        let key = var.key.trim();
        if key.is_empty() {
            return Err(khaslana::ui_i18n::encode(messages::CUSTOM_VARIABLE_HAS_NO_NAME, &[("arg0", &(index + 1).to_string())]));
        }
        if workflow_editor_key_reserved(key) {
            return Err(khaslana::ui_i18n::encode(messages::CUSTOM_VARIABLE_USES_A_RESERVED_PREFIX_GIT_RUN_DATE_CHOOSE, &[("key", key)]));
        }
        if vars.contains_key(key) {
            return Err(khaslana::ui_i18n::encode(messages::DUPLICATE_CUSTOM_VARIABLE, &[("key", &(key).to_string())]));
        }
        vars.insert(key.to_string(), var.value.trim().to_string());
    }

    let name = data.name.trim();
    let definition = WorkflowDefinition {
        version: data.version,
        name: (!name.is_empty()).then(|| name.to_string()),
        defaults: khaslana::WorkflowDefaults {
            require_clean_worktree: data.require_clean_worktree,
        },
        inputs,
        vars,
        steps,
    };
    let serialized = json5::to_string(&definition).map_err(|error| error.to_string())?;
    parse_workflow_json5(&serialized).map_err(|error| error.to_string())?;
    if data.version == 2 {
        khaslana::workflow::extensions::WorkflowExternalGrant::for_definition(&definition)
            .map_err(|error| error.to_string())?;
    }
    Ok(definition)
}

/// 校验并规范化保存文件名：非空、无非法字符、与现有模板不重名。
/// 返回带 `.json5` 后缀的文件名。
pub(crate) fn workflow_editor_file_name(
    raw: &str,
    existing_templates: &[String],
) -> Result<String, String> {
    let stem = raw
        .trim()
        .trim_end_matches(".json5")
        .trim_end_matches(".jsonc")
        .trim();
    if stem.is_empty() {
        return Err(khaslana::ui_i18n::encode(messages::ENTER_A_TEMPLATE_FILE_NAME, &[]));
    }
    if stem.chars().count() > 80 {
        return Err(khaslana::ui_i18n::encode(messages::TEMPLATE_FILE_NAME_IS_TOO_LONG_MAXIMUM_CHARACTERS, &[]));
    }
    if let Some(bad) = stem.chars().find(|ch| {
        ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(khaslana::ui_i18n::encode(messages::FILE_NAME_CONTAINS_INVALID_CHARACTER, &[("bad", &(bad).to_string())]));
    }
    let file_name = format!("{stem}.json5");
    if existing_templates
        .iter()
        .any(|name| name.eq_ignore_ascii_case(&file_name))
    {
        return Err(khaslana::ui_i18n::encode(messages::TEMPLATE_FILE_ALREADY_EXISTS_CHOOSE_ANOTHER_NAME, &[("file_name", &(file_name).to_string())]));
    }
    Ok(file_name)
}

/// 编辑模式下决定写盘目标的纯函数（可单测）。
///
/// 按**文件主干**（忽略大小写）比较而非全名：原文件可能是 `.jsonc` 扩展名，
/// 而编辑器保存恒为 `.json5`，按全名比较会让 `.jsonc` 模板每次保存都被误判
/// 为「改名」从而多出一个新文件。主干相同 → 覆盖原路径（保留原扩展名）；
/// 主干不同（用户改名）→ 写新路径并返回旧路径供调用方删除（重命名语义，
/// 否则目录里会残留旧文件）。
pub(crate) fn workflow_editor_save_target(
    editing_path: Option<&Path>,
    new_file_name: &str,
) -> (PathBuf, Option<PathBuf>) {
    let Some(editing_path) = editing_path else {
        // 新建/副本：直接写模板目录 + 新名，无旧文件可删。
        return (PathBuf::from(new_file_name), None);
    };
    let old_stem = editing_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| stem.to_uppercase());
    let new_stem = PathBuf::from(new_file_name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| stem.to_uppercase());
    if old_stem.is_some() && old_stem == new_stem {
        // 未改名（含 .jsonc 等其它受支持扩展名）：原地覆盖。
        (editing_path.to_path_buf(), None)
    } else {
        // 改名：写到同目录新名，旧文件由调用方删除。
        let dir = editing_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        (dir.join(new_file_name), Some(editing_path.to_path_buf()))
    }
}

// ---------------------------------------------------------------------------
// 预设模板
// ---------------------------------------------------------------------------

/// 预设模板标识（点击卡片应用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkflowEditorPreset {
    /// 同步当前分支：拉取 + 推送。
    SyncCurrentBranch,
    /// 新建功能分支并推送（含 target 输入变量示范）。
    FeatureBranch,
    /// 合并分支并推送（含 source 输入变量）。
    MergeAndPush,
}

impl WorkflowEditorPreset {
    /// 预设卡片标题。
    fn title(self) -> &'static str {
        match self {
            Self::SyncCurrentBranch => khaslana::ui_i18n::text(messages::SYNC_CURRENT_BRANCH),
            Self::FeatureBranch => khaslana::ui_i18n::text(messages::CREATE_AND_PUSH_FEATURE_BRANCH),
            Self::MergeAndPush => khaslana::ui_i18n::text(messages::MERGE_AND_PUSH_BRANCH),
        }
    }

    /// 预设卡片描述。
    fn description(self) -> &'static str {
        match self {
            Self::SyncCurrentBranch => khaslana::ui_i18n::text(messages::PULL_REMOTE_UPDATES_AND_PUSH_LOCAL_COMMITS_FOR_EVERYDAY_SYNCHRONIZATION),
            Self::FeatureBranch => khaslana::ui_i18n::text(messages::SWITCH_TO_THE_BASE_BRANCH_PULL_UPDATES_CREATE_AND_PUSH),
            Self::MergeAndPush => khaslana::ui_i18n::text(messages::FETCH_MERGE_THE_SPECIFIED_BRANCH_INTO_THE_CURRENT_BRANCH_AND),
        }
    }

    /// 生成预设的编辑数据（含默认名与步骤）。
    fn build_data(self) -> WorkflowEditorData {
        let mut data = WorkflowEditorData::default();
        match self {
            Self::SyncCurrentBranch => {
                data.name = "同步当前分支".to_string();
                data.file_name = "sync-current-branch".to_string();
                data.steps = vec![
                    WorkflowEditorStepData::new(WorkflowStepKind::Pull),
                    WorkflowEditorStepData::new(WorkflowStepKind::Push),
                ];
            }
            Self::FeatureBranch => {
                data.name = "新建功能分支并推送".to_string();
                data.file_name = "feature-branch".to_string();
                data.inputs = vec![WorkflowEditorInputRowData {
                    kind: WorkflowInputKind::Text,
                    options: Vec::new(),
                    key: "target".to_string(),
                    label: "新分支名".to_string(),
                    description: String::new(),
                    default_value: "feature-${date:%Y%m%d}".to_string(),
                    required: true,
                }];
                let mut checkout = WorkflowEditorStepData::new(WorkflowStepKind::Checkout);
                checkout.branch = "master".to_string();
                let mut create = WorkflowEditorStepData::new(WorkflowStepKind::CreateBranch);
                create.name = "${target}".to_string();
                let mut push = WorkflowEditorStepData::new(WorkflowStepKind::Push);
                push.branch = "${target}".to_string();
                data.steps = vec![
                    checkout,
                    WorkflowEditorStepData::new(WorkflowStepKind::Pull),
                    create,
                    push,
                ];
            }
            Self::MergeAndPush => {
                data.name = "合并分支并推送".to_string();
                data.file_name = "merge-and-push".to_string();
                data.inputs = vec![WorkflowEditorInputRowData {
                    kind: WorkflowInputKind::Text,
                    options: Vec::new(),
                    key: "source".to_string(),
                    label: "要合并的分支".to_string(),
                    description: String::new(),
                    default_value: String::new(),
                    required: true,
                }];
                let mut merge = WorkflowEditorStepData::new(WorkflowStepKind::Merge);
                merge.branch = "${source}".to_string();
                data.steps = vec![
                    WorkflowEditorStepData::new(WorkflowStepKind::Fetch),
                    merge,
                    WorkflowEditorStepData::new(WorkflowStepKind::Push),
                ];
            }
        }
        data
    }
}

const WORKFLOW_EDITOR_PRESETS: &[WorkflowEditorPreset] = &[
    WorkflowEditorPreset::SyncCurrentBranch,
    WorkflowEditorPreset::FeatureBranch,
    WorkflowEditorPreset::MergeAndPush,
];

// ---------------------------------------------------------------------------
// 分步向导（纯函数）
// ---------------------------------------------------------------------------

/// 向导各步的标签（下标即展示顺序，步骤指示器与底部计数共用）。
pub(crate) const WORKFLOW_WIZARD_STEPS: [khaslana::ui_i18n::UiMessage; 4] = [messages::WIZARD_BASICS, messages::ACTION_STEPS, messages::WIZARD_VARIABLES, messages::WIZARD_DONE];

/// 「变量设置」步在向导中的下标（绑定条的「去定义」跳转目标）。
pub(crate) const WIZARD_STEP_VARS: usize = 2;

/// 提取参数值里引用的模板变量名：扫描 `${...}` 片段，内建命名空间
/// （git. / run. / date:）不属于用户变量，跳过。同名去重、保持首次出现顺序。
/// 纯函数，可单测。
pub(crate) fn extract_template_var_refs(value: &str) -> Vec<String> {
    let mut refs = Vec::new();
    let bytes = value.as_bytes();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] == b'$' && bytes[index + 1] == b'{' {
            let Some(close) = value[index + 2..].find('}') else {
                break;
            };
            let name = value[index + 2..index + 2 + close].trim();
            let builtin =
                name.starts_with("git.") || name.starts_with("run.") || name.starts_with("date:");
            if !builtin && !name.is_empty() && !refs.iter().any(|existing| existing == name) {
                refs.push(name.to_string());
            }
            index = index + 2 + close + 1;
        } else {
            index += 1;
        }
    }
    refs
}

/// 单个步骤的变量引用分析结果：引用了哪些已声明变量、哪些未声明、
/// 以及本步骤（filterBranches）对外输出的变量名。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WorkflowStepBinding {
    /// 引用的全部用户变量名（含上方步骤输出的 out.*）。
    pub(crate) used: Vec<String>,
    /// 引用了但既不在 inputs/vars、也不是任何更早步骤输出的名字。
    pub(crate) unknown: Vec<String>,
    /// filterBranches 的输出变量（`out.{output}`），供后续步骤引用。
    pub(crate) produces: Option<String>,
}

/// 分析第 `step_index` 个步骤的变量引用：声明集合为 inputs/vars 键 +
/// 更早 filterBranches 步骤累计的输出名。纯函数，可单测。
pub(crate) fn workflow_step_binding(
    step_index: usize,
    steps: &[WorkflowEditorStepData],
    declared_inputs: &[String],
    declared_vars: &[String],
) -> WorkflowStepBinding {
    let Some(step) = steps.get(step_index) else {
        return WorkflowStepBinding::default();
    };
    // 更早 filterBranches 步骤的输出集合（out.{output}）。
    let mut earlier_outputs: Vec<String> = Vec::new();
    for earlier in steps.iter().take(step_index) {
        if earlier.kind == WorkflowStepKind::Invoke {
            let output = earlier.invoke.value(WorkflowStepSlot::SaveAs).trim();
            if !output.is_empty() { earlier_outputs.push(format!("out.{output}")); }
        }
        if earlier.kind == WorkflowStepKind::FilterBranches {
            let output = earlier.output.trim();
            if !output.is_empty() {
                earlier_outputs.push(format!("out.{output}"));
            }
        }
    }

    let mut used: Vec<String> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    for slot in step.kind.slots() {
        for name in extract_template_var_refs(step.slot_value(*slot)) {
            let declared = declared_inputs.contains(&name)
                || declared_vars.contains(&name)
                || earlier_outputs.iter().any(|output| name == *output || name.starts_with(&format!("{output}.")));
            if !used.contains(&name) {
                used.push(name.clone());
            }
            if !declared && !unknown.contains(&name) {
                unknown.push(name);
            }
        }
    }

    let produces = if step.kind == WorkflowStepKind::Invoke {
        let output = step.invoke.value(WorkflowStepSlot::SaveAs).trim();
        (!output.is_empty()).then(|| format!("out.{output}"))
    } else { (step.kind == WorkflowStepKind::FilterBranches)
        .then(|| format!("out.{}", step.output.trim()))
        .filter(|out| out != "out.") };

    WorkflowStepBinding {
        used,
        unknown,
        produces,
    }
}

/// 绑定条文案：使用变量 / 输出变量 / 未声明警告三段拼接。纯函数，可单测。
pub(crate) fn workflow_binding_summary(binding: &WorkflowStepBinding) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !binding.used.is_empty() {
        parts.push(khaslana::ui_i18n::format(messages::USES_VARIABLES, &[("arg0", &(binding.used.join("、")).to_string())]));
    }
    if let Some(out) = &binding.produces {
        parts.push(khaslana::ui_i18n::format(messages::OUTPUT_IS_AVAILABLE_TO_LATER_STEPS, &[("out", &(out).to_string())]));
    }
    if !binding.unknown.is_empty() {
        parts.push(khaslana::ui_i18n::format(messages::REFERENCES_UNDECLARED_VARIABLES_DEFINE_THEM_IN_VARIABLE_SETTINGS, &[("variables", &binding.unknown.join("、"))]));
    }
    if parts.is_empty() {
        khaslana::ui_i18n::text(messages::NO_VARIABLE_REFERENCES).to_string()
    } else {
        parts.join(" · ")
    }
}

/// 汇总某个输入/自定义变量被哪些步骤（1 起始序号）引用，用于变量卡片的
/// 「被步骤 N 引用」标签。返回空 vec 表示未被引用。纯函数，可单测。
pub(crate) fn workflow_var_referenced_by_steps(
    name: &str,
    steps: &[WorkflowEditorStepData],
) -> Vec<usize> {
    let mut referencing = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let references = step.kind.slots().iter().any(|slot| {
            extract_template_var_refs(step.slot_value(*slot)).contains(&name.to_string())
        });
        if references {
            referencing.push(index + 1);
        }
    }
    referencing
}

/// 按搜索词过滤选择器里的步骤类型：匹配中文名 / 操作名 / 说明，
/// 大小写不敏感；空词返回全量（常用在前、高级在后）。纯函数，可单测。
pub(crate) fn filter_workflow_step_kinds(query: &str) -> Vec<WorkflowStepKind> {
    let query = query.trim().to_lowercase();
    let all = WorkflowStepKind::all();
    if query.is_empty() {
        return all.to_vec();
    }
    all.into_iter()
        .filter(|kind| {
            kind.display_name().to_lowercase().contains(&query)
                || kind.op_name().to_lowercase().contains(&query)
                || kind.description().to_lowercase().contains(&query)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// UI 状态层（文本框包装）
// ---------------------------------------------------------------------------

/// 注释丢失确认前的暂存：待编辑的模板路径与已反映射的编辑数据。
/// 确认弹窗（`ConfirmWorkflowEditComments`）确认后据此进入编辑器。
pub(crate) struct PendingWorkflowEdit {
    pub(crate) path: std::path::PathBuf,
    pub(crate) data: WorkflowEditorData,
}

/// 单个步骤的 UI 状态：文本框 + 回写数据的引用槽。
pub(crate) struct WorkflowEditorStepState {
    /// 该步骤各槽的文本框，按 `WorkflowStepSlot` 寻址。
    /// 惰性创建：首次渲染某槽时才建框，未建框的槽值以纯数据层为准。
    /// Kit 输入宿主经 `workflow_editor_live_fields` 枚举活跃槽位。
    pub(crate) fields: std::collections::HashMap<WorkflowStepSlot, TextFieldState>,
}

/// 编辑器整体 UI 状态：包住纯数据层并持有全部文本框。
pub(crate) struct WorkflowEditorState {
    document_bounds: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    document_details_open: bool,
    document_metadata_open: bool,
    document_ai_open: bool,
    document_preview_open: bool,
    document_advanced_step: Option<usize>,
    document_tools_open: std::collections::HashMap<String, bool>,
    document_menu_widths: std::cell::RefCell<std::collections::HashMap<String, std::rc::Rc<std::cell::Cell<Option<gpui::Pixels>>>>>,
    document_picker_focus: gpui::FocusHandle,
    data: WorkflowEditorData,
    name_field: TextFieldState,
    file_name_field: TextFieldState,
    /// 步骤文本框，与 `data.steps` 按下标一一对应。
    /// Kit 输入宿主经 `workflow_editor_live_fields` 枚举活跃字段。
    pub(crate) step_fields: Vec<WorkflowEditorStepState>,
    /// 输入变量文本框，与 `data.inputs` 按下标一一对应。
    pub(crate) input_fields: Vec<WorkflowEditorInputRowState>,
    /// 自定义变量文本框，与 `data.vars` 按下标一一对应。
    pub(crate) var_fields: Vec<WorkflowEditorVarRowState>,
    /// 当前展开「步骤类型」下拉菜单的步骤下标（None = 全部收起）。
    kind_menu_open: Option<usize>,
    /// 当前展开的守卫策略下拉：(步骤下标, 是否 on_exists)，None = 全部收起。
    /// 互斥展开，同一时间只开一个。
    guard_menu_open: Option<(usize, bool)>,
    /// AI 模板生成进行中（防重入 + 按钮加载态）。
    ai_loading: bool,
    /// AI 功能需求描述输入框（用户自然语言描述想要的模板）。
    ai_description_field: TextFieldState,
    /// 向导当前步下标（0 基本信息 / 1 操作步骤 / 2 变量设置 / 3 完成）。
    wizard_step: usize,
    /// 第 2 步是否处于「添加步骤选择器」视图（替代步骤卡片列表）。
    step_picker_open: bool,
    /// 选择器的搜索框（按名称 / 操作名 / 说明过滤步骤类型）。
    picker_search_field: TextFieldState,
}

pub(crate) struct WorkflowEditorInputRowState {
    pub(crate) key_field: Option<TextFieldState>,
    pub(crate) label_field: Option<TextFieldState>,
    pub(crate) description_field: Option<TextFieldState>,
    pub(crate) default_field: Option<TextFieldState>,
    pub(crate) option_fields: Vec<(TextFieldState, TextFieldState)>,
    pub(crate) kind_control_language: Option<khaslana::language::Language>,
    pub(crate) kind_control: Option<gpui::Entity<gpui_kit::component::select::SelectState<Vec<inputs::WorkflowInputKindOption>>>>,
}

pub(crate) struct WorkflowEditorVarRowState {
    pub(crate) key_field: Option<TextFieldState>,
    pub(crate) value_field: Option<TextFieldState>,
}

impl WorkflowEditorState {
    /// 新建空白编辑器状态。
    fn new(cx: &mut Context<RepositoryView>) -> Self {
        Self::from_data(WorkflowEditorData { version: 2, ..Default::default() }, cx)
    }

    /// 由纯数据（预设或既有草稿）构建 UI 状态，文本框按需初始化并预填。
    fn from_data(data: WorkflowEditorData, cx: &mut Context<RepositoryView>) -> Self {
        let name_field =
            TextFieldState::localized(cx, messages::NAME_SHOWN_IN_THE_TEMPLATE_LIST).with_value(data.name.clone());
        let file_name_field =
            TextFieldState::localized(cx, messages::E_G_MY_WORKFLOW).with_value(data.file_name.clone());
        let mut state = Self {
            document_bounds: Default::default(),
            document_details_open: false,
            document_metadata_open: data.file_name.trim().is_empty(),
            document_ai_open: false,
            document_preview_open: false,
            document_advanced_step: None,
            document_tools_open: Default::default(),
            document_menu_widths: Default::default(),
            document_picker_focus: cx.focus_handle(),
            data,
            name_field,
            file_name_field,
            step_fields: Vec::new(),
            input_fields: Vec::new(),
            var_fields: Vec::new(),
            kind_menu_open: None,
            guard_menu_open: None,
            ai_loading: false,
            ai_description_field: TextFieldState::localized(
                cx,
                messages::DESCRIBE_THE_TEMPLATE_E_G_CREATE_A_RELEASE_BRANCH_FROM,
            ),
            wizard_step: 0,
            step_picker_open: false,
            picker_search_field: TextFieldState::localized(cx, messages::SEARCH_ACTIONS),
        };
        state.ensure_field_capacity();
        state
    }

    /// 步骤/行数变化后补齐文本框容器（值在渲染时按需预填）。
    fn ensure_field_capacity(&mut self) {
        self.step_fields
            .resize_with(self.data.steps.len(), || WorkflowEditorStepState {
                fields: std::collections::HashMap::new(),
            });
        self.input_fields
            .resize_with(self.data.inputs.len(), || WorkflowEditorInputRowState {
                key_field: None,
                label_field: None,
                description_field: None,
                default_field: None,
                option_fields: Vec::new(),
                kind_control: None,
                kind_control_language: None,
            });
        self.var_fields
            .resize_with(self.data.vars.len(), || WorkflowEditorVarRowState {
                key_field: None,
                value_field: None,
            });
    }

    /// 读取步骤槽文本框；不存在时以数据层值创建（惰性初始化 + 预填）。
    /// 读取步骤槽文本框；不存在时以数据层值创建（惰性初始化 + 预填）。
    /// 先不可变借用 steps 读预填值（clone 出来），再可变借用 step_fields，
    /// 避免对同一 state 的交叉借用。
    fn step_slot_field<'a>(
        state: &'a mut WorkflowEditorState,
        step: usize,
        slot: WorkflowStepSlot,
        cx: &mut Context<RepositoryView>,
    ) -> Option<&'a mut TextFieldState> {
        let value = state.data.steps.get(step)?.slot_value(slot).to_string();
        let step_state = state.step_fields.get_mut(step)?;
        if !step_state.fields.contains_key(&slot) {
            step_state.fields.insert(
                slot,
                TextFieldState::localized(cx, slot.placeholder()).with_value(value),
            );
        }
        step_state.fields.get_mut(&slot)
    }

    /// 同步把文本框当前值写回纯数据层（保存前与变更回调时调用）。
    fn sync_from_fields(&mut self) {
        self.data.name = self.name_field.value.clone();
        self.data.file_name = self.file_name_field.value.clone();
        for (index, step_state) in self.step_fields.iter().enumerate() {
            let Some(step) = self.data.steps.get_mut(index) else {
                continue;
            };
            for (slot, field) in step_state.fields.iter() {
                step.set_slot_value(*slot, field.value.clone());
            }
        }
        for (index, row_state) in self.input_fields.iter().enumerate() {
            let Some(row) = self.data.inputs.get_mut(index) else {
                continue;
            };
            if let Some(field) = &row_state.key_field {
                row.key = field.value.clone();
            }
            if let Some(field) = &row_state.label_field {
                row.label = field.value.clone();
            }
            if let Some(field) = &row_state.description_field {
                row.description = field.value.clone();
            }
            if let Some(field) = &row_state.default_field {
                row.default_value = field.value.clone();
            }
            for (option, (label, value)) in row.options.iter_mut().zip(&row_state.option_fields) {
                option.label = label.value.clone();
                option.value = value.value.clone();
            }
        }
        for (index, row_state) in self.var_fields.iter().enumerate() {
            let Some(row) = self.data.vars.get_mut(index) else {
                continue;
            };
            if let Some(field) = &row_state.key_field {
                row.key = field.value.clone();
            }
            if let Some(field) = &row_state.value_field {
                row.value = field.value.clone();
            }
        }
    }
}

/// 步骤类型下拉菜单滚动区的 'static id：按 index 惰性生成一次并缓存
/// （渲染闭包每帧取用，不能每帧泄漏新串）。
fn workflow_step_menu_scroll_id(index: usize) -> &'static str {
    static CACHE: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if index >= cache.len() {
        cache.resize(index + 1, "");
    }
    if cache[index].is_empty() {
        cache[index] =
            Box::leak(format!("workflow-editor-step-kind-{index}-menu").into_boxed_str());
    }
    cache[index]
}

impl RepositoryView {
    fn show_workflow_editor(&mut self, editor: WorkflowEditorState, cx: &mut Context<Self>) {
        // 切页会关闭弹层，必须先完成切页再挂载编辑器；同页打开不刷新模板。
        if self.main_mode != crate::MainMode::Workflow {
            self.set_main_mode(crate::MainMode::Workflow);
        } else {
            self.close_popups();
        }
        self.refresh_ai_extensions();
        self.pending_workflow_edit = None;
        // V2 是主页面；只有 V1 向导占用模态弹窗，避免锁住导航与工具栏。
        self.active_dialog = (editor.data.version != 2).then_some(crate::DialogState::WorkflowEditor);
        self.workflow_editor = Some(editor);
        self.last_error = None;
        cx.notify();
    }

    /// 打开「新建工作流模板」编辑器。
    pub(crate) fn open_workflow_editor(&mut self, cx: &mut Context<Self>) {
        let editor = WorkflowEditorState::new(cx);
        self.show_workflow_editor(editor, cx);
    }

    /// 打开「编辑已有模板」：读文件 → 解析 → 反映射为编辑数据。
    ///
    /// 原文件含 JSON5 注释时先弹确认（保存会丢失注释与排版），确认后
    /// 才真正进编辑器；无注释直接进入。「复制为副本」（`as_copy`）不弹
    /// 确认——原文件不会被覆盖，载入内容并强制另存新文件名。
    pub(crate) fn open_workflow_editor_for_path(
        &mut self,
        path: std::path::PathBuf,
        as_copy: bool,
        cx: &mut Context<Self>,
    ) {
        if !as_copy && crate::workflow_view::is_managed_workflow_template_path(&path) {
            self.notify_error(khaslana::ui_i18n::text(messages::DUPLICATE_THE_REMOTE_TEMPLATE_BEFORE_EDITING), cx);
            return;
        }
        self.close_popups();
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) => {
                self.notify_error(khaslana::ui_i18n::format(messages::COULD_NOT_READ_WORKFLOW_TEMPLATE, &[("err", &(err).to_string())]), cx);
                return;
            }
        };
        let definition = match parse_workflow_json5(&content) {
            Ok(definition) => definition,
            Err(err) => {
                self.notify_error(khaslana::ui_i18n::format(messages::CANNOT_EDIT_THIS_TEMPLATE, &[("err", &(err).to_string())]), cx);
                return;
            }
        };
        let file_stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "template".to_string());
        let mut data = match workflow_editor_data_from_definition(&definition, &file_stem) {
            Ok(data) => data,
            Err(err) => {
                self.notify_error(err, cx);
                return;
            }
        };
        if as_copy {
            // 副本语义：原文件不动，强制另存新文件名。
            data.file_name = format!("{file_stem}-copy");
            data.editing_path = None;
        } else if workflow_content_has_comments(&content) {
            // 有注释先确认丢失风险；把待开数据暂存，确认后经
            // confirm_workflow_edit_comments 进入编辑器。
            self.pending_workflow_edit = Some(PendingWorkflowEdit { path, data });
            self.active_dialog = Some(crate::DialogState::ConfirmWorkflowEditComments);
            return;
        } else {
            data.editing_path = Some(path);
        }
        let editor = WorkflowEditorState::from_data(data, cx);
        self.show_workflow_editor(editor, cx);
    }

    /// 注释丢失确认后真正进入编辑模式。
    pub(crate) fn confirm_workflow_edit_comments(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_workflow_edit.take() else {
            self.active_dialog = None;
            return;
        };
        let mut data = pending.data;
        data.editing_path = Some(pending.path);
        let editor = WorkflowEditorState::from_data(data, cx);
        self.show_workflow_editor(editor, cx);
    }

    /// 关闭编辑器（放弃未保存内容）。
    pub(crate) fn close_workflow_editor(&mut self) {
        self.workflow_editor = None;
        self.active_dialog = None;
        self.pending_workflow_edit = None;
        // 与点击「关闭」按钮、Esc 关闭共用焦点归还：焦点回到打开编辑器
        // 前的触发器（模板行菜单项等），不停留在已消失的弹窗控件上。
        self.request_overlay_focus_restore();
    }

    /// 应用预设模板（仅编辑器步骤为空时生效，防止误覆盖已编辑内容）。
    pub(crate) fn apply_workflow_editor_preset(
        &mut self,
        preset: WorkflowEditorPreset,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.workflow_editor.as_mut() {
            if state.data.steps.is_empty() {
                let mut data = preset.build_data();
                data.version = state.data.version;
                *state = WorkflowEditorState::from_data(data, cx);
                // 预设的主体是步骤序列，载入后直接进入「操作步骤」步。
                state.wizard_step = 1;
            }
        }
    }

    /// 按类型添加一个步骤（选择器点击选项），并选中新步骤。
    pub(crate) fn workflow_editor_add_step_of_kind(&mut self, kind: WorkflowStepKind) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.data.steps.push(WorkflowEditorStepData::new(kind));
            state.data.selected_step = state.data.steps.len() - 1;
            state.step_picker_open = false;
            state.ensure_field_capacity();
        }
    }

    /// 跳转到向导第 step 步（越界钳制），并收起弹出的菜单。
    pub(crate) fn workflow_editor_goto_step(&mut self, step: usize) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.wizard_step = step.min(WORKFLOW_WIZARD_STEPS.len() - 1);
            state.kind_menu_open = None;
            state.guard_menu_open = None;
            // 离开第 2 步时收起选择器视图。
            if state.wizard_step != 1 {
                state.step_picker_open = false;
            }
        }
    }

    /// 向导下一步。
    pub(crate) fn workflow_editor_next_step(&mut self, cx: &mut Context<Self>) {
        let current = self
            .workflow_editor
            .as_ref()
            .map(|state| state.wizard_step)
            .unwrap_or(0);
        self.workflow_editor_goto_step(current + 1);
        cx.notify();
    }

    /// 向导上一步（第 1 步时无效）。
    pub(crate) fn workflow_editor_prev_step(&mut self, cx: &mut Context<Self>) {
        let current = self
            .workflow_editor
            .as_ref()
            .map(|state| state.wizard_step)
            .unwrap_or(0);
        if current > 0 {
            self.workflow_editor_goto_step(current - 1);
        }
        cx.notify();
    }

    /// 打开「添加步骤」选择器视图，并清空上次的搜索词。
    pub(crate) fn workflow_editor_open_step_picker(&mut self) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.step_picker_open = true;
            state.picker_search_field.set_value(String::new());
        }
    }

    /// 关闭选择器视图，回到步骤卡片列表。
    pub(crate) fn workflow_editor_close_step_picker(&mut self) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.step_picker_open = false;
        }
    }

    /// 绑定条「去定义」：跳到变量设置步并展开对应分组（inputs/vars 共页）。
    pub(crate) fn workflow_editor_jump_to_vars(&mut self, cx: &mut Context<Self>) {
        self.workflow_editor_goto_step(WIZARD_STEP_VARS);
        cx.notify();
    }

    /// 删除第 index 个步骤；选中态钳制到剩余范围。
    pub(crate) fn workflow_editor_remove_step(&mut self, index: usize) {
        if let Some(state) = self.workflow_editor.as_mut() {
            if index < state.data.steps.len() {
                state.data.steps.remove(index);
                if index < state.step_fields.len() {
                    state.step_fields.remove(index);
                }
                if state.data.selected_step >= state.data.steps.len() {
                    state.data.selected_step = state.data.steps.len().saturating_sub(1);
                }
            }
        }
    }

    /// 上移/下移第 index 个步骤；越界时忽略，成功后选中目标位置。
    pub(crate) fn workflow_editor_move_step(&mut self, index: usize, up: bool) {
        if let Some(state) = self.workflow_editor.as_mut() {
            let target = if up {
                index.checked_sub(1)
            } else {
                index.checked_add(1)
            };
            let Some(target) = target else { return };
            if index < state.data.steps.len() && target < state.data.steps.len() {
                state.data.steps.swap(index, target);
                if index < state.step_fields.len() && target < state.step_fields.len() {
                    state.step_fields.swap(index, target);
                }
                state.data.selected_step = target;
            }
        }
    }

    /// 切换第 index 个步骤的类型；同槽位值保留（小白误切不丢已填输入）。
    pub(crate) fn workflow_editor_set_step_kind(&mut self, index: usize, kind: WorkflowStepKind) {
        if let Some(state) = self.workflow_editor.as_mut() {
            if let Some(step) = state.data.steps.get_mut(index) {
                step.kind = kind;
            }
        }
    }

    /// 展开/收起第 index 个步骤的类型下拉菜单（互斥：同时只开一个）。
    pub(crate) fn workflow_editor_toggle_kind_menu(&mut self, index: usize) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.kind_menu_open = if state.kind_menu_open == Some(index) {
                None
            } else {
                Some(index)
            };
        }
    }

    /// 第 index 个步骤的类型下拉菜单是否展开。
    pub(crate) fn workflow_editor_kind_menu_open(&self, index: usize) -> bool {
        self.workflow_editor
            .as_ref()
            .is_some_and(|state| state.kind_menu_open == Some(index))
    }

    /// 收起类型下拉菜单（选中项后调用）。
    pub(crate) fn workflow_editor_close_kind_menu(&mut self) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.kind_menu_open = None;
        }
    }

    /// 展开/收起守卫策略下拉（互斥：同时只开一个；与类型菜单也互斥）。
    pub(crate) fn workflow_editor_toggle_guard_menu(&mut self, index: usize, on_exists: bool) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.kind_menu_open = None;
            let key = (index, on_exists);
            state.guard_menu_open = if state.guard_menu_open == Some(key) {
                None
            } else {
                Some(key)
            };
        }
    }

    /// 守卫策略下拉是否展开。
    /// 任一编辑器下拉（类型/守卫）是否打开（main.rs 的 any_popup_menu_open
    /// 引用，弹层打开期间分割线等交互门控与其它菜单一致）。
    pub(crate) fn workflow_editor_menu_open(&self) -> bool {
        if self.ai_thinking_overlay.is_some() { return false; }
        self.workflow_editor
            .as_ref()
            .is_some_and(|state| {
                if state.data.version == 2 {
                    // 页面隐藏或被真正的弹窗覆盖时，Esc 不应关闭下层步骤选择器。
                    return self.workflow_document_editor_visible() && state.step_picker_open
                        && self.active_dialog.is_none()
                        && self.top_overlay_kind() == crate::TopOverlayKind::Dialog;
                }
                state.kind_menu_open.is_some() || state.guard_menu_open.is_some()
            })
    }

    /// 关闭编辑器的全部下拉菜单；返回是否有菜单被关闭（决定是否 notify）。
    pub(crate) fn workflow_editor_close_menus(&mut self) -> bool {
        let Some(state) = self.workflow_editor.as_mut() else {
            return false;
        };
        let had_open = state.kind_menu_open.is_some() || state.guard_menu_open.is_some()
            || (state.data.version == 2 && state.step_picker_open);
        state.kind_menu_open = None;
        state.guard_menu_open = None;
        if state.data.version == 2 { state.step_picker_open = false; }
        had_open
    }

    pub(crate) fn workflow_editor_guard_menu_open(&self, index: usize, on_exists: bool) -> bool {
        self.workflow_editor
            .as_ref()
            .is_some_and(|state| state.guard_menu_open == Some((index, on_exists)))
    }

    /// 收起全部下拉菜单（守卫策略选中后调用）。
    pub(crate) fn workflow_editor_close_guard_menu(&mut self) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.guard_menu_open = None;
        }
    }

    /// 切换第 index 个步骤的某个布尔参数。
    pub(crate) fn workflow_editor_toggle_step_flag(
        &mut self,
        index: usize,
        flag: WorkflowStepFlag,
    ) {
        if let Some(state) = self.workflow_editor.as_mut() {
            let Some(step) = state.data.steps.get_mut(index) else {
                return;
            };
            match flag {
                WorkflowStepFlag::CreateCheckout => step.checkout = !step.checkout,
                WorkflowStepFlag::PushSetUpstream => step.set_upstream = !step.set_upstream,
                WorkflowStepFlag::GuardFetch => step.guard_fetch = !step.guard_fetch,
                WorkflowStepFlag::FilterSkipCurrent => {
                    step.filter_skip_current = !step.filter_skip_current
                }
                WorkflowStepFlag::DeleteDryRun => step.delete_dry_run = !step.delete_dry_run,
                WorkflowStepFlag::DeleteSkipCurrent => {
                    step.delete_skip_current = !step.delete_skip_current
                }
            }
        }
    }

    /// 设置第 index 个步骤的守卫策略（on_exists/on_missing 二选一传入）。
    pub(crate) fn workflow_editor_set_guard_action(
        &mut self,
        index: usize,
        on_exists: Option<RemoteBranchGuardAction>,
        on_missing: Option<RemoteBranchGuardAction>,
    ) {
        if let Some(state) = self.workflow_editor.as_mut() {
            if let Some(step) = state.data.steps.get_mut(index) {
                if let Some(action) = on_exists {
                    step.on_exists = action;
                }
                if let Some(action) = on_missing {
                    step.on_missing = action;
                }
            }
        }
    }

    /// 添加一条空输入变量行。
    pub(crate) fn workflow_editor_add_input_row(&mut self) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.data.inputs.push(WorkflowEditorInputRowData {
                kind: WorkflowInputKind::Text,
                options: Vec::new(),
                key: String::new(),
                label: String::new(),
                description: String::new(),
                default_value: String::new(),
                required: true,
            });
            state.ensure_field_capacity();
        }
    }

    /// 删除第 index 条输入变量行。
    pub(crate) fn workflow_editor_remove_input_row(&mut self, index: usize) {
        if let Some(state) = self.workflow_editor.as_mut() {
            if index < state.data.inputs.len() {
                state.data.inputs.remove(index);
                if index < state.input_fields.len() {
                    state.input_fields.remove(index);
                }
            }
        }
    }

    /// 添加一条空自定义变量行。
    pub(crate) fn workflow_editor_add_var_row(&mut self) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.data.vars.push(WorkflowEditorVarRowData {
                key: String::new(),
                value: String::new(),
            });
            state.ensure_field_capacity();
        }
    }

    /// 删除第 index 条自定义变量行。
    pub(crate) fn workflow_editor_remove_var_row(&mut self, index: usize) {
        if let Some(state) = self.workflow_editor.as_mut() {
            if index < state.data.vars.len() {
                state.data.vars.remove(index);
                if index < state.var_fields.len() {
                    state.var_fields.remove(index);
                }
            }
        }
    }

    /// 渲染前确保编辑器当前需要展示的文本框已存在（惰性创建 + 预填）。
    /// 文本框创建需要 Context（focus_handle），而 field_mut 的调用点
    /// （text_input paint 闭包）没有 cx，因此初始化统一前移到渲染期。
    /// 向导第 2 步所有步骤卡片同屏渲染，全部步骤的槽文本框都要就位。
    pub(crate) fn ensure_workflow_editor_fields_inited(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.workflow_editor.as_mut() else {
            return;
        };
        // 全部步骤的槽文本框（卡片化后参数表单内联在每张卡片里）。
        for step_index in 0..state.data.steps.len() {
            let slots = state.data.steps[step_index].kind.slots().to_vec();
            for slot in slots {
                let _ = WorkflowEditorState::step_slot_field(state, step_index, slot, cx);
            }
        }
        // 变量设置步初始化所有变量行文本框
        if state.data.version == 2 || state.wizard_step == WIZARD_STEP_VARS {
            let inputs = state.data.inputs.clone();
            for (index, row) in inputs.iter().enumerate() {
                let Some(row_state) = state.input_fields.get_mut(index) else {
                    continue;
                };
                if row_state.key_field.is_none() {
                    row_state.key_field =
                        Some(TextFieldState::localized(cx, messages::VARIABLE_NAME).with_value(&row.key));
                }
                if row_state.label_field.is_none() {
                    row_state.label_field =
                        Some(TextFieldState::localized(cx, messages::DISPLAY_NAME).with_value(&row.label));
                }
                if row_state.description_field.is_none() {
                    row_state.description_field =
                        Some(TextFieldState::localized(cx, messages::DESCRIPTION).with_value(&row.description));
                }
                if row_state.default_field.is_none() {
                    row_state.default_field =
                        Some(TextFieldState::localized(cx, messages::DEFAULT_VALUE).with_value(&row.default_value));
                }
                while row_state.option_fields.len() < row.options.len() {
                    let option = &row.options[row_state.option_fields.len()];
                    row_state.option_fields.push((TextFieldState::localized(cx, messages::DISPLAY_NAME_2).with_value(&option.label),
                        TextFieldState::localized(cx, messages::ACTUAL_VALUE).with_value(&option.value)));
                }
            }
            let vars = state.data.vars.clone();
            for (index, row) in vars.iter().enumerate() {
                let Some(row_state) = state.var_fields.get_mut(index) else {
                    continue;
                };
                if row_state.key_field.is_none() {
                    row_state.key_field =
                        Some(TextFieldState::localized(cx, messages::VARIABLE_NAME).with_value(&row.key));
                }
                if row_state.value_field.is_none() {
                    row_state.value_field =
                        Some(TextFieldState::localized(cx, messages::VALUE).with_value(&row.value));
                }
            }
        }
        let _ = window;
    }

    /// 编辑器字段的只读寻址：只返回已存在的文本框，不创建。
    /// 供 `field()`（渲染期读 placeholder/布局）与 `field_mut`（text_input
    /// paint 路径等）使用；渲染前经 `ensure_workflow_editor_fields_inited`
    /// 保证所需字段已初始化，编辑器已关闭时返回 None 由调用方兜底。
    pub(crate) fn workflow_editor_field_ref(
        &self,
        id: WorkflowEditorFieldId,
    ) -> Option<&TextFieldState> {
        let state = self.workflow_editor.as_ref()?;
        Some(match id {
            WorkflowEditorFieldId::Name => &state.name_field,
            WorkflowEditorFieldId::FileName => &state.file_name_field,
            WorkflowEditorFieldId::StepParam { step, slot } => {
                state.step_fields.get(step)?.fields.get(&slot)?
            }
            WorkflowEditorFieldId::InputPart { index, part } => {
                let row_state = state.input_fields.get(index)?;
                match part {
                    WorkflowInputPart::Key => row_state.key_field.as_ref()?,
                    WorkflowInputPart::Label => row_state.label_field.as_ref()?,
                    WorkflowInputPart::Description => row_state.description_field.as_ref()?,
                    WorkflowInputPart::Default => row_state.default_field.as_ref()?,
                    WorkflowInputPart::OptionLabel(option) => &row_state.option_fields.get(option)?.0,
                    WorkflowInputPart::OptionValue(option) => &row_state.option_fields.get(option)?.1,
                }
            }
            WorkflowEditorFieldId::VarPart { index, key } => {
                let row_state = state.var_fields.get(index)?;
                if key {
                    row_state.key_field.as_ref()?
                } else {
                    row_state.value_field.as_ref()?
                }
            }
            WorkflowEditorFieldId::AiDescription => &state.ai_description_field,
            WorkflowEditorFieldId::PickerSearch => &state.picker_search_field,
        })
    }

    /// 编辑器字段的无 Context 可变寻址：只返回已存在的文本框，不创建。
    /// 供 `field_mut`（text_input paint 路径等）使用；渲染期经
    /// `ensure_workflow_editor_fields_inited` 保证所需字段已初始化。
    pub(crate) fn workflow_editor_field_ref_mut(
        &mut self,
        id: WorkflowEditorFieldId,
    ) -> Option<&mut TextFieldState> {
        let state = self.workflow_editor.as_mut()?;
        match id {
            WorkflowEditorFieldId::Name => Some(&mut state.name_field),
            WorkflowEditorFieldId::FileName => Some(&mut state.file_name_field),
            WorkflowEditorFieldId::StepParam { step, slot } => {
                state.step_fields.get_mut(step)?.fields.get_mut(&slot)
            }
            WorkflowEditorFieldId::InputPart { index, part } => {
                let row_state = state.input_fields.get_mut(index)?;
                match part {
                    WorkflowInputPart::Key => row_state.key_field.as_mut(),
                    WorkflowInputPart::Label => row_state.label_field.as_mut(),
                    WorkflowInputPart::Description => row_state.description_field.as_mut(),
                    WorkflowInputPart::Default => row_state.default_field.as_mut(),
                    WorkflowInputPart::OptionLabel(option) => row_state.option_fields.get_mut(option).map(|fields| &mut fields.0),
                    WorkflowInputPart::OptionValue(option) => row_state.option_fields.get_mut(option).map(|fields| &mut fields.1),
                }
            }
            WorkflowEditorFieldId::VarPart { index, key } => {
                let row_state = state.var_fields.get_mut(index)?;
                if key {
                    row_state.key_field.as_mut()
                } else {
                    row_state.value_field.as_mut()
                }
            }
            WorkflowEditorFieldId::AiDescription => Some(&mut state.ai_description_field),
            WorkflowEditorFieldId::PickerSearch => Some(&mut state.picker_search_field),
        }
    }

    /// 编辑器字段的只读访问（`focused_field` 焦点探测用，不创建文本框）。
    pub(crate) fn workflow_editor_focused_field(&self, window: &Window) -> Option<FieldId> {
        let state = self.workflow_editor.as_ref()?;
        if state.name_field.focus.is_focused(window) {
            return Some(FieldId::WorkflowEditor(WorkflowEditorFieldId::Name));
        }
        if state.file_name_field.focus.is_focused(window) {
            return Some(FieldId::WorkflowEditor(WorkflowEditorFieldId::FileName));
        }
        for (step, step_state) in state.step_fields.iter().enumerate() {
            for (slot, field) in step_state.fields.iter() {
                if field.focus.is_focused(window) {
                    return Some(FieldId::WorkflowEditor(WorkflowEditorFieldId::StepParam {
                        step,
                        slot: *slot,
                    }));
                }
            }
        }
        for (index, row_state) in state.input_fields.iter().enumerate() {
            for (part, field) in [
                (WorkflowInputPart::Key, &row_state.key_field),
                (WorkflowInputPart::Label, &row_state.label_field),
                (WorkflowInputPart::Description, &row_state.description_field),
                (WorkflowInputPart::Default, &row_state.default_field),
            ] {
                if let Some(field) = field
                    && field.focus.is_focused(window)
                {
                    return Some(FieldId::WorkflowEditor(WorkflowEditorFieldId::InputPart {
                        index,
                        part,
                    }));
                }
            }
        }
        for (index, row_state) in state.input_fields.iter().enumerate() {
            for (option, (label, value)) in row_state.option_fields.iter().enumerate() {
                for (part, field) in [(WorkflowInputPart::OptionLabel(option), label), (WorkflowInputPart::OptionValue(option), value)] {
                    if field.focus.is_focused(window) {
                        return Some(FieldId::WorkflowEditor(WorkflowEditorFieldId::InputPart { index, part }));
                    }
                }
            }
        }
        for (index, row_state) in state.var_fields.iter().enumerate() {
            for (key, field) in [
                (true, &row_state.key_field),
                (false, &row_state.value_field),
            ] {
                if let Some(field) = field
                    && field.focus.is_focused(window)
                {
                    return Some(FieldId::WorkflowEditor(WorkflowEditorFieldId::VarPart {
                        index,
                        key,
                    }));
                }
            }
        }
        if state.ai_description_field.focus.is_focused(window) {
            return Some(FieldId::WorkflowEditor(
                WorkflowEditorFieldId::AiDescription,
            ));
        }
        if state.picker_search_field.focus.is_focused(window) {
            return Some(FieldId::WorkflowEditor(WorkflowEditorFieldId::PickerSearch));
        }
        None
    }

    /// 文本框值变化回调：同步回纯数据层（预览/校验都读数据层）。
    pub(crate) fn workflow_editor_field_changed(&mut self, id: WorkflowEditorFieldId) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.sync_from_fields();
        }
        let _ = id;
    }

    /// AI 生成失败事件处理（由 main.rs 的 AiRequestFailed 分支调用）：
    /// 复位编辑器 loading 并把错误写进弹窗内错误条，用户可直接重试。
    pub(crate) fn handle_ai_workflow_template_failed(&mut self, error: &str) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.ai_loading = false;
            state.data.error = Some(khaslana::ui_i18n::encode(messages::AI_GENERATION_FAILED, &[("error", &(error).to_string())]));
        }
    }

    /// 后台任务 panic 后的兜底复位（由 BackgroundTaskPanicked 调用）：
    /// ai_loading 是私有字段且失败路径还需要写错误条，统一走编辑器模块。
    pub(crate) fn reset_ai_loading_after_panic(&mut self) {
        self.clear_workflow_editor_ai_loading();
    }

    /// 复位编辑器 AI 生成 loading（任务被互斥拒绝/收尾时调用）。
    /// `ai_loading` 是私有字段，跨模块复位统一走这个方法。
    pub(crate) fn clear_workflow_editor_ai_loading(&mut self) {
        if let Some(state) = self.workflow_editor.as_mut() {
            state.ai_loading = false;
        }
    }

    /// 名称字段的 uid 随整份编辑器重建而变化，作为本次编辑会话的身份。
    pub(crate) fn workflow_editor_session_id(&self) -> Option<u64> {
        self.workflow_editor.as_ref().map(|state| state.name_field.uid)
    }

    /// AI 生成完成事件处理：解析回填编辑器表单。
    /// 编辑器已关闭（用户在生成期间关掉弹窗）则静默丢弃结果；
    /// 解析失败把错误写进编辑器内错误条，弹窗不关闭、可立即重试。
    pub(crate) fn handle_ai_workflow_template_generated(
        &mut self,
        content: String,
        cx: &mut Context<Self>,
    ) {
        // 思考弹窗已由事件处理器按任务身份收尾（finish_ai_thinking_task），
        // 这里只负责把结果回填编辑器表单。
        let Some(state) = self.workflow_editor.as_mut() else {
            return;
        };
        state.ai_loading = false;
        // 以 AI 结果为准整体替换表单；仅保留语义字段（editing_path 等），
        // 由 apply_ai_generated_to_editor_data 处理。
        state.sync_from_fields();
        let mut data = state.data.clone();
        match apply_ai_generated_to_editor_data(&mut data, &content) {
            Ok(()) => {
                let has_vars = !data.inputs.is_empty() || !data.vars.is_empty();
                *state = WorkflowEditorState::from_data(data, cx);
                // AI 生成了变量：跳到「变量设置」步方便逐项检查（对应旧版
                // 自动展开高级区的行为）。
                if has_vars {
                    state.wizard_step = WIZARD_STEP_VARS;
                }
                self.status = khaslana::ui_i18n::encode(messages::AI_GENERATED_THE_WORKFLOW_TEMPLATE_REVIEW_IT_BEFORE_SAVING, &[]);
                self.notify_success(khaslana::ui_i18n::text(messages::AI_GENERATED_THE_TEMPLATE_REVIEW_IT_BEFORE_SAVING), cx);
            }
            Err(err) => {
                state.data.error = Some(err);
                self.notify_error(khaslana::ui_i18n::text(messages::AI_OUTPUT_COULD_NOT_BE_PARSED_AS_A_WORKFLOW_TEMPLATE), cx);
            }
        }
        cx.notify();
    }

    /// AI 生成/修改工作流模板：把用户需求描述（编辑模式附当前模板内容）
    /// 发给大模型，返回的 JSON5 经解析校验后回填当前编辑器表单。
    ///
    /// 照提交信息生成模式：独立 `ai_loading` 防重入（不借用全局 busy），
    /// `TaskKind::Long` 后台执行，成功发 `AiWorkflowTemplateGenerated`、
    /// 失败发共用 `AiRequestFailed`。保存仍走既有「保存模板」链路。
    pub(crate) fn generate_workflow_template_with_ai(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.workflow_editor.as_mut() else {
            return;
        };
        if state.ai_loading {
            return;
        }
        if !self.ai_settings.is_usable() {
            state.data.error = Some(khaslana::ui_i18n::encode(messages::PROVIDER_REQUIRED, &[]));
            cx.notify();
            return;
        }
        state.sync_from_fields();
        let mut request = state.ai_description_field.value.trim().to_string();
        if request.is_empty() {
            state.data.error = Some(khaslana::ui_i18n::encode(messages::AI_DESCRIPTION_REQUIRED, &[]));
            cx.notify();
            return;
        }
        let version = state.data.version;
        let languages = khaslana::language::TaskLanguages::new(self.ui_language, self.language_preferences.prompt);
        if version == 2 {
            request.push_str(&format!("\n{}\nSkills: {:?}\nMCP: {:?} + browser.edge",
                khaslana::ai::prompt::text(languages.system,
                    "当前编辑器为 V2。只使用实际存在的 Skill、服务与工具。",
                    "The editor uses V2. Use only installed Skills and available services/tools."),
                self.ai_extensions.skills, self.ai_extensions.mcp.servers.keys().collect::<Vec<_>>()));
        }
        // 编辑模式携带当前模板内容作为上下文；序列化失败按无上下文降级
        // （新建语义从零生成），不阻断生成。
        let current_json5 = build_workflow_definition(&state.data)
            .ok()
            .and_then(|definition| json5::to_string(&definition).ok());

        state.ai_loading = true;
        let session_id = state.name_field.uid;
        // 清掉上一次的错误提示（新一轮生成开始）。
        state.data.error = None;

        // 公共思考弹窗执行器：思维链在弹窗内实时流式展示，完成后弹窗
        // 自动关闭并把 JSON5 回填编辑器表单。
        self.start_ai_thinking_task(
            &khaslana::ui_i18n::encode(messages::GENERATING_WORKFLOW_TEMPLATE, &[]),
            crate::AiThinkingTaskKind::WorkflowTemplate { session_id },
            |task_id, content| crate::UiEvent::AiWorkflowTemplateGenerated { task_id, content },
            move |client, _proxy_url, _tx, on_delta| {
                let (system, user) = khaslana::ai::workflow_template_prompts_with_languages(
                    &request, current_json5.as_deref(),
                    if version == 2 { khaslana::ai::WorkflowPromptVersion::V2 } else { khaslana::ai::WorkflowPromptVersion::V1 },
                    languages,
                );
                let result =
                    client.request_stream(&[system, user], &mut |delta| on_delta(delta))?;
                khaslana::ai::validate_generated_content(
                    &result,
                    khaslana::ai::prompt::text(languages.output, "AI 返回的内容为空，请重试或检查模型配置", "AI returned empty content. Retry or check model configuration."),
                    khaslana::ai::prompt::text(languages.output, "AI 未返回正文（仅返回了思考过程），请重试或更换模型", "AI returned only reasoning without content. Retry or change models."),
                )?;
                Ok(result.content)
            },
        );
        cx.notify();
    }

    /// 保存模板：校验 -> 序列化 -> 回读校验 -> 写盘 -> 刷新列表。
    /// 校验失败把错误写入编辑器内展示，弹窗不关闭。
    ///
    /// 编辑模式（`editing_path` 存在）：文件名未变时原路径覆盖；改名后
    /// 写新路径且不删旧文件（避免误删用户数据）。重名校验排除自身，
    /// 否则未改名保存必误报「已存在同名模板」。
    pub(crate) fn save_workflow_editor(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.workflow_editor.as_mut() else {
            return;
        };
        state.sync_from_fields();
        let data = state.data.clone();

        let definition = match build_workflow_definition(&data) {
            Ok(definition) => definition,
            Err(err) => {
                if let Some(state) = self.workflow_editor.as_mut() {
                    state.data.error = Some(err);
                }
                cx.notify();
                return;
            }
        };
        // 重名校验排除编辑目标自身（大小写不敏感比对发生在 file_name 校验里）。
        let self_file_name = data
            .editing_path
            .as_ref()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .map(ToOwned::to_owned);
        let existing = self
            .workflow_templates
            .iter()
            .filter_map(|template| {
                let name = template
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(ToOwned::to_owned)?;
                // 编辑模式下跳过自己，允许原地保存。
                (Some(name.to_uppercase()) != self_file_name.as_ref().map(|n| n.to_uppercase()))
                    .then_some(name)
            })
            .collect::<Vec<_>>();
        let file_name = match workflow_editor_file_name(&data.file_name, &existing) {
            Ok(name) => name,
            Err(err) => {
                if let Some(state) = self.workflow_editor.as_mut() {
                    state.data.error = Some(err);
                }
                cx.notify();
                return;
            }
        };
        let Some(dir) = workflow_templates_dir() else {
            if let Some(state) = self.workflow_editor.as_mut() {
                state.data.error = Some(khaslana::ui_i18n::encode(messages::CANNOT_LOCATE_THE_WORKFLOW_TEMPLATE_DIRECTORY, &[]));
            }
            cx.notify();
            return;
        };

        // 序列化 -> 回读校验（round-trip 守卫，保证写盘文件必能被加载端解析）
        let serialized = match json5::to_string(&definition) {
            Ok(text) => text,
            Err(err) => {
                if let Some(state) = self.workflow_editor.as_mut() {
                    state.data.error = Some(khaslana::ui_i18n::encode(messages::TEMPLATE_SERIALIZATION_FAILED, &[("err", &(err).to_string())]));
                }
                cx.notify();
                return;
            }
        };
        if let Err(err) = parse_workflow_json5(&serialized) {
            tracing::warn!("工作流模板序列化回读校验失败：{err}");
            if let Some(state) = self.workflow_editor.as_mut() {
                state.data.error = Some(khaslana::ui_i18n::encode(messages::THE_SERIALIZED_TEMPLATE_COULD_NOT_BE_READ_BACK_SAVE_CANCELLED, &[]));
            }
            cx.notify();
            return;
        }

        // 写盘目标：编辑模式按文件主干比较（.jsonc 原件也原地覆盖，保留
        // 原扩展名）；主干不同（用户改名）写新路径并删除旧文件（重命名
        // 语义），否则目录里会残留旧模板、列表出现重复条目。
        let (path, stale_path) =
            workflow_editor_save_target(data.editing_path.as_deref(), &file_name);
        let path = if path.is_absolute() {
            path
        } else {
            dir.join(path)
        };
        if let Err(err) = fs::write(&path, serialized.as_bytes()) {
            if let Some(state) = self.workflow_editor.as_mut() {
                state.data.error = Some(khaslana::ui_i18n::encode(messages::COULD_NOT_WRITE_TEMPLATE, &[("err", &(err).to_string())]));
            }
            cx.notify();
            return;
        }
        // 新文件写成功后才删旧的（删除失败不阻断保存，仅记日志——下次保存
        // 会再试；列表以新文件为准）。
        if let Some(stale) = &stale_path {
            if let Err(err) = fs::remove_file(stale) {
                tracing::warn!("工作流模板改名后清理旧文件失败（{}）：{err}", stale.display());
            }
        }
        // 改名保存：快捷键绑定（键位 + 后台执行标志）跟随模板迁移到新文件名；
        // 复制为副本（editing_path 为 None）不会产生 stale_path，天然不迁移。
        if let Some(stale) = &stale_path {
            if let Some(old_name) = stale.file_name().map(|n| n.to_string_lossy().to_string()) {
                let new_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.migrate_workflow_shortcut_binding(&old_name, &new_name, cx);
            }
        }

        // 成功：关闭编辑器、刷新模板目录、选中并加载新模板。
        self.pending_workflow_edit = None;
        self.workflow_editor = None;
        self.active_dialog = None;
        // 重新定位模板目录（active_data_dir 解析）+ 全量重扫，列表立即反映
        // 覆盖/改名结果。
        self.workflow_template_dir = workflow_templates_dir();
        self.refresh_workflow_templates();
        self.workflow_state.selected_template_path = Some(path.clone());
        let saved_label = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| file_name.clone());
        self.status = khaslana::ui_i18n::encode(messages::WORKFLOW_TEMPLATE_SAVED, &[("saved_label", &(saved_label).to_string())]);
        if self.repo_path.is_some() {
            self.load_workflow_file(path, cx);
        }
        self.notify_success(khaslana::ui_i18n::format(messages::WORKFLOW_TEMPLATE_SAVED, &[("saved_label", &(saved_label).to_string())]), cx);
    }
}

/// `field_mut` 的编辑器字段分支：寻址失败（编辑器已关闭的兜底路径）时
/// 回落到静态文本框。独立自由函数隔离两次可变借用，match 内分支返回后
/// 借用即结束。
pub(crate) fn workflow_editor_field_or_fallback<'a>(
    view: &'a mut RepositoryView,
    id: WorkflowEditorFieldId,
) -> &'a mut TextFieldState {
    // 借用隔离技巧：workflow_editor_field_ref_mut 的返回引用与 branch_name
    // 都基于 view，两段可变借用不能同时出现在 match 的两个分支里。
    // 通过先探测（不持有引用）再分路获取，让每条路径只有一次借用。
    let resolved = view.workflow_editor_field_ref_mut(id).is_some();
    if resolved {
        // 探测通过：编辑器打开且字段存在，直接取（Some 必然成立）。
        view.workflow_editor_field_ref_mut(id)
            .expect("编辑器字段探测通过后必然可寻址")
    } else {
        &mut view.branch_name
    }
}

// ---------------------------------------------------------------------------
// 渲染层
// ---------------------------------------------------------------------------

impl RepositoryView {
    /// 渲染「编辑带注释模板」确认弹窗：告知保存将丢失注释与排版。
    pub(crate) fn render_confirm_workflow_edit_comments(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let file_label = self
            .pending_workflow_edit
            .as_ref()
            .and_then(|pending| pending.path.file_name())
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| khaslana::ui_i18n::text(messages::THIS_TEMPLATE).to_string());
        self.dialog_panel(khaslana::ui_i18n::text(messages::EDIT_WORKFLOW_TEMPLATE), cx)
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(khaslana::ui_i18n::format(messages::TEMPLATE_CONTAINS_MANUALLY_WRITTEN_COMMENTS, &[("file_label", &(file_label).to_string())])),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(messages::SAVING_IN_THE_VISUAL_EDITOR_REGENERATES_THE_FILE_ORIGINAL_COMMENTS)),
            )
            .child(
                dialog_actions()
                    .child(self.button(khaslana::ui_i18n::text(messages::CANCEL), true, |this, _, _| {
                        this.pending_workflow_edit = None;
                        this.active_dialog = None;
                    }, cx))
                    .child(self.primary_button(
                        khaslana::ui_i18n::text(messages::CONTINUE_EDITING),
                        true,
                        |this, _, cx| this.confirm_workflow_edit_comments(cx),
                        cx,
                    )),
            )
    }

    /// 渲染「删除工作流模板」确认弹窗（危险操作，danger 按钮样式）。
    pub(crate) fn render_confirm_delete_workflow_template_dialog(
        &self,
        path: std::path::PathBuf,
        display_name: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.dialog_panel(khaslana::ui_i18n::text(messages::DELETE_WORKFLOW_TEMPLATE), cx)
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(khaslana::ui_i18n::format(messages::DELETE_TEMPLATE, &[("display_name", &(display_name).to_string())])),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::FEEDBACK_ERROR_TEXT))
                    .child(khaslana::ui_i18n::text(messages::DELETION_CANNOT_BE_UNDONE_AND_DOES_NOT_AFFECT_REPOSITORIES_OR)),
            )
            .child(
                dialog_actions()
                    .child(self.button(khaslana::ui_i18n::text(messages::CANCEL), true, |this, _, _| this.close_dialog(), cx))
                    .child(self.danger_button(
                        khaslana::ui_i18n::text(messages::CONFIRM_DELETION),
                        true,
                        move |this, _, cx| {
                            this.active_dialog = None;
                            this.delete_workflow_template(path.clone(), cx);
                        },
                        cx,
                    )),
            )
    }

    /// 渲染守卫策略下拉（存在/缺失 -> 停止/继续）。自绘 glass_menu 弹出层：
    /// 与步骤类型下拉同模式——deferred 延迟绘制避免被后续输入框遮挡，
    /// 紧凑行高与编辑器整体风格一致。
    fn render_workflow_editor_guard_select(
        &self,
        index: usize,
        on_exists: bool,
        current: RemoteBranchGuardAction,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let (label, id) = if on_exists {
            (
                khaslana::ui_i18n::text(messages::WHEN_THE_REMOTE_BRANCH_EXISTS).to_string(),
                format!("workflow-editor-guard-exists-{index}"),
            )
        } else {
            (
                khaslana::ui_i18n::text(messages::WHEN_THE_REMOTE_BRANCH_IS_MISSING).to_string(),
                format!("workflow-editor-guard-missing-{index}"),
            )
        };
        let current_label = match current {
            RemoteBranchGuardAction::Fail => khaslana::ui_i18n::text(messages::STOP_WORKFLOW),
            RemoteBranchGuardAction::Continue => khaslana::ui_i18n::text(messages::CONTINUE),
        };
        let menu_open = self.workflow_editor_guard_menu_open(index, on_exists);

        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(workflow_editor_field_label(&label, false))
            // 触发按钮 + 锚定弹出层：外层 relative，菜单 absolute top_full
            .child(
                div().relative().child(
                    div()
                        .id(id)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .w_full()
                        .h(px(34.0))
                        .px_3()
                        .border_1()
                        .border_color(rgb(if menu_open {
                            ui_theme::PRIMARY
                        } else {
                            ui_theme::BORDER_MUTED
                        }))
                        .rounded(px(ui_theme::RADIUS_XS))
                        .bg(rgb(ui_theme::WB_PANEL))
                        .cursor_pointer()
                        .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
                        // 同类型触发器：阻断 mouse_down 冒泡保住 toggle 语义。
                        .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.workflow_editor_toggle_guard_menu(index, on_exists);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                .child(current_label),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                .child("▾"),
                        ),
                ),
            )
            .when(menu_open, |this| {
                // deferred + 高 priority：菜单延迟到最后绘制，盖住表单中排在
                // 其后的输入框（步骤类型下拉同模式）。
                let menu = glass_menu()
                    .absolute()
                    .top_full()
                    .left_0()
                    .mt(px(4.0))
                    .w_full()
                    .on_mouse_down(gpui::MouseButton::Left, |_ev, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down(gpui::MouseButton::Right, |_ev, _window, cx| {
                        cx.stop_propagation();
                    })
                    .children(
                        [
                            (RemoteBranchGuardAction::Fail, khaslana::ui_i18n::text(messages::STOP_WORKFLOW)),
                            (RemoteBranchGuardAction::Continue, khaslana::ui_i18n::text(messages::CONTINUE)),
                        ]
                        .iter()
                        .map(|(action, action_label)| {
                            let selected = *action == current;
                            let action = *action;
                            div()
                                .id(format!(
                                    "workflow-editor-guard-{index}-{on_exists}-{}",
                                    if matches!(action, RemoteBranchGuardAction::Fail) {
                                        "fail"
                                    } else {
                                        "continue"
                                    }
                                ))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_3()
                                .py_1()
                                .text_size(px(12.0))
                                .text_color(rgb(if selected {
                                    ui_theme::PRIMARY
                                } else {
                                    ui_theme::CONTENT_PRIMARY
                                }))
                                .bg(rgb(if selected {
                                    ui_theme::PRIMARY_SUBTLE
                                } else {
                                    ui_theme::WB_PANEL
                                }))
                                .cursor_pointer()
                                .hover(|this| this.bg(rgb(ui_theme::PRIMARY_SUBTLE)))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.workflow_editor_set_guard_action(
                                        index,
                                        on_exists.then_some(action),
                                        (!on_exists).then_some(action),
                                    );
                                    this.workflow_editor_close_guard_menu();
                                    cx.notify();
                                }))
                                .child(*action_label)
                                .when(selected, |this| {
                                    this.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(ui_theme::PRIMARY))
                                            .child("✓"),
                                    )
                                })
                                .into_any_element()
                        })
                        .collect::<Vec<_>>(),
                    );
                this.child(gpui::deferred(menu).with_priority(100))
            })
            .into_any_element()
    }
}

impl RepositoryView {
    /// 渲染「新建/编辑工作流模板」分步向导弹窗（宽面板，内容区滚动）。
    ///
    /// 四步向导（对齐设计稿）：基本信息 → 操作步骤（含添加步骤选择器）
    /// → 变量设置 → 完成（摘要 + JSON5 预览）。保存链路不变。
    pub(crate) fn render_workflow_editor_dialog(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(editor) = self.workflow_editor.as_ref() else {
            return div().into_any_element();
        };
        let step = editor.wizard_step;
        let scroll_handle = self.scroll_handle("workflow-editor-scroll");
        // 面板尺寸按视口钳制（审查 R3）：最小窗/高 DPI 下 880×640 会被
        // 根圆角裁掉顶栏与底部导航。
        let (panel_width, panel_max_height) = dialog_panel_size(window, 880.0, 640.0);

        let content = match step {
            0 => self.render_wizard_step_basic(window, cx),
            1 => self.render_wizard_step_steps(window, cx),
            2 => self.render_wizard_step_vars(window, cx),
            _ => self.render_wizard_step_review(),
        };

        crate::ui::components::floating_panel()
            .id("workflow-editor-panel")
            .w(panel_width)
            .max_h(panel_max_height)
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .flex()
            .flex_col()
            .occlude()
            // 弹窗空白处点击收起步骤下拉（类型/守卫菜单）：模态遮罩挡住根层
            // capture，这些菜单无法走全局「点外部关闭」链，由弹窗壳层兜底；
            // 菜单本体已 stop_propagation，点击菜单项不会到达这里。
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.workflow_editor_close_menus() {
                        cx.notify();
                    }
                    cx.stop_propagation();
                }),
            )
            // 顶栏：标题 + 副标题 + 关闭
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .pt_3()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .child(if editor.data.editing_path.is_some() {
                                        khaslana::ui_i18n::text(messages::EDIT_WORKFLOW_TEMPLATE)
                                    } else {
                                        khaslana::ui_i18n::text(messages::NEW_WORKFLOW_TEMPLATE)
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                    .child(khaslana::ui_i18n::text(messages::FOLLOW_THE_GUIDED_STEPS_VARIABLE_BINDINGS_ARE_CHECKED_ALONG_THE)),
                            ),
                    )
                    .when(editor.data.version == 1, |header| header.child(self.button(
                        khaslana::ui_i18n::text(messages::EDIT_A_V2_COPY), !editor.ai_loading,
                        |this, _, cx| this.workflow_editor_copy_as_v2(cx), cx,
                    )))
                    .child(self.button(
                        khaslana::ui_i18n::text(messages::CLOSE),
                        true,
                        |this, _, _| this.close_workflow_editor(),
                        cx,
                    )),
            )
            // 步骤指示器 + 分隔线
            .child(self.render_wizard_indicator(step))
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .h(px(1.0))
                    .bg(rgb(ui_theme::BORDER_MUTED)),
            )
            // 内容区（滚动）
            .child(scrollable_frame_when(
                "workflow-editor-scroll",
                ScrollbarMode::Vertical,
                div()
                    .id("workflow-editor-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .p_4()
                    .bg(rgb(ui_theme::WORKFLOW_SURFACE))
                    .overflow_y_scroll()
                    .track_scroll(&scroll_handle)
                    .child(content)
                    .into_any_element(),
                scroll_handle,
                true,
                cx,
            ))
            // 错误条（固定在底部导航上方，任何一步都可见）
            .when_some(editor.data.error.clone(), |this, error| {
                this.child(
                    div()
                        .mx_4()
                        .mb_2()
                        .flex_none()
                        .px_3()
                        .py_2()
                        .border_1()
                        .border_color(rgb(ui_theme::FEEDBACK_ERROR_BORDER))
                        .bg(rgb(ui_theme::FEEDBACK_ERROR_BG))
                        .rounded(px(ui_theme::RADIUS_XS))
                        .text_size(px(12.0))
                        .text_color(rgb(ui_theme::FEEDBACK_ERROR_TEXT))
                        .child(khaslana::ui_i18n::resolve(&error)),
                )
            })
            // 底部导航
            .child(self.render_wizard_footer(cx))
            .into_any_element()
    }

    /// 向导步骤指示器：四枚 chip，当前步主色高亮（设计稿步骤条）。
    fn render_wizard_indicator(&self, current: usize) -> impl IntoElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .children(
                WORKFLOW_WIZARD_STEPS
                    .iter()
                    .enumerate()
                    .map(|(index, label)| {
                        let active = index == current;
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .px_2()
                            .py_1()
                            .rounded(px(ui_theme::RADIUS_XS))
                            .bg(rgb(if active {
                                ui_theme::PRIMARY
                            } else {
                                ui_theme::SURFACE_SUNKEN
                            }))
                            .child(
                                div()
                                    .size(px(18.0))
                                    .rounded_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(rgb(if active {
                                        ui_theme::PRIMARY_FOREGROUND
                                    } else {
                                        ui_theme::WB_ROW_HOVER
                                    }))
                                    .text_size(px(10.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(if active {
                                        ui_theme::PRIMARY
                                    } else {
                                        ui_theme::CONTENT_SECONDARY
                                    }))
                                    .child(format!("{}", index + 1)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(if active {
                                        ui_theme::PRIMARY_FOREGROUND
                                    } else {
                                        ui_theme::CONTENT_SECONDARY
                                    }))
                                    .child(khaslana::ui_i18n::text(*label)),
                            )
                    })
                    .collect::<Vec<_>>(),
            )
    }

    /// 底部导航：左「← 上一步」、中「下一步 → / 保存模板」、右步骤计数。
    fn render_wizard_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let step = self
            .workflow_editor
            .as_ref()
            .map(|editor| editor.wizard_step)
            .unwrap_or(0);
        let last = step + 1 >= WORKFLOW_WIZARD_STEPS.len();
        let left: gpui::AnyElement = if step == 0 {
            div().into_any_element()
        } else {
            self.button(
                khaslana::ui_i18n::text(messages::PREVIOUS),
                true,
                |this, _, cx| this.workflow_editor_prev_step(cx),
                cx,
            )
            .into_any_element()
        };
        let center: gpui::AnyElement = if last {
            self.primary_button(
                khaslana::ui_i18n::text(messages::SAVE_TEMPLATE),
                true,
                |this, _, cx| this.save_workflow_editor(cx),
                cx,
            )
            .into_any_element()
        } else {
            self.primary_button(
                khaslana::ui_i18n::text(messages::NEXT),
                true,
                |this, _, cx| this.workflow_editor_next_step(cx),
                cx,
            )
            .into_any_element()
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .px_4()
            .py_3()
            .border_t_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .child(left)
            .child(center)
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::format(messages::STEP_OF, &[("current", &(step + 1).to_string()), ("total", &WORKFLOW_WIZARD_STEPS.len().to_string())])),
            )
    }

    // ------------------------------------------------------------------
    // 第 1 步：基本信息
    // ------------------------------------------------------------------

    fn render_wizard_step_basic(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let editor = self.workflow_editor.as_ref().expect("编辑器状态缺失");
        let ai_ready = self.ai_settings.is_usable();
        let ai_enabled = ai_ready && !editor.ai_loading;
        let ai_label = if editor.ai_loading {
            khaslana::ui_i18n::text(messages::AI_GENERATING)
        } else if ai_ready {
            khaslana::ui_i18n::text(messages::GENERATE_WITH_AI)
        } else {
            khaslana::ui_i18n::text(messages::GENERATE_WITH_AI_NOT_CONFIGURED)
        };

        div()
            .flex()
            .gap_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_3()
                    // AI 助手区块（普通底色 + 边框，不跟随主题色）
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_3()
                            .border_1()
                            .border_color(rgb(ui_theme::BORDER_MUTED))
                            .rounded(px(ui_theme::RADIUS_MD))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(rgb(ui_theme::PRIMARY))
                                            .child("✨"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(ui_theme::PRIMARY))
                                            .child(khaslana::ui_i18n::text(messages::AI_ASSISTANT)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                    .child(match editor.data.editing_path.is_some() {
                                        true => khaslana::ui_i18n::text(messages::DESCRIBE_YOUR_CHANGES_AI_WILL_UPDATE_THE_STEPS_AND_VARIABLES),
                                        false => khaslana::ui_i18n::text(messages::DESCRIBE_YOUR_WORKFLOW_AI_WILL_GENERATE_AND_FILL_IN_THE),
                                    }),
                            )
                            .child(self.document_input(
                                WorkflowEditorFieldId::AiDescription,
                                window,
                                cx,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(self.button(ai_label, ai_enabled, |this, _, cx| {
                                        this.generate_workflow_template_with_ai(cx);
                                    }, cx)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(workflow_editor_field_label(khaslana::ui_i18n::text(messages::TEMPLATE_NAME_OPTIONAL), false))
                            .child(self.document_input(
                                WorkflowEditorFieldId::Name,
                                window,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(workflow_editor_field_label(khaslana::ui_i18n::text(messages::SAVE_FILE_NAME_JSON5), true))
                            .child(self.document_input(
                                WorkflowEditorFieldId::FileName,
                                window,
                                cx,
                            )),
                    )
                    .child(self.toggle_row(
                        "workflow-editor-require-clean",
                        khaslana::ui_i18n::text(messages::REQUIRE_A_CLEAN_WORKING_TREE_BEFORE_RUNNING_RECOMMENDED),
                        editor.data.require_clean_worktree,
                        |this, _, _| {
                            if let Some(state) = this.workflow_editor.as_mut() {
                                state.data.require_clean_worktree =
                                    !state.data.require_clean_worktree;
                            }
                        },
                        cx,
                    )),
            )
            .child(workflow_guide_card(
                khaslana::ui_i18n::text(messages::WHAT_TO_DO_IN_THIS_STEP),
                khaslana::ui_i18n::text(messages::ENTER_THE_TEMPLATE_DISPLAY_NAME_AND_FILE_NAME_THE_NAME),
            ))
            .into_any_element()
    }

    // ------------------------------------------------------------------
    // 第 2 步：操作步骤（卡片列表 / 添加步骤选择器两个视图）
    // ------------------------------------------------------------------

    fn render_wizard_step_steps(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let editor = self.workflow_editor.as_ref().expect("编辑器状态缺失");
        if editor.step_picker_open {
            return self.render_wizard_step_picker(window, cx);
        }
        let data = &editor.data;

        let mut list = div().flex().flex_col().flex_1().min_w_0().gap_2();
        if data.steps.is_empty() {
            list = list.child(self.render_wizard_presets(cx));
        } else {
            for index in 0..data.steps.len() {
                list = list.child(self.render_workflow_step_card(index, window, cx));
            }
        }
        list = list.child(
            div()
                .id("workflow-editor-add-step")
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h(px(32.0))
                .border_1()
                .border_color(rgb(ui_theme::BORDER_MUTED))
                .rounded(px(ui_theme::RADIUS_XS))
                .cursor_pointer()
                .text_size(px(12.0))
                .text_color(rgb(ui_theme::PRIMARY))
                .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.workflow_editor_open_step_picker();
                    cx.notify();
                }))
                .child(khaslana::ui_i18n::text(messages::ADD_STEP)),
        );

        div()
            .flex()
            .gap_5()
            .child(list)
            .child(workflow_guide_card(
                khaslana::ui_i18n::text(messages::ACTION_STEPS),
                khaslana::ui_i18n::text(messages::STEPS_EXECUTE_IN_ORDER_ENTER_ARGUMENTS_IN_EACH_CARD_REFERENCES),
            ))
            .into_any_element()
    }

    /// 添加步骤选择器视图：搜索框 + 常用/高级两组选项卡网格。
    fn render_wizard_step_picker(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let editor = self.workflow_editor.as_ref().expect("编辑器状态缺失");
        let query = editor.picker_search_field.value.clone();
        let kinds = filter_workflow_step_kinds(&query);
        let split = WorkflowStepKind::COMMON_COUNT.min(kinds.len());

        let mut panel = div().flex().flex_col().flex_1().min_w_0().gap_3().child(
            div()
                .flex()
                .items_end()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                .child(khaslana::ui_i18n::text(messages::ADD_ACTION_STEP)),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                .child(khaslana::ui_i18n::text(messages::CHOOSE_A_GIT_ACTION_TO_ADD_THEN_FILL_IN_ITS)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(200.0)).child(self.document_input(
                            WorkflowEditorFieldId::PickerSearch,
                            window,
                            cx,
                        )))
                        .child(self.button(
                            khaslana::ui_i18n::text(messages::BACK_TO_LIST),
                            true,
                            |this, _, _| this.workflow_editor_close_step_picker(),
                            cx,
                        )),
                ),
        );

        if kinds.is_empty() {
            panel = panel.child(placeholder_row(khaslana::ui_i18n::text(messages::NO_MATCHING_ACTIONS)));
        } else {
            let groups: [(&str, &[WorkflowStepKind]); 2] =
                [(khaslana::ui_i18n::text(messages::COMMON), &kinds[..split]), (khaslana::ui_i18n::text(messages::ADVANCED), &kinds[split..])];
            for (label, group_kinds) in groups {
                if group_kinds.is_empty() {
                    continue;
                }
                let mut group = div().flex().flex_col().gap_1p5().child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(label.to_string()),
                );
                for pair in group_kinds.chunks(2) {
                    group = group.child(
                        div().flex().gap_2().children(
                            pair.iter()
                                .map(|kind| self.render_step_kind_option(*kind, cx))
                                .collect::<Vec<_>>(),
                        ),
                    );
                }
                panel = panel.child(group);
            }
        }
        panel = panel.child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                .child(khaslana::ui_i18n::text(messages::CLICK_AN_ACTION_TO_ADD_IT_AND_RETURN_TO_THE)),
        );

        div()
            .flex()
            .gap_5()
            .child(panel)
            .child(workflow_guide_card(
                khaslana::ui_i18n::text(messages::CHOOSE_AN_ACTION),
                khaslana::ui_i18n::text(messages::COMMON_ACTIONS_COVER_EVERYDAY_BRANCH_COLLABORATION_ADVANCED_ACTIONS_PROVIDE_GUARDS),
            ))
            .into_any_element()
    }

    /// 选择器里的单个操作选项卡。
    fn render_step_kind_option(
        &self,
        kind: WorkflowStepKind,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        div()
            .id(format!("workflow-editor-picker-{}", kind.op_name()))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_1()
            .p(px(10.0))
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .rounded(px(ui_theme::RADIUS_MD))
            .cursor_pointer()
            .hover(|this| {
                this.border_color(rgb(ui_theme::PRIMARY))
                    .bg(rgb(ui_theme::SURFACE_SUNKEN))
            })
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                this.workflow_editor_add_step_of_kind(kind);
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .size(px(24.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(ui_theme::RADIUS_XS))
                            .bg(rgb(ui_theme::PRIMARY_SUBTLE))
                            .text_size(px(13.0))
                            .text_color(rgb(ui_theme::PRIMARY))
                            .child(workflow_step_kind_glyph(kind)),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .child(kind.display_name().to_string()),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(kind.op_name().to_string()),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(kind.description().to_string()),
            )
            .into_any_element()
    }

    /// 第 2 步的单张步骤卡：序号徽标 + 类型下拉 + ↑↓✕ + 内联参数 + 绑定条。
    fn render_workflow_step_card(
        &self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let editor = self.workflow_editor.as_ref().expect("编辑器状态缺失");
        let Some(step) = editor.data.steps.get(index) else {
            return div().into_any_element();
        };
        let kind = step.kind;
        let menu_id = format!("workflow-editor-step-kind-{index}");
        let menu_open = self.workflow_editor_kind_menu_open(index);

        // 类型下拉：触发器与锚定弹出层同处一个 relative 包裹
        // （deferred + 高优先级绘制，避免被后续输入框遮挡）。
        let mut kind_dropdown = div().relative().child(
            div()
                .id(menu_id.clone())
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .h(px(24.0))
                .rounded(px(ui_theme::RADIUS_XS))
                .cursor_pointer()
                .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
                // 阻断 mouse_down 冒泡：否则弹窗壳层的「收起菜单」先执行，
                // 随后的 toggle 又把菜单打开，触发器永远关不掉菜单。
                .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.workflow_editor_toggle_kind_menu(index);
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                        .child(kind.display_name().to_string()),
                )
                .child(
                    div()
                        .text_size(px(9.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child("▾"),
                ),
        );
        if menu_open {
            // 滚动 id 按 index 惰性生成一次并缓存（scrollable_frame_when 要求
            // 'static id）：这里每帧执行，直接 Box::leak 会让开着菜单的每一帧
            // 都泄漏一个新字符串、无限增长。
            let menu_scroll_id = workflow_step_menu_scroll_id(index);
            let handle = self.scroll_handle(menu_scroll_id);
            kind_dropdown = kind_dropdown.child(
                gpui::deferred(
                    glass_menu()
                        .absolute()
                        .top_full()
                        .left_0()
                        .mt(px(4.0))
                        .w(px(240.0))
                        .max_h(px(240.0))
                        .on_mouse_down(gpui::MouseButton::Left, |_ev, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_mouse_down(gpui::MouseButton::Right, |_ev, _window, cx| {
                            cx.stop_propagation();
                        })
                        .child(scrollable_frame_when(
                            menu_scroll_id,
                            ScrollbarMode::Vertical,
                            div()
                                .id(format!("{menu_id}-menu"))
                                .flex()
                                .flex_col()
                                .max_h(px(240.0))
                                .overflow_y_scroll()
                                .track_scroll(&handle)
                                .children(render_workflow_kind_menu_items(
                                    index, kind, &menu_id, cx,
                                ))
                                .into_any_element(),
                            handle,
                            true,
                            cx,
                        )),
                )
                .with_priority(100),
            );
        }

        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .rounded(px(ui_theme::RADIUS_MD))
            .bg(rgb(ui_theme::WB_PANEL))
            // 卡头：序号 + 类型下拉 + 排序/删除
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .w_full()
                    .child(
                        div()
                            .size(px(22.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(rgb(ui_theme::PRIMARY))
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(ui_theme::PRIMARY_FOREGROUND))
                            .child(format!("{}", index + 1)),
                    )
                    .child(
                        // 类型下拉触发器 + 锚定弹出层（同 relative 包裹）
                        kind_dropdown,
                    )
                    .child(div().flex_1())
                    .child(workflow_editor_step_row_actions(index, cx)),
            );

        // 参数槽（内联在卡片里）
        for slot in kind.slots() {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(workflow_editor_field_label(
                        slot.label(),
                        kind.slot_required(*slot),
                    ))
                    .child(self.document_input(
                        WorkflowEditorFieldId::StepParam {
                            step: index,
                            slot: *slot,
                        },
                        window,
                        cx,
                    )),
            );
        }

        // 类型相关开关与守卫策略（沿用原表单语义）
        match kind {
            WorkflowStepKind::CreateBranch => {
                card = card.child(self.toggle_row(
                    "workflow-editor-create-checkout",
                    khaslana::ui_i18n::text(messages::SWITCH_TO_THE_NEW_BRANCH_AFTER_CREATION),
                    step.checkout,
                    move |this, _, _| {
                        this.workflow_editor_toggle_step_flag(
                            index,
                            WorkflowStepFlag::CreateCheckout,
                        )
                    },
                    cx,
                ));
            }
            WorkflowStepKind::Push => {
                card = card.child(self.toggle_row(
                    "workflow-editor-push-upstream",
                    khaslana::ui_i18n::text(messages::SET_UPSTREAM_TRACKING_WHEN_PUSHING),
                    step.set_upstream,
                    move |this, _, _| {
                        this.workflow_editor_toggle_step_flag(
                            index,
                            WorkflowStepFlag::PushSetUpstream,
                        )
                    },
                    cx,
                ));
            }
            WorkflowStepKind::GuardRemoteBranch => {
                card = card
                    .child(self.toggle_row(
                        "workflow-editor-guard-fetch",
                        khaslana::ui_i18n::text(messages::FETCH_FROM_REMOTE_BEFORE_CHECKING_REFRESH_REFERENCES),
                        step.guard_fetch,
                        move |this, _, _| {
                            this.workflow_editor_toggle_step_flag(
                                index,
                                WorkflowStepFlag::GuardFetch,
                            )
                        },
                        cx,
                    ))
                    .child(self.render_workflow_editor_guard_select(
                        index,
                        true,
                        step.on_exists,
                        cx,
                    ))
                    .child(self.render_workflow_editor_guard_select(
                        index,
                        false,
                        step.on_missing,
                        cx,
                    ));
            }
            WorkflowStepKind::FilterBranches => {
                card = card.child(self.toggle_row(
                    "workflow-editor-filter-skip-current",
                    khaslana::ui_i18n::text(messages::EXCLUDE_CURRENT_BRANCH),
                    step.filter_skip_current,
                    move |this, _, _| {
                        this.workflow_editor_toggle_step_flag(
                            index,
                            WorkflowStepFlag::FilterSkipCurrent,
                        )
                    },
                    cx,
                ));
            }
            WorkflowStepKind::DeleteBranches => {
                card = card
                    .child(self.toggle_row(
                        "workflow-editor-delete-dry-run",
                        khaslana::ui_i18n::text(messages::DRY_RUN_LIST_BRANCHES_WITHOUT_DELETING_THEM),
                        step.delete_dry_run,
                        move |this, _, _| {
                            this.workflow_editor_toggle_step_flag(
                                index,
                                WorkflowStepFlag::DeleteDryRun,
                            )
                        },
                        cx,
                    ))
                    .child(self.toggle_row(
                        "workflow-editor-delete-skip-current",
                        khaslana::ui_i18n::text(messages::AUTOMATICALLY_SKIP_CURRENT_BRANCH),
                        step.delete_skip_current,
                        move |this, _, _| {
                            this.workflow_editor_toggle_step_flag(
                                index,
                                WorkflowStepFlag::DeleteSkipCurrent,
                            )
                        },
                        cx,
                    ));
            }
            WorkflowStepKind::EnsureClean => {
                card = card.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(khaslana::ui_i18n::text(messages::THIS_STEP_TAKES_NO_ARGUMENTS_IT_CHECKS_THE_WORKING_TREE)),
                );
            }
            _ => {}
        }

        // 绑定条：变量使用情况（设计稿卡片底部 accent 条）
        let input_keys = editor
            .data
            .inputs
            .iter()
            .map(|row| row.key.trim().to_string())
            .filter(|key| !key.is_empty())
            .collect::<Vec<_>>();
        let var_keys = editor
            .data
            .vars
            .iter()
            .map(|row| row.key.trim().to_string())
            .filter(|key| !key.is_empty())
            .collect::<Vec<_>>();
        let binding = workflow_step_binding(index, &editor.data.steps, &input_keys, &var_keys);
        let summary = workflow_binding_summary(&binding);
        let has_unknown = !binding.unknown.is_empty();
        let (strip_bg, strip_fg) = if has_unknown {
            (ui_theme::FEEDBACK_WARNING_BG, ui_theme::FEEDBACK_WARNING_TEXT)
        } else if binding.used.is_empty() && binding.produces.is_some() {
            (ui_theme::FEEDBACK_SUCCESS_BG, ui_theme::FEEDBACK_SUCCESS_TEXT)
        } else if !binding.used.is_empty() {
            (ui_theme::PRIMARY_SUBTLE, ui_theme::PRIMARY)
        } else {
            (ui_theme::SURFACE_SUNKEN, ui_theme::CONTENT_SECONDARY)
        };
        card = card.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded(px(ui_theme::RADIUS_XS))
                .bg(rgb(strip_bg))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(strip_fg))
                        .child("$"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.0))
                        .text_color(rgb(strip_fg))
                        .child(summary),
                )
                .when(has_unknown, |this| {
                    this.child(
                        div()
                            .id(format!("workflow-editor-binding-goto-{index}"))
                            .flex_none()
                            .px_2()
                            .py(px(2.0))
                            .rounded(px(ui_theme::RADIUS_XS))
                            .cursor_pointer()
                            .text_size(px(10.0))
                            .bg(rgb(strip_fg))
                            .text_color(rgb(strip_bg))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.workflow_editor_jump_to_vars(cx);
                            }))
                            .child(khaslana::ui_i18n::text(messages::DEFINE)),
                    )
                }),
        );

        card.into_any_element()
    }

    /// 第 2 步空列表时的预设模板卡片区。
    fn render_wizard_presets(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_title(khaslana::ui_i18n::text(messages::START_FROM_A_PRESET_OPTIONAL)))
            .child(
                div().flex().flex_wrap().gap_2().children(
                    WORKFLOW_EDITOR_PRESETS
                        .iter()
                        .map(|preset| {
                            let preset = *preset;
                            div()
                                .id(format!("workflow-editor-preset-{:?}", preset))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .min_w(px(240.0))
                                .flex_1()
                                .p_3()
                                .border_1()
                                .border_color(rgb(ui_theme::BORDER_MUTED))
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.apply_workflow_editor_preset(preset, cx);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(rgb(ui_theme::PRIMARY))
                                        .child(preset.title()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                        .child(preset.description()),
                                )
                                .into_any_element()
                        })
                        .collect::<Vec<_>>(),
                ),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(messages::OR_SKIP_PRESETS_AND_CLICK_ADD_STEP_BELOW_TO_START)),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------------
    // 第 3 步：变量设置
    // ------------------------------------------------------------------

    fn render_wizard_step_vars(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let editor = self.workflow_editor.as_ref().expect("编辑器状态缺失");
        let data = &editor.data;

        let mut inputs_group = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(khaslana::ui_i18n::text(messages::USER_PROVIDED_VARIABLES_INPUTS)),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(messages::FILL_IN_ON_THE_RUN_PAGE_BEFORE_STARTING_THE_WORKFLOW)),
            );
        if data.inputs.is_empty() {
            inputs_group = inputs_group.child(placeholder_row(khaslana::ui_i18n::text(messages::NO_INPUT_VARIABLES)));
        } else {
            for index in 0..data.inputs.len() {
                inputs_group =
                    inputs_group.child(self.render_workflow_input_card(index, window, cx));
            }
        }
        inputs_group = inputs_group.child(workflow_editor_add_button(
            "workflow-editor-add-input",
            khaslana::ui_i18n::text(messages::ADD_INPUT_VARIABLE),
            |this| this.workflow_editor_add_input_row(),
            cx,
        ));

        let mut vars_group = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(khaslana::ui_i18n::text(messages::CUSTOM_VARIABLES_VARS)),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(messages::FIXED_WORKFLOW_VALUES_EXPRESSIONS_ARE_SUPPORTED)),
            );
        if data.vars.is_empty() {
            vars_group = vars_group.child(placeholder_row(khaslana::ui_i18n::text(messages::NO_CUSTOM_VARIABLES)));
        } else {
            for index in 0..data.vars.len() {
                vars_group = vars_group.child(self.render_workflow_var_card(index, window, cx));
            }
        }
        vars_group = vars_group.child(workflow_editor_add_button(
            "workflow-editor-add-var",
            khaslana::ui_i18n::text(messages::ADD_CUSTOM_VARIABLE),
            |this| this.workflow_editor_add_var_row(),
            cx,
        ));

        div()
            .flex()
            .gap_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_4()
                    .child(inputs_group)
                    .child(vars_group),
            )
            .child(workflow_guide_card(
                khaslana::ui_i18n::text(messages::CHECK_VARIABLE_BINDINGS),
                khaslana::ui_i18n::text(messages::MANAGE_ALL_DEFINITIONS_HERE_EACH_CARD_SHOWS_REFERENCING_STEPS_ADD),
            ))
            .into_any_element()
    }

    /// 输入变量卡片：键徽标 + 引用标签 + 四个字段 + 必填开关 + 删除。
    fn render_workflow_input_card(
        &self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let editor = self.workflow_editor.as_ref().expect("编辑器状态缺失");
        let Some(row) = editor.data.inputs.get(index) else {
            return div().into_any_element();
        };
        let key_live = self
            .workflow_editor_field_ref(WorkflowEditorFieldId::InputPart {
                index,
                part: WorkflowInputPart::Key,
            })
            .map(|field| field.value.clone())
            .unwrap_or_else(|| row.key.clone());
        let trimmed_key = key_live.trim().to_string();
        let referenced = if trimmed_key.is_empty() {
            Vec::new()
        } else {
            workflow_var_referenced_by_steps(&trimmed_key, &editor.data.steps)
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .rounded(px(ui_theme::RADIUS_MD))
            .bg(rgb(ui_theme::WB_PANEL))
            // 卡头：键徽标 + 引用标签 + 删除
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .px_2()
                            .py(px(2.0))
                            .rounded(px(ui_theme::RADIUS_XS))
                            .bg(rgb(ui_theme::PRIMARY_SUBTLE))
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(ui_theme::PRIMARY))
                            .child(if trimmed_key.is_empty() {
                                khaslana::ui_i18n::text(messages::UNNAMED).to_string()
                            } else {
                                trimmed_key.clone()
                            }),
                    )
                    .child(div().flex_1().min_w_0())
                    .when(!referenced.is_empty(), |this| {
                        this.child(
                            div()
                                .text_size(px(10.0))
                                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                .child(khaslana::ui_i18n::format(messages::REFERENCED_BY_STEPS, &[("steps", &referenced.iter().map(|step_no| step_no.to_string()).collect::<Vec<_>>().join("、"))])),
                        )
                    })
                    .child(workflow_editor_card_remove_button(
                        format!("workflow-editor-remove-input-{index}"),
                        move |this, cx| {
                            this.workflow_editor_remove_input_row(index);
                            cx.notify();
                        },
                        cx,
                    )),
            )
            // 字段两列排布
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(field_column(
                        khaslana::ui_i18n::text(messages::VARIABLE_NAME),
                        true,
                        self.document_input(
                            WorkflowEditorFieldId::InputPart {
                                index,
                                part: WorkflowInputPart::Key,
                            },
                            window,
                            cx,
                        ),
                    ))
                    .child(field_column(
                        khaslana::ui_i18n::text(messages::DISPLAY_NAME_OPTIONAL),
                        false,
                        self.document_input(
                            WorkflowEditorFieldId::InputPart {
                                index,
                                part: WorkflowInputPart::Label,
                            },
                            window,
                            cx,
                        ),
                    )),
            )
            .child(field_column(khaslana::ui_i18n::text(messages::DESCRIPTION_OPTIONAL_SHOWN_AT_RUN_TIME), false,
                self.document_input(WorkflowEditorFieldId::InputPart { index, part: WorkflowInputPart::Description }, window, cx)))
            .child(div().flex().flex_wrap().items_center().gap_3()
                .child(workflow_editor_field_label(khaslana::ui_i18n::text(messages::INPUT_TYPE), false))
                .child(div().w(px(140.0)).child(self.render_workflow_editor_input_type(index)))
                .child(div().flex().items_center().gap_2().child(self.toggle_switch(
                format!("workflow-editor-input-required-{index}"), row.required, false,
                move |this, next, _, _| { if let Some(row) = this.workflow_editor.as_mut().and_then(|editor| editor.data.inputs.get_mut(index)) { row.required = next; } }, cx,
                )).child(document::hint(khaslana::ui_i18n::text(messages::REQUIRED)))))
            .child(field_column(khaslana::ui_i18n::text(messages::DEFAULT_VALUE_OPTIONAL), false,
                self.document_input(WorkflowEditorFieldId::InputPart { index, part: WorkflowInputPart::Default }, window, cx)))
            .child(self.render_workflow_editor_options(index, window, cx))
            .into_any_element()
    }

    /// 自定义变量卡片：键徽标 + 引用标签 + 变量名/值字段 + 删除。
    fn render_workflow_var_card(
        &self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let editor = self.workflow_editor.as_ref().expect("编辑器状态缺失");
        let Some(row) = editor.data.vars.get(index) else {
            return div().into_any_element();
        };
        let key_live = self
            .workflow_editor_field_ref(WorkflowEditorFieldId::VarPart { index, key: true })
            .map(|field| field.value.clone())
            .unwrap_or_else(|| row.key.clone());
        let trimmed_key = key_live.trim().to_string();
        let referenced = if trimmed_key.is_empty() {
            Vec::new()
        } else {
            workflow_var_referenced_by_steps(&trimmed_key, &editor.data.steps)
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .rounded(px(ui_theme::RADIUS_MD))
            .bg(rgb(ui_theme::WB_PANEL))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .px_2()
                            .py(px(2.0))
                            .rounded(px(ui_theme::RADIUS_XS))
                            .bg(rgb(ui_theme::PRIMARY_SUBTLE))
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(ui_theme::PRIMARY))
                            .child(if trimmed_key.is_empty() {
                                khaslana::ui_i18n::text(messages::UNNAMED).to_string()
                            } else {
                                trimmed_key.clone()
                            }),
                    )
                    .child(div().flex_1().min_w_0())
                    .when(!referenced.is_empty(), |this| {
                        this.child(
                            div()
                                .text_size(px(10.0))
                                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                .child(khaslana::ui_i18n::format(messages::REFERENCED_BY_STEPS, &[("steps", &referenced.iter().map(|step_no| step_no.to_string()).collect::<Vec<_>>().join("、"))])),
                        )
                    })
                    .child(workflow_editor_card_remove_button(
                        format!("workflow-editor-remove-var-{index}"),
                        move |this, cx| {
                            this.workflow_editor_remove_var_row(index);
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(field_column(
                        khaslana::ui_i18n::text(messages::VARIABLE_NAME),
                        true,
                        self.document_input(
                            WorkflowEditorFieldId::VarPart {
                                index,
                                key: true,
                            },
                            window,
                            cx,
                        ),
                    ))
                    .child(field_column(
                        khaslana::ui_i18n::text(messages::VALUE),
                        false,
                        self.document_input(
                            WorkflowEditorFieldId::VarPart {
                                index,
                                key: false,
                            },
                            window,
                            cx,
                        ),
                    )),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------------
    // 第 4 步：完成（摘要 + JSON5 预览）
    // ------------------------------------------------------------------

    fn render_wizard_step_review(&self) -> gpui::AnyElement {
        let editor = self.workflow_editor.as_ref().expect("编辑器状态缺失");
        let data = &editor.data;

        let name = data.name.trim();
        let op_names = data
            .steps
            .iter()
            .map(|step| step.kind.display_name().to_string())
            .collect::<Vec<_>>();
        let steps_value = if data.steps.is_empty() {
            khaslana::ui_i18n::text(messages::NO_STEPS_ADDED_YET).to_string()
        } else {
            khaslana::ui_i18n::format(messages::STEPS, &[("arg0", &(data.steps.len()).to_string()), ("arg1", &(op_names.join("、")).to_string())])
        };
        let input_names = data
            .inputs
            .iter()
            .map(|row| row.key.trim().to_string())
            .filter(|key| !key.is_empty())
            .collect::<Vec<_>>();
        let var_names = data
            .vars
            .iter()
            .map(|row| row.key.trim().to_string())
            .filter(|key| !key.is_empty())
            .collect::<Vec<_>>();
        let inputs_value = if input_names.is_empty() {
            khaslana::ui_i18n::text(messages::NONE).to_string()
        } else {
            khaslana::ui_i18n::format(messages::MESSAGE, &[("arg0", &(input_names.len()).to_string()), ("arg1", &(input_names.join("、")).to_string())])
        };
        let vars_value = if var_names.is_empty() {
            khaslana::ui_i18n::text(messages::NONE).to_string()
        } else {
            khaslana::ui_i18n::format(messages::MESSAGE, &[("arg0", &(var_names.len()).to_string()), ("arg1", &(var_names.join("、")).to_string())])
        };
        let save_label = data
            .editing_path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("{}.json5", data.file_name.trim()));

        // JSON5 预览：合法时输出 pretty JSON（同为合法 JSON5）；否则给占位说明。
        let preview = build_workflow_definition(data)
            .ok()
            .and_then(|definition| serde_json::to_string_pretty(&definition).ok())
            .unwrap_or_else(|| {
                khaslana::ui_i18n::text(messages::M_2E7E840210)
                    .to_string()
            });

        let summary_rows = [
            (
                khaslana::ui_i18n::text(messages::TEMPLATE_NAME),
                if name.is_empty() {
                    khaslana::ui_i18n::text(messages::NOT_FILLED).to_string()
                } else {
                    name.to_string()
                },
            ),
            (khaslana::ui_i18n::text(messages::STEP_COUNT), steps_value),
            (khaslana::ui_i18n::text(messages::INPUT_VARIABLES), inputs_value),
            (khaslana::ui_i18n::text(messages::CUSTOM_VARIABLES), vars_value),
            (
                khaslana::ui_i18n::text(messages::RUN_REQUIREMENTS),
                if data.require_clean_worktree {
                    khaslana::ui_i18n::text(messages::CLEAN_WORKING_TREE).to_string()
                } else {
                    khaslana::ui_i18n::text(messages::ALLOW_DIRTY_WORKING_TREE).to_string()
                },
            ),
        ];

        div()
            .flex()
            .gap_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(px(340.0))
                    .flex_none()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_3()
                            .border_1()
                            .border_color(rgb(ui_theme::BORDER_MUTED))
                            .rounded(px(ui_theme::RADIUS_MD))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .child(khaslana::ui_i18n::text(messages::TEMPLATE_SUMMARY)),
                            )
                            .children(summary_rows.into_iter().map(|(label, value)| {
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(76.0))
                                            .flex_none()
                                            .text_size(px(11.0))
                                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                            .child(label.to_string()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(11.0))
                                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                            .child(value),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .p_2()
                            .rounded(px(ui_theme::RADIUS_XS))
                            .bg(rgb(ui_theme::SURFACE_SUNKEN))
                            .child(
                                div()
                                    .size(px(18.0))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .bg(rgb(ui_theme::PRIMARY_SUBTLE))
                                    .text_size(px(10.0))
                                    .text_color(rgb(ui_theme::PRIMARY))
                                    .child("⬇"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.0))
                                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                    .child(khaslana::ui_i18n::format(messages::WILL_SAVE_TO_THE_WORKFLOW_TEMPLATE_DIRECTORY, &[("save_label", &(save_label).to_string())])),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .child(khaslana::ui_i18n::text(messages::GENERATED_WORKFLOW_JSON5_PREVIEW)),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(khaslana::ui_i18n::text(messages::REVIEW_AND_CLICK_SAVE_TEMPLATE_TO_WRITE_THE_FILE_TO)),
                    )
                    .child(
                        div()
                            .p_3()
                            .border_1()
                            .border_color(rgb(ui_theme::BORDER_MUTED))
                            .rounded(px(ui_theme::RADIUS_MD))
                            .bg(rgb(ui_theme::SURFACE_SUNKEN))
                            .font_family("Consolas")
                            .text_size(px(10.5))
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .child(preview),
                    ),
            )
            .into_any_element()
    }
}

/// 右侧引导卡（accent 软底）：当前步的说明文案。各步共用样式。
fn workflow_guide_card(title: &'static str, body: &'static str) -> gpui::AnyElement {
    div()
        .w(px(250.0))
        .flex_none()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded(px(ui_theme::RADIUS_MD))
        .bg(rgb(ui_theme::PRIMARY_SUBTLE))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(rgb(ui_theme::PRIMARY))
                .child(title),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                .child(body),
        )
        .into_any_element()
}

/// 字段列：label + 输入框的纵向小列（变量卡片两列布局用）。
fn field_column(
    label: &'static str,
    required: bool,
    input: impl gpui::IntoElement,
) -> gpui::AnyElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(workflow_editor_field_label(label, required))
        .child(input)
        .into_any_element()
}

/// 变量卡片删除操作复用 Kit 的焦点、键盘和提示语义。
fn workflow_editor_card_remove_button(
    id: String,
    on_click: impl Fn(&mut RepositoryView, &mut Context<RepositoryView>) + 'static,
    cx: &mut Context<RepositoryView>,
) -> gpui::AnyElement {
    visual::icon_button(id, khaslana::ui_i18n::text(messages::DELETE_THIS_ITEM), gpui_kit::assets::IconName::Trash, true)
        .icon(visual::icon(gpui_kit::assets::IconName::Trash, ui_theme::DESTRUCTIVE))
        .on_click(cx.listener(move |this, _event, _window, cx| {
            on_click(this, cx);
        }))
        .into_any_element()
}

/// 步骤类型在选择器/图标位使用的简短符号。
fn workflow_step_kind_glyph(kind: WorkflowStepKind) -> &'static str {
    match kind {
        WorkflowStepKind::Invoke => "◇",
        WorkflowStepKind::Checkout => "⇄",
        WorkflowStepKind::Fetch => "↙",
        WorkflowStepKind::Pull => "↓",
        WorkflowStepKind::CreateBranch => "⑂",
        WorkflowStepKind::Merge => "⑃",
        WorkflowStepKind::Push => "↑",
        WorkflowStepKind::GuardRemoteBranch => "⊘",
        WorkflowStepKind::EnsureClean => "✓",
        WorkflowStepKind::AssertBranch => "＝",
        WorkflowStepKind::FilterBranches => "⌕",
        WorkflowStepKind::DeleteBranches => "✕",
    }
}
/// 字段 label（带必填红点星号）。
fn workflow_editor_field_label(label: &str, required: bool) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_1()
        .text_size(px(12.0))
        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
        .child(label.to_string())
        .when(required, |this| {
            this.child(div().text_color(rgb(ui_theme::DESTRUCTIVE)).child("*"))
        })
}

/// 步骤行的 ↑ ↓ ✕ 微型按钮组。
fn workflow_editor_step_row_actions(
    index: usize,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .child(workflow_editor_step_action_button("up", index, 0, "↑", cx))
        .child(workflow_editor_step_action_button(
            "down", index, 1, "↓", cx,
        ))
        .child(workflow_editor_step_action_button(
            "remove", index, 2, "✕", cx,
        ))
}

/// 单个步骤行微型按钮；action：0 上移 / 1 下移 / 2 删除。
fn workflow_editor_step_action_button(
    kind: &'static str,
    index: usize,
    action: u8,
    label: &'static str,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    div()
        .id(format!("workflow-editor-step-{index}-{kind}"))
        .size(px(20.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(ui_theme::RADIUS_XS))
        .text_size(px(11.0))
        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
        .on_click(cx.listener(move |this, _event, _window, cx| {
            match action {
                0 => this.workflow_editor_move_step(index, true),
                1 => this.workflow_editor_move_step(index, false),
                _ => this.workflow_editor_remove_step(index),
            }
            cx.notify();
        }))
        .child(label)
}

/// 步骤类型下拉菜单的选项列表：常用 6 种一组，高级 5 种一组（分组标题），
/// 当前类型带 ✓ 前缀。点击选中后收起菜单。
#[allow(clippy::too_many_arguments)]
fn render_workflow_kind_menu_items(
    index: usize,
    current: WorkflowStepKind,
    menu_id: &str,
    cx: &mut Context<RepositoryView>,
) -> Vec<gpui::AnyElement> {
    let mut items: Vec<gpui::AnyElement> = Vec::new();
    let all_kinds = WorkflowStepKind::all();
    let split = WorkflowStepKind::COMMON_COUNT;
    let groups: [(&str, &[WorkflowStepKind]); 2] =
        [(khaslana::ui_i18n::text(messages::COMMON), &all_kinds[..split]), (khaslana::ui_i18n::text(messages::ADVANCED), &all_kinds[split..])];
    for (group_label, kinds) in groups {
        items.push(
            div()
                .px_3()
                .pt_2()
                .pb_1()
                .text_size(px(10.0))
                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                .child(group_label.to_string())
                .into_any_element(),
        );
        for candidate in kinds {
            let selected = *candidate == current;
            let kind = *candidate;
            items.push(
                div()
                    .id(format!("{menu_id}-item-{}", candidate.op_name()))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .text_size(px(12.0))
                    .text_color(rgb(if selected {
                        ui_theme::PRIMARY
                    } else {
                        ui_theme::CONTENT_PRIMARY
                    }))
                    .bg(rgb(if selected {
                        ui_theme::PRIMARY_SUBTLE
                    } else {
                        ui_theme::WB_PANEL
                    }))
                    .cursor_pointer()
                    .hover(|this| this.bg(rgb(ui_theme::PRIMARY_SUBTLE)))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.workflow_editor_set_step_kind(index, kind);
                        this.workflow_editor_close_kind_menu();
                        cx.notify();
                    }))
                    .child(candidate.display_name().to_string())
                    .when(selected, |this| {
                        this.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(ui_theme::PRIMARY))
                                .child("✓"),
                        )
                    })
                    .into_any_element(),
            );
        }
        if group_label == khaslana::ui_i18n::text(messages::COMMON) {
            items.push(menu_separator().into_any_element());
        }
    }
    items
}

/// 高级区的「+ 添加」按钮。
fn workflow_editor_add_button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&mut RepositoryView) + 'static,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .min_h(px(28.0))
        .px_3()
        .border_1()
        .border_color(rgb(ui_theme::BORDER_MUTED))
        .rounded(px(ui_theme::RADIUS_XS))
        .cursor_pointer()
        .text_size(px(12.0))
        .text_color(rgb(ui_theme::PRIMARY))
        .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
        .on_click(cx.listener(move |this, _event, _window, cx| {
            on_click(this);
            cx.notify();
        }))
        .child(label)
}

#[cfg(test)]
#[path = "tests/workflow_editor.rs"]
mod tests;
