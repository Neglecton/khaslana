#[path = "ui_resources/code_index_view_messages.rs"]
mod messages;

// 设置中心「代码索引」页：MCP 接入卡 + 多仓库列表（每仓库开关、状态徽标、
// 进度条与增量/重建/删除入口）。列表条目在打开设置页时构建（已打开 tabs +
// 最近仓库 + 索引偏好记录三路合并），随设置页内容区整体滚动；任务仍为全局
// 单任务（code_index_task 守卫），事件按仓库与任务身份回传
// （索引中关闭仓库标签不影响完成落盘）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use gpui::{Context, Window, div, prelude::*, px};
use gpui_kit::component::setting::{SettingGroup, SettingItem};

use crate::tasks::TaskKind;
use crate::ui::{
    components::{dialog_actions, dialog_panel},
    theme::{self as ui_theme, rgb},
};
use crate::{
    CodeIndexListEntry, CodeIndexTaskState, DialogState, FieldId, RepositoryView, UiEvent,
    normalize_repo_path, send_ui_event,
};
use khaslana::code_index::{
    IndexRunStats, PipelineOptions, RunOutcome, open_index_db_path, read_index_stats, run_index,
};

/// 仓库卡片状态徽标：活跃任务优先于等待与数据状态。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CodeIndexEntryStatus {
    /// 该仓库的索引任务正在运行。
    Running,
    Queued(usize),
    Cancelling,
    /// 已启用且存在索引数据。
    Indexed,
    /// 已停用但索引数据保留（开关关闭不删数据）。
    DisabledWithData,
    /// 从未建立索引。
    NotIndexed,
}

impl CodeIndexEntryStatus {
    fn label(self) -> String {
        match self {
            CodeIndexEntryStatus::Queued(n) => return khaslana::ui_i18n::format(messages::QUEUED_POSITION_N, &[("n", &(n).to_string())]),
            CodeIndexEntryStatus::Cancelling => khaslana::ui_i18n::text(messages::CANCELLING),
            CodeIndexEntryStatus::Running => khaslana::ui_i18n::text(messages::INDEXING),
            CodeIndexEntryStatus::Indexed => khaslana::ui_i18n::text(messages::INDEXED),
            CodeIndexEntryStatus::DisabledWithData => khaslana::ui_i18n::text(messages::DISABLED),
            CodeIndexEntryStatus::NotIndexed => khaslana::ui_i18n::text(messages::NOT_INDEXED),
        }.to_string()
    }
}

/// 卡片状态判定（纯函数）：运行中优先，其次按「有数据 + 开关」分派。
fn code_index_entry_status(running: bool, enabled: bool, has_stats: bool) -> CodeIndexEntryStatus {
    if running {
        CodeIndexEntryStatus::Running
    } else if has_stats {
        if enabled {
            CodeIndexEntryStatus::Indexed
        } else {
            CodeIndexEntryStatus::DisabledWithData
        }
    } else {
        CodeIndexEntryStatus::NotIndexed
    }
}

/// 仓库列表过滤（纯函数）：按名称或路径子串匹配，大小写不敏感，空串放行全部。
fn code_index_entry_matches_filter(entry: &CodeIndexListEntry, filter: &str) -> bool {
    let needle = filter.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    entry.name.to_lowercase().contains(&needle) || entry.path.to_lowercase().contains(&needle)
}

/// 显示与批量操作共用同一筛选快照；稳定排序保留有数据/无数据组内原顺序。
fn code_index_filtered_entries<'a>(
    entries: &'a [CodeIndexListEntry],
    stats: &HashMap<String, khaslana::code_index::IndexStats>,
    filter: &str,
) -> Vec<&'a CodeIndexListEntry> {
    let mut entries: Vec<_> = entries.iter()
        .filter(|entry| code_index_entry_matches_filter(entry, filter)).collect();
    entries.sort_by_key(|entry| !stats.contains_key(&entry.repo_key));
    entries
}

