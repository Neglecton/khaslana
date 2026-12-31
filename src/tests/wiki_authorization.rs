use super::*;

fn provider(url: &str) -> AiProviderSettings {
    AiProviderSettings { base_url: url.into(), model: "fixture".into(), enabled: true, ..Default::default() }
}

#[gpui::test]
fn wiki_jobs_use_the_selected_scope_and_reject_sensitive_files(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, _| {
            view.ai_settings = provider("https://example.invalid/v1");
            let saved = PlanConfig { restrict: true, roots: vec!["frontend".into()], ..Default::default() };
            view.wiki.plan_config = saved.clone();
            let draft = PlanConfig { roots: vec!["backend".into()], ..saved.clone() };
            assert_eq!(view.wiki_job_roots(&WikiJob::Plan(draft)).unwrap(), ["backend"]);
            assert_eq!(view.wiki_job_roots(&WikiJob::File("frontend/main.rs".into())).unwrap(), ["frontend"]);
            for path in ["frontend/.env", "frontend-legacy/main.rs", "backend/main.rs"] {
                assert!(view.wiki_job_roots(&WikiJob::File(path.into())).is_none());
            }
            view.wiki.plan_config.roots.clear();
            assert!(view.wiki_job_roots(&WikiJob::File("frontend/main.rs".into())).is_none());
            view.wiki.plan_config.restrict = false;
            assert!(view.wiki_job_roots(&WikiJob::File(".env".into())).is_none());
            assert!(view.wiki_job_roots(&WikiJob::File("backend/main.rs".into())).unwrap().is_empty());
        });
    });
}

#[test]
fn generation_messages_have_matching_parameters_in_both_languages() {
    khaslana::ui_i18n::validate(&[INVALID, EXPIRED, UNSAFE_SCOPE, SAVED, review::EXPIRED, review::ASSESSING]).unwrap();
}

#[test]
fn malformed_or_credential_bearing_service_targets_are_rejected() {
    for url in ["file:///example", "https://user:example@example.invalid/v1", "https://example.invalid/v1?signature=example", "https://example.invalid/#test"] {
        assert!(service_url(&provider(url)).is_none());
    }
    assert_eq!(service_url(&provider("https://example.invalid:443/v1/")), service_url(&provider("https://example.invalid/v1")));
}

#[test]
fn a_scoped_task_cannot_rewrite_an_unrelated_or_unscoped_document() {
    let roots = vec!["frontend".into()];
    let mut spec = khaslana::wiki::catalog::PageSpec::default();
    assert!(check_page_scope(&roots, None).is_err());
    assert!(check_page_scope(&roots, Some(&spec)).is_err());
    spec.roots = vec!["frontend/src".into()];
    assert!(check_page_scope(&roots, Some(&spec)).is_ok());
    spec.roots.push("frontend-legacy".into());
    assert!(check_page_scope(&roots, Some(&spec)).is_err());
}

#[test]
fn saving_the_provider_leaves_legacy_wiki_metadata_untouched() {
    let storage = khaslana::AppStorage::open_in_memory().unwrap();
    let legacy = "wiki.access.v1.legacy";
    storage.set_meta_value(legacy, "old-value").unwrap();
    storage.save_ai_provider_settings(&provider("https://first.invalid/api")).unwrap();
    storage.save_ai_provider_settings(&provider("https://second.invalid/api")).unwrap();
    assert_eq!(storage.get_meta_value(legacy).unwrap().as_deref(), Some("old-value"));
}

#[gpui::test]
fn changing_the_service_cancels_queued_wiki_jobs_and_discards_old_previews(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, _| {
            view.ensure_tab_for_path("D:/repos/wiki".into());
            view.ai_settings = provider("https://first.invalid/api");
            view.wiki.plan_preview = Some(PlanPreview::default());
            let key = view.active_wiki_repo_key().unwrap();
            let (_, cancel, _) = view.register_wiki_job(&key, WikiJobKind::Plan, "", 1);
            let mut settings = view.ai_settings.clone();
            settings.max_tokens = 512;
            view.invalidate_wiki_service_if_changed(&settings);
            assert!(!cancel.load(Ordering::Acquire) && view.wiki.plan_preview.is_some());
            settings.base_url = "https://second.invalid/api".into();
            view.invalidate_wiki_service_if_changed(&settings);
            assert!(cancel.load(Ordering::Acquire) && view.wiki.plan_preview.is_none());
        });
    });
}
