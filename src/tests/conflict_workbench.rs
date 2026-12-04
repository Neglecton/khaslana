use khaslana::{ConflictDraftStatus, ConflictFileKind, ConflictFileView};

use super::{conflict_allows_index_actions, conflict_rail_visible};

fn sample_view(kind: ConflictFileKind) -> ConflictFileView {
    ConflictFileView {
        path: "src/main/resources/config.properties".into(),
        kind,
        encoding: (kind == ConflictFileKind::Text).then(|| "UTF-8".into()),
        draft: String::new(),
        ours_text: String::new(),
        theirs_text: String::new(),
        blocks: Vec::new(),
        draft_status: ConflictDraftStatus::Clean,
        fallback_reason: None,
    }
}

#[test]
fn narrow_window_releases_code_width_without_changing_preferences() {
    assert!(!conflict_rail_visible(860.0));
    assert!(!conflict_rail_visible(1099.0));
    assert!(conflict_rail_visible(1100.0));
    assert!(conflict_rail_visible(1600.0));
}

#[test]
fn index_actions_stay_enabled_when_view_missing_or_fallback_and_disable_for_worktree_only() {
    let path = Some("src/main/resources/config.properties");
    // 即使可视化编辑器加载失败（view 为 None / 落入 load_errors），仍必须允许用 IDEA 和整文件操作解决。
    assert!(conflict_allows_index_actions(false, path, None));
    assert!(conflict_allows_index_actions(
        false,
        path,
        Some(&sample_view(ConflictFileKind::Text))
    ));
    assert!(conflict_allows_index_actions(
        false,
        path,
        Some(&sample_view(ConflictFileKind::Binary))
    ));
    assert!(conflict_allows_index_actions(
        false,
        path,
        Some(&sample_view(ConflictFileKind::Unsupported))
    ));
    // 仅工作区冲突（贮藏恢复，无 Git 索引三方阶段）禁用 IDEA 与索引操作。
    assert!(!conflict_allows_index_actions(
        false,
        path,
        Some(&sample_view(ConflictFileKind::WorktreeOnly))
    ));
    // 忙碌或未选中文件时禁用。
    assert!(!conflict_allows_index_actions(true, path, None));
    assert!(!conflict_allows_index_actions(false, None, None));
}