/// 显示名：路径末段（保留原大小写）。
fn code_index_display_name(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|seg| !seg.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// 列表条目去重入列（已见 repo_key 跳过）。
fn push_code_index_entry(
    path_str: String,
    entries: &mut Vec<CodeIndexListEntry>,
    seen: &mut HashSet<String>,
) {
    let repo_key = normalize_repo_path(Path::new(&path_str));
    if seen.insert(repo_key.clone()) {
        entries.push(CodeIndexListEntry {
            name: code_index_display_name(&path_str),
            path: path_str,
            repo_key,
        });
    }
}

/// 同帧多卡渲染的交互元素必须唯一 ElementId：`app_button` 等内部以 label
/// 作为元素 id，卡片列里多个同 label 按钮会共享元素状态（第一张卡可点、
/// 其余点击丢失）。用仓库键 + 动作包一层有 id 的容器隔离状态路径。
fn code_index_interactive_host(
    repo_key: &str,
    action: &str,
    inner: impl IntoElement,
) -> gpui::AnyElement {
    div()
        .id(format!("code-index-{action}-{}", repo_key))
        .child(inner)
        .into_any_element()
}

impl RepositoryView {
    // ------------------------------------------------------------------
    // 路径与偏好
    // ------------------------------------------------------------------

    /// 当前活动仓库的规范化路径（设置页/全局符号搜索面板作用对象）。
    pub(crate) fn active_repo_key(&self) -> Option<String> {
        let tab = self.active_tab()?;
        let path = tab.repo_path.as_ref()?;
        Some(normalize_repo_path(path))
    }

    /// 某仓库的索引库文件路径（数据目录不可用时 None）。
    pub(crate) fn index_db_path(repo_key: &str) -> Option<PathBuf> {
        let data_dir = khaslana::storage::active_data_dir()?;
        open_index_db_path(&data_dir, &khaslana::ai::review_store::repo_key(repo_key)).ok()
    }

    // ------------------------------------------------------------------
    // 设置页渲染
    // ------------------------------------------------------------------

    /// 设置中心「代码索引」页的分组（Kit `SettingGroup` 列表）。
    ///
    /// 内容与旧 `render_code_index_settings_dialog` 对应，拆成两组：
    /// 「MCP 服务器」（说明 + 启动命令只读值与复制按钮）与「仓库」
    /// （过滤输入 + 仓库卡片 + 空列表提示 + 索引说明）。卡片仍由
    /// `render_code_index_repo_card` 渲染：交互 id 隔离、全局单任务守卫与
    /// `TextFieldState` 输入宿主语义不变；复制按钮行为与旧页一致。
    /// `Entity` 非 `Copy`，每个 `move` 闭包前重新取 `view`，避免所有权
    /// 已转移后再用；闭包均为 `Fn`，捕获的配置串在闭包体内克隆消费。
    pub(crate) fn settings_code_index_groups(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<SettingGroup> {
        let repo_display = self
            .active_tab()
            .and_then(|tab| tab.repo_path.as_ref())
            .map(|p| p.to_string_lossy().to_string());
        let filter = self.code_index_filter.value.clone();
        let entries = code_index_filtered_entries(&self.code_index_list_entries, &self.code_index_stats, &filter);
        // 配置片段为多仓库形态（零仓库耦合，一条配置服务所有已索引仓库）。
        // 单仓库高级用法可在 args 末尾追加 "<仓库路径>"。
        let mcp_config = {
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/"))
                .unwrap_or_else(|_| "klado.exe".to_string());
            format!(
                r#"{{"mcpServers":{{"khaslana-code-index":{{"command":"{exe}","args":["mcp"]}}}}}}"#
            )
        };

        let view = cx.entity();
        let mcp_config_value = mcp_config.clone();
        let mcp_config_copy = mcp_config;
        // 说明条目单独成链：说明闭包移走 view 后，启动命令条目重新取一份
        // （Entity 非 Copy，不能跨 move 闭包复用）。
        let mcp_group = SettingGroup::new()
            .item(crate::settings_center::settings_group_heading(
                khaslana::ui_i18n::text(messages::MCP_SERVER),
                Some(khaslana::ui_i18n::text(messages::MULTI_REPOSITORY_MODE_ONE_CONFIGURATION_SERVES_ALL_INDEXED_REPOSITORIES).into()),
            ))
            // 说明走 Element 条目：全宽文字容器内自然换行，不受设置项
            // 行内控件区 auto 宽度挤压。
            .item(SettingItem::render(move |_options, _window, cx| {
                view.update(cx, |_this, _cx| {
                    div()
                        .text_size(px(12.0))
                        .line_height(px(18.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(khaslana::ui_i18n::text(messages::EXPOSE_CODE_INDEXING_AS_MCP_TOOLS_TO_EXTERNAL_AI_CLIENTS))
                })
            }));
        let view = cx.entity();
        // 长配置独占一行并自然换行，复制按钮不参与配置文本的宽度分配。
        let mcp_group = mcp_group.item(
            SettingItem::render(move |_options, _window, cx| {
                // 闭包是 Fn：每次渲染克隆两份配置，分别供只读值与复制按钮消费。
                let display_config = mcp_config_value.clone();
                let copy_config = mcp_config_copy.clone();
                view.update(cx, |this, cx| {
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w(px(0.0))
                        .gap_2()
                        .child(crate::settings_center::settings_item_body(
                            khaslana::ui_i18n::text(messages::STARTUP_COMMAND),
                            None,
                            div().flex_shrink_0().child(this.button(
                                khaslana::ui_i18n::text(messages::COPY_MCP_CONFIGURATION),
                                true,
                                move |this, _, cx| {
                                    // on_click 是 Fn：闭包体内克隆写入，不能直接消费捕获的配置。
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        copy_config.clone(),
                                    ));
                                    this.notify_success(khaslana::ui_i18n::text(messages::MCP_CONFIGURATION_COPIED), cx);
                                },
                                cx,
                            )),
                        ))
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .px_2()
                                .py_1()
                                .rounded(px(ui_theme::RADIUS_XS))
                                .bg(rgb(ui_theme::SURFACE_SUNKEN))
                                .text_size(px(11.0))
                                // 启动命令值等宽显示（设计稿 settings-light-code-index）。
                                .font_family("Consolas")
                                .line_height(px(16.0))
                                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                .whitespace_normal()
                                .cursor_text()
                                .child(gpui_kit::base::SelectableText::new(
                                    "code-index-mcp-startup-command",
                                    display_config,
                                )),
                        )
                })
            })
            .keywords([khaslana::ui_i18n::text(messages::STARTUP_COMMAND), khaslana::ui_i18n::text(messages::COPY_MCP_CONFIGURATION)]),
        );

        // 仓库组：过滤输入 + 仓库卡片 + 空列表提示 + 索引说明。
        let view = cx.entity();
        let mut repo_group = SettingGroup::new()
            .item(crate::settings_center::settings_group_heading(
                khaslana::ui_i18n::text(messages::REPOSITORIES),
                Some(khaslana::ui_i18n::format(messages::ENTRIES_REPOSITORIES_FILTER_BY_NAME_OR_PATH, &[("entries", &(entries.len()).to_string())]).into()),
            ))
            .item(crate::settings_center::settings_item_row(
                khaslana::ui_i18n::text(messages::FILTER_REPOSITORIES),
                None,
                move |_options, window, cx| {
                    view.update(cx, |this, cx| {
                        div().w(px(280.0)).max_w_full().child(this.input(
                            FieldId::CodeIndexFilter,
                            true,
                            window,
                            cx,
                        ))
                    })
                },
            ));
        let view = cx.entity();
        repo_group = repo_group.item(SettingItem::render(move |_options, _window, cx| {
            view.update(cx, |this, cx| {
                use crate::ui::components::{settings_command_button, SettingsButtonTone};
                let enabled = !this.current_code_index_batch_keys().is_empty();
                let mut row = div().flex().flex_wrap().items_center().gap_2().w_full().min_w(px(0.0));
                for (value, label, id) in [(true, khaslana::ui_i18n::text(messages::ENABLE_ALL), "code-index-enable-all"), (false, khaslana::ui_i18n::text(messages::DISABLE_ALL), "code-index-disable-all")] {
                    let view = view.clone();
                    row = row.child(settings_command_button(id, label,
                        if value { SettingsButtonTone::Primary } else { SettingsButtonTone::Secondary }, enabled, cx)
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                // Kit 可保留条目闭包；业务对象必须按点击时的筛选与统计取快照。
                                let keys = this.current_code_index_batch_keys();
                                this.batch_code_index_enabled(&keys, value, cx);
                            });
                        }));
                }
                row.child(div().text_size(px(12.0)).text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(if enabled { khaslana::ui_i18n::text(messages::ONLY_AFFECTS_FILTERED_REPOSITORIES_DISABLING_KEEPS_INDEX_DATA) } else { khaslana::ui_i18n::text(messages::NO_MATCHING_REPOSITORIES_FOR_BULK_OPERATIONS) }))
            })
        }).keywords([khaslana::ui_i18n::text(messages::ENABLE_ALL), khaslana::ui_i18n::text(messages::DISABLE_ALL), khaslana::ui_i18n::text(messages::BULK_INDEXING)]));
        for entry in &entries {
            // CodeIndexListEntry 未 derive Clone，而 render 闭包要求 'static：
            // 按字段克隆构造一份移入闭包。
            let card_entry = CodeIndexListEntry {
                repo_key: entry.repo_key.clone(),
                name: entry.name.clone(),
                path: entry.path.clone(),
            };
            // Element 条目无 keywords 时 Kit 搜索期间不可见；补仓库名与路径，
            // 搜索即可直接定位到对应卡片。
            let card_keywords = [card_entry.name.clone(), card_entry.path.clone()];
            let view = cx.entity();
            repo_group = repo_group.item(
                SettingItem::render(move |_options, _window, cx| {
                    view.update(cx, |this, cx| this.render_code_index_repo_card(&card_entry, cx))
                })
                .keywords(card_keywords),
            );
        }
        if entries.is_empty() {
            // 空列表两种口径与旧页一致：有活动仓库是过滤无结果，否则是未开仓库。
            let empty_hint = match repo_display {
                Some(_) => khaslana::ui_i18n::text(messages::NO_MATCHING_REPOSITORIES).to_string(),
                None => khaslana::ui_i18n::text(messages::NO_REPOSITORIES_ARE_OPEN_OPEN_ONE_FROM_THE_REPOSITORY_SWITCHER)
                    .to_string(),
            };
            let view = cx.entity();
            repo_group = repo_group.item(SettingItem::render(move |_options, _window, cx| {
                view.update(cx, |_this, _cx| {
                    div()
                        .text_size(px(12.0))
                        .line_height(px(18.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        // render 闭包是 Fn：文案克隆后消费，不能直接移入 child。
                        .child(empty_hint.clone())
                })
            }));
        }
        // 底部索引说明并入「仓库」组末尾：侧栏仍保持「MCP 服务器 / 仓库」
        // 两个锚点（设计文档 §3 映射），不新增分组。
        let view = cx.entity();
        repo_group = repo_group.item(SettingItem::render(move |_options, _window, cx| {
            view.update(cx, |_this, _cx| {
                div()
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(messages::THE_INDEX_USES_TREE_SITTER_TO_PARSE_THE_WORKING_TREE))
            })
        }));

        vec![mcp_group, repo_group]
    }

    /// 单张仓库卡片：头行（头像 + 名称 + 状态徽标 + 滑动开关）、路径、
    /// 状态行（进度条 / 统计 / 说明）与操作按钮行。
    fn render_code_index_repo_card(
        &self,
        entry: &CodeIndexListEntry,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let running = self
            .code_index_task
            .as_ref()
            .is_some_and(|task| task.repo_path == entry.repo_key);
        let enabled = self.code_index_enabled_cache.contains(&entry.repo_key);
        let stats = self.code_index_stats.get(&entry.repo_key);
        let cancelling = running && self.code_index_task.as_ref()
            .is_some_and(|t| t.cancel.load(Ordering::Relaxed));
        let queued = self.code_index_queue.position(&entry.repo_key);
        let status = if cancelling {
            CodeIndexEntryStatus::Cancelling
        } else if running {
            CodeIndexEntryStatus::Running
        } else if let Some(position) = queued {
            CodeIndexEntryStatus::Queued(position)
        } else {
            code_index_entry_status(false, enabled, stats.is_some())
        };

        // 开关：切换该仓库偏好；开启且无在途任务时立即全量建索引。
        let toggle_repo = entry.repo_key.clone();

        // 其他仓库运行不妨碍入队；同仓库运行/等待复用已有请求。
        let actions_free = !running && queued.is_none();

        let mut card = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .w_full()
            .p_3()
            .rounded(px(ui_theme::RADIUS_XS))
            .border_1()
            .border_color(rgb(if running {
                ui_theme::PRIMARY
            } else {
                ui_theme::BORDER_MUTED
            }));
        // 头行。
        card = card.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .w_full()
                .child(crate::repo_avatar(&entry.name))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(entry.name.clone()),
                )
                .child(code_index_status_pill(status))
                .child(div().flex_1())
                .child(self.toggle_switch(
                    format!("code-index-toggle-{}", entry.repo_key),
                    enabled,
                    false,
                    move |this, next, _, cx| {
                        this.set_code_index_enabled_for(&toggle_repo, next, cx);
                    },
                    cx,
                )),
        );
        // 路径行。
        card = card.child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(entry.path.clone()),
        );
        // 状态行。
        card = card.child(match (status, stats) {
            (CodeIndexEntryStatus::Running | CodeIndexEntryStatus::Cancelling, _) => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(code_index_progress_bar(
                    self.code_index_progress_done,
                    self.code_index_progress_total,
                ))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(if self.code_index_progress_message.is_empty() {
                            khaslana::ui_i18n::text(messages::INDEXING_2).to_string()
                        } else {
                            khaslana::ui_i18n::resolve(&self.code_index_progress_message)
                        }),
                )
                .into_any_element(),
            (_, Some(s)) => {
                let text = match status {
                    CodeIndexEntryStatus::DisabledWithData => {
                        khaslana::ui_i18n::format(messages::INDEX_DISABLED_DATA_RETAINED_S, &[("s", &(code_index_stats_line(s)).to_string())])
                    }
                    _ => code_index_stats_line(s),
                };
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(text)
                    .into_any_element()
            }
            (_, None) => {
                let text = if enabled {
                    khaslana::ui_i18n::text(messages::NO_INDEX_YET_A_FULL_INDEX_WILL_BE_BUILT_AUTOMATICALLY).to_string()
                } else {
                    khaslana::ui_i18n::text(messages::NOT_INDEXED_ENABLE_THE_SWITCH_TO_BUILD_A_FULL_INDEX).to_string()
                };
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(text)
                    .into_any_element()
            }
        });
        if running {
            if let Some(stats) = stats {
                card = card.child(div().text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY)).child(code_index_stats_line(stats)));
            }
        }
        // 按钮行（按状态给出可用动作）。Fn 闭包可被多次调用，捕获的仓库键
        // 在闭包体内克隆后传入；每个按钮包一层唯一 id 容器隔离元素状态
        //（app_button 以 label 作元素 id，多卡同帧渲染会冲突）。
        let repo_increment = entry.repo_key.clone();
        let repo_rebuild = entry.repo_key.clone();
        let repo_delete = entry.repo_key.clone();
        let display_delete = entry.name.clone();
        let repo_rebuild_disabled = entry.repo_key.clone();
        let repo_delete_2 = entry.repo_key.clone();
        let display_delete_2 = entry.name.clone();
        let buttons: Vec<gpui::AnyElement> = match status {
            CodeIndexEntryStatus::Running => vec![
                code_index_interactive_host(
                    &entry.repo_key,
                    "cancel",
                    self.button(
                        khaslana::ui_i18n::text(messages::CANCEL),
                        true,
                        |this, _, cx| {
                            this.cancel_code_index(cx);
                        },
                        cx,
                    ),
                ),
                code_index_interactive_host(
                    &entry.repo_key,
                    "increment-disabled",
                    self.button(khaslana::ui_i18n::text(messages::INCREMENTAL_UPDATE), false, |_this, _, _| {}, cx),
                ),
                code_index_interactive_host(
                    &entry.repo_key,
                    "rebuild-disabled",
                    self.button(khaslana::ui_i18n::text(messages::REBUILD_INDEX), false, |_this, _, _| {}, cx),
                ),
            ],
            CodeIndexEntryStatus::Indexed => vec![
                code_index_interactive_host(
                    &entry.repo_key,
                    "increment",
                    self.button(
                        khaslana::ui_i18n::text(messages::INCREMENTAL_UPDATE),
                        actions_free,
                        move |this, _, cx| {
                            this.start_code_index_task_for_repo(&repo_increment, false, cx);
                        },
                        cx,
                    ),
                ),
                code_index_interactive_host(
                    &entry.repo_key,
                    "rebuild",
                    self.button(
                        khaslana::ui_i18n::text(messages::REBUILD_INDEX),
                        actions_free,
                        move |this, _, cx| {
                            this.start_code_index_task_for_repo(&repo_rebuild, true, cx);
                        },
                        cx,
                    ),
                ),
                code_index_interactive_host(
                    &entry.repo_key,
                    "delete",
                    self.danger_button(
                        khaslana::ui_i18n::text(messages::DELETE_INDEX_DATA),
                        true,
                        move |this, _, _| {
                            this.request_delete_code_index(
                                display_delete.clone(),
                                repo_delete.clone(),
                            );
                        },
                        cx,
                    ),
                ),
            ],
            CodeIndexEntryStatus::DisabledWithData => vec![
                code_index_interactive_host(
                    &entry.repo_key,
                    "rebuild",
                    self.button(
                        khaslana::ui_i18n::text(messages::REBUILD_INDEX),
                        actions_free,
                        move |this, _, cx| {
                            this.start_code_index_task_for_repo(&repo_rebuild_disabled, true, cx);
                        },
                        cx,
                    ),
                ),
                code_index_interactive_host(
                    &entry.repo_key,
                    "delete",
                    self.danger_button(
                        khaslana::ui_i18n::text(messages::DELETE_INDEX_DATA),
                        true,
                        move |this, _, _| {
                            this.request_delete_code_index(
                                display_delete_2.clone(),
                                repo_delete_2.clone(),
                            );
                        },
                        cx,
                    ),
                ),
            ],
            CodeIndexEntryStatus::Cancelling => vec![
                self.button(khaslana::ui_i18n::text(messages::CANCELLING_2), false, |_, _, _| {}, cx).into_any_element(),
            ],
            CodeIndexEntryStatus::Queued(_) => vec![
                code_index_interactive_host(&entry.repo_key, "rebuild-queued",
                    self.button(khaslana::ui_i18n::text(messages::REBUILD_INDEX), stats.is_some(), move |this, _, cx| {
                        this.start_code_index_task_for_repo(&repo_rebuild, true, cx);
                    }, cx)),
                code_index_interactive_host(&entry.repo_key, "delete-queued",
                    self.danger_button(khaslana::ui_i18n::text(messages::DELETE_INDEX_DATA), stats.is_some(), move |this, _, _| {
                        this.request_delete_code_index(display_delete.clone(), repo_delete.clone());
                    }, cx)),
            ],
            CodeIndexEntryStatus::NotIndexed => vec![],
        };
        if !buttons.is_empty() {
            let mut row = div().flex().items_center().gap_1p5();
            for button in buttons {
                row = row.child(button);
            }
            if status == CodeIndexEntryStatus::Running {
                row = row.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(khaslana::ui_i18n::text(messages::ONLY_ONE_INDEXING_TASK_CAN_RUN_AT_A_TIME)),
                );
            }
            card = card.child(row);
        }
        card.into_any_element()
    }

    // ------------------------------------------------------------------
    // 动作
    // ------------------------------------------------------------------

    /// 开关切换（任意仓库）：写偏好表；开启即发起全量索引，关闭保留已建数据。
    pub(crate) fn set_code_index_enabled_for(
        &mut self,
        repo_key: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        match self.storage.set_code_index_enabled(repo_key, enabled) {
            Ok(()) => {}
            Err(err) => {
                self.notify_error(khaslana::ui_i18n::format(messages::FAILED_TO_SAVE_INDEX_SETTINGS_ERR, &[("err", &(err).to_string())]), cx);
                return;
            }
        }
        self.apply_code_index_enabled(repo_key, enabled, cx);
        self.advance_code_index_queue(cx);
        cx.notify();
    }

    fn apply_code_index_enabled(&mut self, repo_key: &str, enabled: bool, cx: &mut Context<Self>) {
        if enabled {
            let was_enabled = self.code_index_enabled_cache.contains(repo_key);
            self.code_index_enabled_cache.insert(repo_key.to_string());
            let busy = self.code_index_task.as_ref().is_some_and(|t|
                t.repo_path == repo_key && !t.cancel.load(Ordering::Relaxed));
            if !busy && (!was_enabled || self.code_index_queue.position(repo_key).is_none()) {
                self.code_index_queue.push(repo_key,
                    !was_enabled || !self.code_index_stats.contains_key(repo_key), true, true);
            }
        } else {
            self.code_index_enabled_cache.remove(repo_key);
            self.code_index_queue.remove(repo_key);
            if self.code_index_task.as_ref().is_some_and(|t| t.repo_path == repo_key) {
                self.cancel_code_index(cx);
            }
            self.status = khaslana::ui_i18n::encode(messages::CODE_INDEXING_DISABLED_EXISTING_INDEX_DATA_RETAINED, &[]);
        }
    }

    fn current_code_index_batch_keys(&self) -> Vec<String> {
        code_index_filtered_entries(&self.code_index_list_entries, &self.code_index_stats,
            &self.code_index_filter.value).into_iter().map(|entry| entry.repo_key.clone()).collect()
    }

    fn batch_code_index_enabled(&mut self, repo_keys: &[String], enabled: bool, cx: &mut Context<Self>) {
        if let Err(err) = self.storage.set_code_index_enabled_batch(repo_keys, enabled) {
            self.notify_error(khaslana::ui_i18n::format(messages::FAILED_TO_SAVE_INDEX_SETTINGS_ERR, &[("err", &(err).to_string())]), cx);
            return;
        }
        for repo in repo_keys {
            self.apply_code_index_enabled(repo, enabled, cx);
        }
        self.advance_code_index_queue(cx);
        cx.notify();
    }

    fn advance_code_index_queue(&mut self, cx: &mut Context<Self>) {
        while self.code_index_task.is_none() {
            let Some(request) = self.code_index_queue.pop() else { break };
            if !request.eligible(self.code_index_enabled_cache.contains(&request.repo_key)) {
                continue;
            }
            if !Path::new(&request.repo_key).is_dir() {
                self.status = khaslana::ui_i18n::encode(messages::INDEX_SKIPPED_REPOSITORY_PATH_UNAVAILABLE_REPO_KEY, &[("repo_key", &(request.repo_key).to_string())]);
                continue;
            }
            self.spawn_code_index_task_for(&request.repo_key, request.force_full, request.user_initiated, cx);
        }
    }

    /// 设置页列表按钮入口（显式仓库键；全局单任务守卫）。
    pub(crate) fn start_code_index_task_for_repo(
        &mut self,
        repo_key: &str,
        force_full: bool,
        cx: &mut Context<Self>,
    ) {
        if self.code_index_task.as_ref().is_some_and(|t| t.repo_path == repo_key) {
            return;
        }
        self.code_index_queue.push(repo_key, force_full, true, false);
        self.advance_code_index_queue(cx);
        cx.notify();
    }

    /// 「删除索引数据」按钮：打开按仓库键寻址的确认弹窗。
    fn request_delete_code_index(&mut self, display_name: String, repo_key: String) {
        self.active_dialog = Some(DialogState::ConfirmDeleteCodeIndex {
            repo_key,
            display_name,
        });
    }

    /// 发起索引任务（按显式仓库键构造；自动触发可能来自非活动 tab 的事件）。
    ///
    /// `user_initiated` 标记是否由用户主动触发：只有主动触发的任务完成时弹
    /// 提示，自动刷新（仓库加载 / 工作区操作后的增量检查）静默更新状态。
    fn spawn_code_index_task_for(
        &mut self,
        repo_key: &str,
        force_full: bool,
        user_initiated: bool,
        cx: &mut Context<Self>,
    ) {
        if self.code_index_task.is_some() {
            return;
        }
        let Some(db_path) = Self::index_db_path(repo_key) else {
            self.status = khaslana::ui_i18n::encode(messages::CODE_INDEX_UNAVAILABLE_CANNOT_CREATE_THE_DATA_DIRECTORY, &[]);
            return;
        };

        let cancel = Arc::new(AtomicBool::new(false));
        let task_id = next_code_index_request_id();
        self.code_index_stats_requests.remove(repo_key);
        self.code_index_task = Some(CodeIndexTaskState {
            task_id,
            repo_path: repo_key.to_string(),
            cancel: Arc::clone(&cancel),
            user_initiated,
        });
        self.code_index_progress_message = khaslana::ui_i18n::encode(messages::PREPARING_INDEX, &[]);
        self.code_index_progress_done = 0;
        self.code_index_progress_total = 0;

        let tx = self.tx.clone();
        let task_repo = repo_key.to_string();
        self.tasks.spawn(TaskKind::Index, move || {
            let event = code_index_task_event(task_id, &task_repo, || {
                let progress_tx = tx.clone();
                let event_repo = task_repo.clone();
                let mut options = PipelineOptions::new(
                    Arc::clone(&cancel),
                    Box::new(move |progress| {
                        send_ui_event(
                            &progress_tx,
                            UiEvent::CodeIndexProgress {
                                task_id,
                                repo_path: event_repo.clone(),
                                message: progress.message,
                                done: progress.done,
                                total: progress.total,
                            },
                        );
                    }),
                );
                run_index(Path::new(&task_repo), &db_path, force_full, &mut options)
            });
            if let Some(event) = event {
                send_ui_event(&tx, event);
            }
        });
        cx.notify();
    }

    /// 自动触发与手动请求共用 FIFO；运行期间至多合并一个后续增量检查。
    pub(crate) fn maybe_auto_code_index_refresh(
        &mut self,
        repo_path: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = repo_path else { return };
        let repo_key = normalize_repo_path(path);
        if !self.code_index_enabled_cache.contains(&repo_key) {
            return;
        }
        // 自动触发来自后台事件，目标仓库可能不是活动 tab——按显式键构造。
        if self.code_index_task.as_ref().is_some_and(|t|
            t.repo_path == repo_key && t.cancel.load(Ordering::Relaxed)) {
            return;
        }
        self.code_index_queue.push(&repo_key, false, false, true);
        self.advance_code_index_queue(cx);
        cx.notify();
    }

    pub(crate) fn cancel_code_index(&mut self, cx: &mut Context<Self>) {
        if let Some(task) = self.code_index_task.as_ref() {
            self.code_index_queue.remove(&task.repo_path);
            task.cancel.store(true, Ordering::Relaxed);
            self.status = khaslana::ui_i18n::encode(messages::CANCELLING_CODE_INDEXING, &[]);
            cx.notify();
        }
    }

    pub(crate) fn handle_code_index_cancelled(&mut self, task_id: u64, repo_path: String, cx: &mut Context<Self>) {
        if take_code_index_terminal(&mut self.code_index_task, &repo_path, task_id).is_none() {
            return;
        }
        self.code_index_progress_message.clear();
        self.code_index_progress_done = 0;
        self.code_index_progress_total = 0;
        self.status = khaslana::ui_i18n::encode(messages::CODE_INDEXING_CANCELLED, &[]);
        self.request_code_index_stats(&repo_path);
        self.advance_code_index_queue(cx);
        cx.notify();
    }

    pub(crate) fn confirm_delete_code_index_now(&mut self, repo_key: &str, cx: &mut Context<Self>) {
        self.active_dialog = None;
        if self.code_index_task.as_ref().is_some_and(|t| t.repo_path == repo_key) {
            self.notify_error(khaslana::ui_i18n::text(messages::CANNOT_DELETE_DATA_WHILE_INDEXING_OR_CANCELLATION_IS_IN_PROGRESS), cx);
            return;
        }
        self.code_index_queue.remove(repo_key);
        let Some(db_path) = Self::index_db_path(repo_key) else {
            return;
        };
        let dir = db_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| db_path.clone());
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {
                self.code_index_stats_requests.remove(repo_key);
                self.code_index_stats.remove(repo_key);
                self.notify_success(khaslana::ui_i18n::text(messages::INDEX_DATA_DELETED), cx);
            }
            Err(err) => {
                // 目录不存在视为已删除。
                if dir.exists() {
                    self.notify_error(khaslana::ui_i18n::format(messages::FAILED_TO_DELETE_INDEX_DATA_ERR, &[("err", &(err).to_string())]), cx);
                    return;
                }
                self.code_index_stats_requests.remove(repo_key);
                self.code_index_stats.remove(repo_key);
                self.notify_success(khaslana::ui_i18n::text(messages::INDEX_DATA_DELETED), cx);
            }
        }
        cx.notify();
    }

    /// 设置页打开/刷新：同步读偏好缓存，构建多仓库列表（已打开 tabs +
    /// 最近仓库 + 偏好记录三路合并去重），并对全部仓库后台读库刷新统计。
    pub(crate) fn refresh_code_index_stats(&mut self) {
        // 偏好缓存同步读主库（单行小表）。
        let mut pref_keys: Vec<String> = Vec::new();
        if let Ok(prefs) = self.storage.load_code_index_preferences() {
            self.code_index_enabled_cache = prefs
                .repositories
                .iter()
                .filter(|(_, enabled)| **enabled)
                .map(|(repo, _)| repo.clone())
                .collect();
            pref_keys = prefs.repositories.into_keys().collect();
        } else {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::FAILED_TO_READ_CODE_INDEX_SETTINGS, &[]));
        }

        let mut entries: Vec<CodeIndexListEntry> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        // 1) 当前打开的仓库（按 tab 顺序）。
        for tab in &self.tabs {
            if let Some(path) = &tab.repo_path {
                push_code_index_entry(path.to_string_lossy().to_string(), &mut entries, &mut seen);
            }
        }
        // 2) 最近打开的仓库（按最近时间倒序，主库已排序）。
        if let Ok(recents) = self.storage.load_recent_repos() {
            for (path, _) in recents {
                push_code_index_entry(path.to_string_lossy().to_string(), &mut entries, &mut seen);
            }
        }
        // 3) 索引偏好中剩余的仓库（老记录不在最近列表里也可见，可清理）。
        for repo_key in pref_keys {
            if !seen.contains(&repo_key) {
                seen.insert(repo_key.clone());
                entries.push(CodeIndexListEntry {
                    name: code_index_display_name(&repo_key),
                    path: repo_key.clone(),
                    repo_key,
                });
            }
        }

        self.code_index_list_entries = entries;
        // 过滤框重置：列表按最新仓库集合重新浏览。
        self.code_index_filter.set_value(String::new());

        let stats_keys: Vec<String> = self
            .code_index_list_entries
            .iter()
            .map(|entry| entry.repo_key.clone())
            .collect();
        for repo_key in stats_keys {
            self.request_code_index_stats(&repo_key);
        }
    }

    fn request_code_index_stats(&mut self, repo_key: &str) {
        let Some(db_path) = Self::index_db_path(repo_key) else {
            return;
        };
        let tx = self.tx.clone();
        let repo = repo_key.to_string();
        let request_id = next_code_index_request_id();
        self.code_index_stats_requests.insert(repo.clone(), request_id);
        self.tasks.spawn(TaskKind::Short, move || {
            let stats = read_index_stats(&db_path).ok().flatten();
            send_ui_event(
                &tx,
                UiEvent::CodeIndexStatsLoaded {
                    request_id,
                    repo_path: repo,
                    stats,
                },
            );
        });
    }

    // ------------------------------------------------------------------
    // 事件处理（main.rs 的 handle_ui_event 分发到这里）
    // ------------------------------------------------------------------

    pub(crate) fn handle_code_index_progress(
        &mut self,
        task_id: u64,
        repo_path: String,
        message: String,
        done: usize,
        total: usize,
    ) {
        if !code_index_task_ownership(self.code_index_task.as_ref(), &repo_path, task_id).0 {
            return;
        }
        self.code_index_progress_message = message.clone();
        self.code_index_progress_done = done;
        self.code_index_progress_total = total;
        // 进度同时反映到当前活动仓库的状态栏。
        if self.active_repo_key().as_deref() == Some(repo_path.as_str()) {
            self.status = khaslana::ui_i18n::encode(messages::CODE_INDEX_MESSAGE, &[("message", &(message).to_string())]);
        }
    }

    pub(crate) fn handle_code_index_finished(
        &mut self,
        task_id: u64,
        repo_path: String,
        stats: Option<IndexRunStats>,
        cx: &mut Context<Self>,
    ) {
        let Some(user_initiated) = take_code_index_terminal(&mut self.code_index_task, &repo_path, task_id) else { return };
        self.code_index_progress_message.clear();
        self.code_index_progress_done = 0;
        self.code_index_progress_total = 0;
        match stats {
            Some(stats) => {
                self.code_index_stats
                    .insert(repo_path.clone(), to_cached_stats(&stats));
                // 只有用户主动触发（设置页按钮 / 索引开关）才弹完成提示：自动
                // 增量刷新随时可能发生，逐个弹窗只会变成噪音。进度与统计照常
                // 更新，状态栏在活动仓库上给出结果。
                if user_initiated && self.active_repo_key().as_deref() == Some(repo_path.as_str()) {
                    self.notify_success(
                        khaslana::ui_i18n::format(messages::CODE_INDEX_COMPLETE_FILES_FILES_SYMBOLS_SYMBOLS_EDGES_RELATIONS, &[("files", &(stats.files).to_string()), ("symbols", &(stats.symbols).to_string()), ("edges", &(stats.edges).to_string())]),
                        cx,
                    );
                } else if self.active_repo_key().as_deref() == Some(repo_path.as_str()) {
                    self.status = khaslana::ui_i18n::encode(messages::CODE_INDEX_UPDATED_FILES_FILES_SYMBOLS_SYMBOLS_EDGES_RELATIONS, &[("files", &(stats.files).to_string()), ("symbols", &(stats.symbols).to_string()), ("edges", &(stats.edges).to_string())]);
                }
            }
            None => {
                if self.active_repo_key().as_deref() == Some(repo_path.as_str()) {
                    self.status = khaslana::ui_i18n::encode(messages::CODE_INDEX_NO_CONTENT_CHANGES, &[]);
                }
            }
        }
        // 即使内容未变，也需替换任务开始前失效的统计请求；精确字段从库中回填。
        self.request_code_index_stats(&repo_path);
        self.advance_code_index_queue(cx);
        cx.notify();
    }

    pub(crate) fn handle_code_index_failed(
        &mut self,
        task_id: u64,
        repo_path: String,
        error: String,
        cx: &mut Context<Self>,
    ) {
        let Some(user_initiated) = take_code_index_terminal(&mut self.code_index_task, &repo_path, task_id) else { return };
        self.code_index_progress_message.clear();
        self.code_index_progress_done = 0;
        self.code_index_progress_total = 0;
        tracing::warn!(target: "khaslana::code_index", "索引失败 {repo_path}: {error}");
        if self.active_repo_key().as_deref() == Some(repo_path.as_str()) {
            // 与完成提示同一规则：只有用户主动触发才弹错误窗；自动刷新失败
            // 落在状态栏（已写 tracing 日志），不打断当前操作。
            if user_initiated {
                self.notify_error(khaslana::ui_i18n::format(messages::CODE_INDEXING_FAILED_ERROR, &[("error", &(error).to_string())]), cx);
            } else {
                self.status = khaslana::ui_i18n::encode(messages::CODE_INDEXING_FAILED_ERROR, &[("error", &(error).to_string())]);
            }
        }
        self.request_code_index_stats(&repo_path);
        self.advance_code_index_queue(cx);
        cx.notify();
    }

    pub(crate) fn handle_code_index_stats_loaded(
        &mut self,
        request_id: u64,
        repo_path: String,
        stats: Option<khaslana::code_index::IndexStats>,
    ) {
        if !take_code_index_stats_request(&mut self.code_index_stats_requests, &repo_path, request_id) {
            return;
        }
        match stats {
            Some(stats) => {
                self.code_index_stats.insert(repo_path, stats);
            }
            None => {
                self.code_index_stats.remove(&repo_path);
            }
        }
    }
}

