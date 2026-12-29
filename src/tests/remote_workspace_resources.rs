use super::*;

#[test]
fn remote_workspace_messages_are_bilingual() {
    khaslana::ui_i18n::validate(&[
        CONNECT_DEVICE,
        RECONNECT,
        OFFLINE,
        UNSUPPORTED,
        REMOTE,
        LOCATION,
        STATUS,
        CONFLICT_HELP,
        CONNECTING,
        FF_ONLY,
        ROUTE_CHANGED,
        REMOVED,
        UNKNOWN_DEVICE,
        BUSY,
        PASSWORD_REQUIRED,
        INVALID,
        FAILED,
        DIFF_OPTIONS,
        READING,
        WRITING,
        UNCERTAIN,
        CHECK_RESULT,
        RELOAD_FAILED,
        PUSH_FAILED,
        DIRTY,
        BRANCH_CHANGED,
        WORKTREE_CHANGED,
    ])
    .unwrap();
}