// ----------------------------------------------------------------------
// 渲染纯函数与小部件
// ----------------------------------------------------------------------

fn next_code_index_request_id() -> u64 {
    static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
}

fn take_code_index_stats_request(requests: &mut HashMap<String, u64>, repo_path: &str, request_id: u64) -> bool {
    if requests.get(repo_path) != Some(&request_id) { return false; }
    requests.remove(repo_path);
    true
}

/// 索引完成/失败事件的任务归属判定：`(是否在途, 是否用户主动触发)`。
///
/// 仓库键与任务编号都必须匹配；取消后重启同仓库时，迟到事件不能污染新任务。
///
/// `user_initiated` 决定完成时是弹提示还是只落状态栏：自动增量刷新（仓库加载、
/// 工作区操作后）随时可能发生，逐个弹「索引已更新」会变成噪音；只有用户点了
/// 按钮/开关的任务才值得弹窗。
fn code_index_task_ownership(
    task: Option<&CodeIndexTaskState>,
    repo_path: &str,
    task_id: u64,
) -> (bool, bool) {
    task.filter(|t| t.repo_path == repo_path && t.task_id == task_id)
        .map_or((false, false), |t| (true, t.user_initiated))
}

/// 所有后台终态共用身份化释放；请求取消不经过这里，仍占用活跃槽。
fn take_code_index_terminal(task: &mut Option<CodeIndexTaskState>, repo: &str, id: u64) -> Option<bool> {
    let (owned, user_initiated) = code_index_task_ownership(task.as_ref(), repo, id);
    if !owned { return None; }
    *task = None;
    Some(user_initiated)
}

/// 索引 panic 按原任务身份收尾，不能借用全局异常事件清空其他任务状态。
fn code_index_task_event(
    task_id: u64,
    repo_path: &str,
    task: impl FnOnce() -> khaslana::types::Result<RunOutcome>,
) -> Option<UiEvent> {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task))
        .map_err(|payload| khaslana::ui_i18n::format(messages::INDEXING_TASK_EXITED_UNEXPECTEDLY_PAYLOAD, &[("payload", &(crate::tasks::panic_message(payload)).to_string())]))
        .and_then(|result| result.map_err(|error| error.to_string()));
    let repo_path = repo_path.to_string();
    match result {
        Ok(RunOutcome::Completed(stats)) => Some(UiEvent::CodeIndexFinished { task_id, repo_path, stats: Some(stats) }),
        Ok(RunOutcome::Unchanged) => Some(UiEvent::CodeIndexFinished { task_id, repo_path, stats: None }),
        // 只有后台已退出才释放 GUI 活跃槽，不能在请求取消时抢跑下一项。
        Ok(RunOutcome::Cancelled) => Some(UiEvent::CodeIndexCancelled { task_id, repo_path }),
        Err(error) => Some(UiEvent::CodeIndexFailed { task_id, repo_path, error }),
    }
}

/// 状态徽标 pill（圆点 + 文字）。
fn code_index_status_pill(status: CodeIndexEntryStatus) -> gpui::AnyElement {
    let (bg, text) = match status {
        CodeIndexEntryStatus::Running | CodeIndexEntryStatus::Queued(_) | CodeIndexEntryStatus::Cancelling => (ui_theme::PRIMARY_SUBTLE, ui_theme::PRIMARY),
        CodeIndexEntryStatus::Indexed => {
            (ui_theme::FEEDBACK_SUCCESS_BG, ui_theme::FEEDBACK_SUCCESS_TEXT)
        }
        CodeIndexEntryStatus::DisabledWithData | CodeIndexEntryStatus::NotIndexed => {
            (ui_theme::SURFACE_SUNKEN, ui_theme::CONTENT_SECONDARY)
        }
    };
    div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(rgb(bg))
        .text_color(rgb(text))
        .text_size(px(10.5))
        .child(div().size(px(5.0)).rounded_full().bg(rgb(text)))
        .child(status.label())
        .into_any_element()
}

/// 细进度条：按 done/total 比例填充（relative 百分比宽度，无需像素级容器宽度）。
fn code_index_progress_bar(done: usize, total: usize) -> gpui::AnyElement {
    let fraction = if total == 0 {
        0.0
    } else {
        done.min(total) as f32 / total as f32
    };
    div()
        .h(px(4.0))
        .w_full()
        .rounded(px(ui_theme::RADIUS_XS))
        .overflow_hidden()
        .bg(rgb(ui_theme::SURFACE_SUNKEN))
        .child(
            div()
                .w(gpui::relative(fraction))
                .h_full()
                .bg(rgb(ui_theme::PRIMARY)),
        )
        .into_any_element()
}

/// 统计行文案（已索引 / 已停用共用，前缀由调用方拼接）。
fn code_index_stats_line(stats: &khaslana::code_index::IndexStats) -> String {
    khaslana::ui_i18n::format(messages::FILES_FILES_SYMBOLS_SYMBOLS_EDGES_RELATIONS_CALLS_CALLS_F64_MB, &[("files", &(stats.files).to_string()), ("symbols", &(stats.symbols).to_string()), ("edges", &(stats.edges).to_string()), ("calls", &(stats.calls).to_string()), ("f64", &format!("{:.1}", stats.db_bytes as f64 / (1024.0 * 1024.0))), ("indexed_at", &(format_indexed_at(stats.indexed_at)).to_string()), ("branch", &(if stats.branch.is_empty() {
            "-"
        } else {
            &stats.branch
        }).to_string())])
}

fn format_indexed_at(millis: u64) -> String {
    use chrono::TimeZone;
    if millis == 0 {
        return "-".to_string();
    }
    chrono::Local
        .timestamp_millis_opt(millis as i64)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "-".to_string())
}

impl RepositoryView {
    /// 「删除索引数据」确认弹窗（按仓库键寻址，文案指明目标仓库）。
    pub(crate) fn render_code_index_delete_confirm(
        &self,
        repo_key: &str,
        display_name: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let repo = repo_key.to_string();
        dialog_panel(khaslana::ui_i18n::text(messages::DELETE_INDEX_DATA))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(khaslana::ui_i18n::format(messages::DELETE_THE_CODE_INDEX_DATA_FOR_DISPLAY_NAME, &[("display_name", &(display_name).to_string())])),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::FEEDBACK_ERROR_TEXT))
                    .child(khaslana::ui_i18n::text(messages::A_FULL_INDEX_MUST_BE_REBUILT_TO_RESTORE_SEARCH_THE)),
            )
            .child(
                dialog_actions()
                    .child(self.button(khaslana::ui_i18n::text(messages::CANCEL), true, |this, _, _| this.close_dialog(), cx))
                    .child(self.danger_button(
                        khaslana::ui_i18n::text(messages::CONFIRM_DELETION),
                        true,
                        move |this, _, cx| {
                            this.confirm_delete_code_index_now(&repo, cx);
                        },
                        cx,
                    )),
            )
    }
}

/// IndexRunStats -> 统计缓存条目（db_bytes 由 read_index_stats 单独补齐）。
fn to_cached_stats(stats: &IndexRunStats) -> khaslana::code_index::IndexStats {
    khaslana::code_index::IndexStats {
        files: stats.files,
        symbols: stats.symbols,
        edges: stats.edges,
        calls: stats.calls,
        duration_ms: stats.duration_ms,
        ..Default::default()
    }
}

#[cfg(test)]
#[path = "tests/code_index_view.rs"]
mod tests;
