//! 生成任务持有入队时的仓库基准，取消与异常都按 job_id 收尾。
use super::*;

enum WikiJob {
    Outline,
    Pages(Vec<(String, bool)>),
    Symbol(Box<SymbolLensModel>),
}

impl RepositoryView {
    pub(super) fn wiki_start_outline_and_overview(&mut self) {
        self.start_wiki_job(WikiJob::Outline);
    }

    pub(super) fn wiki_start_single_page(&mut self, slug: String, incremental: bool) {
        self.start_wiki_job(WikiJob::Pages(vec![(slug, incremental)]));
    }

    /// 确认批量生成弹窗后串行生成所有待生成页或过期页。
    pub(crate) fn wiki_start_batch_queue(&mut self, stale_only: bool) {
        let targets: Vec<(String, bool)> = self
            .wiki
            .pages
            .iter()
            .filter_map(|p| {
                if stale_only {
                    let st = self.wiki.staleness.get(&p.slug)?;
                    if !st.is_actionable_stale() {
                        return None;
                    }
                    // 基准不可达必须走完全重写，其余过期页默认走增量修补。
                    let incremental = !matches!(st, PageStaleness::BaseUnavailable { .. });
                    Some((p.slug.clone(), incremental))
                } else if matches!(p.status, WikiPageStatus::Pending | WikiPageStatus::Failed) {
                    Some((p.slug.clone(), false))
                } else {
                    None
                }
            })
            .collect();
        if !targets.is_empty() {
            self.start_wiki_job(WikiJob::Pages(targets));
        }
    }

    /// 请求触发单符号 AI 深度解读：若本仓库尚未完成首次外发授权，先弹出一次性轻确认弹窗。
    pub(crate) fn wiki_request_symbol_ai_dive(&mut self, lens: SymbolLensModel) {
        let authorized = self.wiki.state.as_ref().is_some_and(|s| s.ai_authorized);
        if !authorized {
            self.active_dialog = Some(DialogState::ConfirmWikiSymbolAiDive {
                symbol_name: lens.name,
            });
            return;
        }
        self.wiki_start_symbol_ai_dive(lens);
    }

    pub(super) fn wiki_start_symbol_ai_dive(&mut self, lens: SymbolLensModel) {
        self.start_wiki_job(WikiJob::Symbol(Box::new(lens)));
    }

    fn start_wiki_job(&mut self, job: WikiJob) {
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        let Some(revision) = self.wiki.revision.clone() else {
            return;
        };
        let replan = matches!(job, WikiJob::Outline);
        let language = if replan {
            None
        } else {
            self.locked_wiki_language()
        };
        let Some((repo_path, repo_key, data_dir, client, model, languages)) =
            self.prepare_wiki_ai_context(language, replan)
        else {
            return;
        };
        let (target, total) = match &job {
            WikiJob::Outline => ("overview", 1),
            WikiJob::Pages(pages) => (pages[0].0.as_str(), pages.len()),
            WikiJob::Symbol(lens) => (lens.qualified_name.as_str(), 1),
        };
        let service = self.service_for_tab(tab_id);
        let (job_id, cancel_flag, started) = self.register_wiki_job(
            &repo_key,
            target,
            total,
            khaslana::ui_i18n::encode(messages::LOADING_INDEX_AND_CLUSTER, &[]),
        );
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Wiki, move || {
            started.store(true, Ordering::Release);
            let outcome = catch_unwind(AssertUnwindSafe(|| -> khaslana::Result<Option<String>> {
                if cancel_flag.load(Ordering::Acquire) {
                    return Ok(None);
                }
                let _lock = khaslana::wiki::store::acquire_wiki_write_lock(&data_dir, &repo_path)?;
                let store = WikiStore::open_if_exists(&data_dir, &repo_path)?;
                revision.verify(&repo_path, store.as_ref())?;
                if !replan
                    && let Some(store) = &store
                    && let Some(state) = store.load_state()?
                    && !state.branch_name.is_empty()
                    && state.branch_name != revision.head.branch
                {
                    return Err(workspace_changed());
                }
                drop(store);
                match job {
                    WikiJob::Outline => run_outline_and_overview_job(
                        &repo_path,
                        &repo_key,
                        &data_dir,
                        job_id,
                        &revision.head,
                        &service,
                        &client,
                        &model,
                        languages,
                        &cancel_flag,
                        &tx,
                    )
                    .map(|_| None),
                    WikiJob::Pages(targets) => run_batch_pages_job(
                        &repo_path,
                        &repo_key,
                        &data_dir,
                        job_id,
                        &revision.head,
                        targets,
                        &service,
                        &client,
                        &model,
                        languages,
                        &cancel_flag,
                        &tx,
                    ),
                    WikiJob::Symbol(lens) => run_symbol_note_job(
                        &repo_path,
                        &repo_key,
                        &data_dir,
                        job_id,
                        &revision.head,
                        *lens,
                        &service,
                        &client,
                        &model,
                        languages,
                        &cancel_flag,
                        &tx,
                    )
                    .map(|_| None),
                }
            }));
            let (summary, error) = match outcome {
                Ok(Ok(summary)) if !cancel_flag.load(Ordering::Acquire) => (summary, None),
                Ok(Ok(_)) => (None, None),
                Ok(Err(err))
                    if err.is_message(khaslana::types::domain_ui_resources::WIKI_CANCELLED.key) =>
                {
                    (None, None)
                }
                Ok(Err(err)) => (None, Some(wiki_error_text(err))),
                Err(payload) => (None, Some(crate::tasks::panic_message(payload))),
            };
            send_ui_event(
                &tx,
                UiEvent::WikiJobCompleted {
                    repo_key,
                    job_id,
                    summary,
                    error,
                    cleared: None,
                },
            );
        });
    }

    /// 维护动作与生成共享仓库互斥，避免旧页签关闭后新页签重复写入。
    pub(super) fn start_wiki_maintenance(&mut self, clear: bool) {
        let Some(repo_key) = self.active_wiki_repo_key() else {
            return;
        };
        let Some(repo_path) = self.repo_path.clone() else {
            return;
        };
        let Some(data_dir) = khaslana::storage::active_data_dir() else {
            return;
        };
        let Some(revision) = self.wiki.revision.clone() else {
            return;
        };
        if self.active_wiki_job().is_some() || self.wiki.loading {
            return;
        }
        let phase = if clear {
            messages::CLEAR_WIKI
        } else {
            messages::SYNC_TO_CURRENT_BRANCH
        };
        let (job_id, _, _) =
            self.register_wiki_job(&repo_key, "", 1, khaslana::ui_i18n::encode(phase, &[]));
        if let Some(job) = self.active_wiki_jobs.get_mut(&repo_key) {
            job.maintenance = true;
        }
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Short, move || {
            let result = wiki_task_result(|| {
                if clear {
                    let head = WikiHead::read(&repo_path).ok();
                    clear_repo_wiki_data(
                        &data_dir,
                        &repo_path,
                        head.as_ref().map(|h| h.oid.as_str()),
                    )
                    .map(Some)
                } else {
                    khaslana::wiki::workspace::sync_branch(&data_dir, &repo_path, &revision)?;
                    Ok(None)
                }
            });
            let (cleared, error) = match result {
                Ok(pruned) => (pruned, None),
                Err(err) => (None, Some(err)),
            };
            send_ui_event(
                &tx,
                UiEvent::WikiJobCompleted {
                    repo_key,
                    job_id,
                    summary: None,
                    error,
                    cleared,
                },
            );
        });
    }

    pub(crate) fn wiki_cancel_active_job(&mut self) {
        let Some(key) = self.active_wiki_repo_key() else {
            return;
        };
        let mut remove_immediately = false;
        if let Some(job) = self.active_wiki_jobs.get_mut(&key) {
            if job.maintenance {
                return;
            }
            job.cancel_flag.store(true, Ordering::Release);
            if !job.started.load(Ordering::Acquire) {
                remove_immediately = true;
            } else {
                job.phase_message = khaslana::ui_i18n::encode(messages::CANCELLING_JOB, &[]);
            }
        }
        if remove_immediately {
            self.active_wiki_jobs.remove(&key);
            for tab in self.tabs.iter_mut() {
                if tab
                    .repo_path
                    .as_ref()
                    .is_some_and(|p| khaslana::wiki::normalize_repo_path_key(p) == key)
                {
                    tab.wiki.recover_stuck_generating_in_memory();
                }
            }
        }
    }

    fn locked_wiki_language(&self) -> Option<Language> {
        self.wiki
            .state
            .as_ref()
            .map(|st| match st.language.as_str() {
                "en" => Language::En,
                _ => Language::ZhCn,
            })
    }

    fn prepare_wiki_ai_context(
        &mut self,
        locked_output: Option<Language>,
        allow_on_branch_mismatch: bool,
    ) -> Option<(PathBuf, String, PathBuf, ChatClient, String, TaskLanguages)> {
        if self.wiki.loading || !self.wiki.loaded {
            return None;
        }
        if self.wiki.paused_for_git_op {
            self.wiki.error = Some(khaslana::ui_i18n::encode(
                messages::GIT_OP_PAUSED_BANNER,
                &[],
            ));
            return None;
        }
        if !allow_on_branch_mismatch && self.wiki.branch_mismatch.is_some() {
            self.wiki.error = Some(khaslana::ui_i18n::encode(
                messages::BRANCH_MISMATCH_GUARD_ERROR,
                &[],
            ));
            return None;
        }
        if !self.ai_settings.is_usable() {
            self.wiki.error = Some(khaslana::ui_i18n::encode(
                khaslana::types::domain_ui_resources::WIKI_AI_NOT_CONFIGURED,
                &[],
            ));
            return None;
        }
        let repo_path = self.repo_path.clone()?;
        let repo_key = khaslana::wiki::normalize_repo_path_key(&repo_path);
        if self.active_wiki_jobs.contains_key(&repo_key) {
            return None;
        }
        let data_dir = khaslana::storage::active_data_dir()?;
        let settings = self.ai_settings.clone();
        let model = settings.model.clone();
        let proxy_url = self
            .proxy_settings
            .proxy_url_for_target(&settings.normalized_base_url());
        let client = ChatClient::new(settings, proxy_url);
        let output = locked_output.unwrap_or(self.ui_language);
        let languages = TaskLanguages {
            system: self.language_preferences.prompt.resolve(self.ui_language),
            output,
        };
        self.wiki.error = None;
        Some((repo_path, repo_key, data_dir, client, model, languages))
    }

    fn register_wiki_job(
        &mut self,
        repo_key: &str,
        target: &str,
        total: usize,
        phase_message: String,
    ) -> (u64, Arc<AtomicBool>, Arc<AtomicBool>) {
        self.wiki_job_seq = self.wiki_job_seq.wrapping_add(1);
        let job_id = self.wiki_job_seq;
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let effective_phase = if self.active_wiki_jobs.is_empty() {
            phase_message
        } else {
            khaslana::ui_i18n::encode(messages::QUEUED_FOR_WIKI_POOL, &[])
        };
        self.active_wiki_jobs.insert(
            repo_key.to_string(),
            ActiveWikiJob {
                maintenance: false,
                job_id,
                current_target: target.to_string(),
                done: 0,
                total,
                phase_message: effective_phase,
                streaming_preview: String::new(),
                cancel_flag: Arc::clone(&cancel_flag),
                started: Arc::clone(&started),
            },
        );
        (job_id, cancel_flag, started)
    }
}

#[allow(clippy::too_many_arguments)]
fn run_outline_and_overview_job(
    repo_path: &Path,
    repo_key: &str,
    data_dir: &Path,
    job_id: u64,
    head: &WikiHead,
    service: &khaslana::GitService,
    client: &ChatClient,
    model: &str,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
    tx: &async_channel::Sender<UiEvent>,
) -> khaslana::Result<()> {
    let branch_name = head.branch.clone();
    let commit_oid = head.oid.clone();

    let tx_snap = tx.clone();
    let rk_snap = repo_key.to_string();
    let snapshot = WikiSnapshot::prepare(
        data_dir,
        repo_path,
        &commit_oid,
        cancelled,
        |_| {
            send_ui_event(
                tx,
                UiEvent::WikiJobProgress {
                    repo_key: repo_key.to_string(),
                    job_id,
                    current_target: "overview".into(),
                    done: 0,
                    total: 1,
                    phase_message: khaslana::ui_i18n::encode(messages::QUEUED_FOR_INDEX, &[]),
                    delta_content: None,
                    reset_preview: false,
                },
            );
        },
        move |progress: IndexProgress| {
            send_ui_event(
                &tx_snap,
                UiEvent::WikiJobProgress {
                    repo_key: rk_snap.clone(),
                    job_id,
                    current_target: "overview".into(),
                    done: progress.done,
                    total: progress.total.max(1),
                    phase_message: progress.message,
                    delta_content: None,
                    reset_preview: false,
                },
            );
        },
    )?;

    head.verify(repo_path)?;
    let snapshot_db = snapshot.as_ref().map(|s| s.db_path.clone());
    let cluster_graph = build_cluster_graph(repo_path, &commit_oid, snapshot_db.as_deref())?;
    head.verify(repo_path)?;
    let Some((_proj_summary, mut pages)) = plan_wiki_outline(
        repo_path,
        &commit_oid,
        snapshot_db.as_deref(),
        &cluster_graph,
        client,
        languages,
        cancelled,
    )?
    else {
        return Ok(());
    };

    if let Some(overview) = pages.first_mut() {
        overview.status = WikiPageStatus::Generating;
    }

    let now = now_unix_millis();
    let mut state = WikiStateRecord {
        repo_path: repo_path.to_string_lossy().into_owned(),
        branch_name,
        outline_commit_oid: commit_oid.clone(),
        language: languages.output.kit_locale().to_string(),
        ai_authorized: true,
        model: model.to_string(),
        glossary_summary: String::new(),
        cluster_json: serde_json::to_string(&cluster_graph).unwrap_or_else(|_| "{}".into()),
        outline_json: serde_json::to_string(&pages).unwrap_or_else(|_| "[]".into()),
        updated_at_millis: now,
    };

    let initial_deps: Vec<WikiPageDep> = pages
        .iter()
        .flat_map(|p| {
            p.owned_files.iter().map(|f| WikiPageDep {
                page_slug: p.slug.clone(),
                dep_kind: WikiDepKind::OwnedFile,
                dep_key: f.clone(),
                file_path: f.clone(),
                start_line: 0,
                end_line: 0,
                blob_oid: String::new(),
            })
        })
        .collect();

    let mut store = WikiStore::open(data_dir, repo_path)?;
    if cancelled.load(Ordering::Acquire) {
        return Ok(());
    }
    head.verify(repo_path)?;
    store.replace_outline_pages(&state, &pages, &initial_deps)?;
    send_ui_event(
        tx,
        UiEvent::WikiOutlinePlanned {
            repo_key: repo_key.to_string(),
            job_id,
            state: Box::new(state.clone()),
            cluster_graph: Box::new(cluster_graph.clone()),
            pages: pages.clone(),
        },
    );

    // 紧接着自动生成「项目总览」页与术语表。
    if let Some(overview) = pages.first().cloned() {
        let tx_ev = tx.clone();
        let rk = repo_key.to_string();
        let result = generate_wiki_page(
            repo_path,
            &commit_oid,
            snapshot_db.as_deref(),
            Some(data_dir),
            &overview,
            &[],
            &pages,
            &cluster_graph,
            "",
            None,
            service,
            client,
            model,
            languages,
            cancelled,
            |ev| emit_agent_progress(&tx_ev, &rk, job_id, &overview.slug, 0, 1, ev),
        );
        match if cancelled.load(Ordering::Acquire) {
            Ok(None)
        } else {
            result
        } {
            Ok(Some(outcome)) => {
                store.save_page_result(&outcome.page, &outcome.deps)?;
                if let Some(glossary) = outcome.glossary_summary {
                    state.glossary_summary = glossary;
                    state.updated_at_millis = now_unix_millis();
                    store.save_state(&state)?;
                }
                send_ui_event(
                    tx,
                    UiEvent::WikiPageFinished {
                        repo_key: repo_key.to_string(),
                        job_id,
                        page: Box::new(outcome.page),
                        glossary: (!state.glossary_summary.is_empty())
                            .then(|| state.glossary_summary.clone()),
                    },
                );
            }
            Ok(None) => {
                store.update_page_status(&overview.slug, WikiPageStatus::Pending, "")?;
                let mut reverted = overview;
                reverted.status = WikiPageStatus::Pending;
                send_ui_event(
                    tx,
                    UiEvent::WikiPageFinished {
                        repo_key: repo_key.to_string(),
                        job_id,
                        page: Box::new(reverted),
                        glossary: None,
                    },
                );
            }
            Err(err) => {
                let msg = wiki_error_text(err);
                store.update_page_status(&overview.slug, WikiPageStatus::Failed, &msg)?;
                let mut failed = overview;
                failed.status = WikiPageStatus::Failed;
                failed.error_message = msg;
                send_ui_event(
                    tx,
                    UiEvent::WikiPageFinished {
                        repo_key: repo_key.to_string(),
                        job_id,
                        page: Box::new(failed),
                        glossary: None,
                    },
                );
            }
        }
    }

    // 落盘完成后按保护集触发快照目录 LRU GC。
    let mut protected = store.protected_snapshot_commits()?;
    protected.insert(commit_oid);
    let _ = prune_commit_snapshots(
        data_dir,
        repo_path,
        &protected,
        DEFAULT_MAX_COMMIT_SNAPSHOTS,
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_batch_pages_job(
    repo_path: &Path,
    repo_key: &str,
    data_dir: &Path,
    job_id: u64,
    head: &WikiHead,
    targets: Vec<(String, bool)>,
    service: &khaslana::GitService,
    client: &ChatClient,
    model: &str,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
    tx: &async_channel::Sender<UiEvent>,
) -> khaslana::Result<Option<String>> {
    let commit_oid = head.oid.clone();
    let tx_snap = tx.clone();
    let rk_snap = repo_key.to_string();
    let first_target = targets.first().map(|(s, _)| s.clone()).unwrap_or_default();
    let snapshot = WikiSnapshot::prepare(
        data_dir,
        repo_path,
        &commit_oid,
        cancelled,
        |_| {},
        move |progress: IndexProgress| {
            send_ui_event(
                &tx_snap,
                UiEvent::WikiJobProgress {
                    repo_key: rk_snap.clone(),
                    job_id,
                    current_target: first_target.clone(),
                    done: progress.done,
                    total: progress.total.max(1),
                    phase_message: progress.message,
                    delta_content: None,
                    reset_preview: false,
                },
            );
        },
    )?;

    head.verify(repo_path)?;
    let snapshot_db = snapshot.as_ref().map(|s| s.db_path.clone());
    let mut store = WikiStore::open(data_dir, repo_path)?;
    let mut state = store
        .load_state()?
        .filter(|s| s.ai_authorized)
        .ok_or_else(workspace_changed)?;
    let cluster_graph = serde_json::from_str::<RepoClusterGraph>(&state.cluster_json)
        .ok()
        .filter(|g| !g.clusters.is_empty())
        .unwrap_or_else(|| {
            build_cluster_graph(repo_path, &commit_oid, snapshot_db.as_deref()).unwrap_or_default()
        });
    let mut pages = store.load_pages()?;
    // 预加载全部页面依赖倒排表（CitedFile / CitedSymbol），供增量修补汇总跨模块引用与 1 跳间接变更 Diff。
    let mut deps_by_page = store.load_all_deps()?;

    let total = targets.len();
    let mut done_count = 0usize;
    let mut failed_count = 0usize;
    let mut consecutive_failures = 0usize;

    for (idx, (slug, incremental)) in targets.into_iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        head.verify(repo_path)?;
        let Some(page_pos) = pages.iter().position(|p| p.slug == slug) else {
            continue;
        };
        let page = pages[page_pos].clone();
        let prev_status = page.status;
        store.update_page_status(&slug, WikiPageStatus::Generating, "")?;

        send_ui_event(
            tx,
            UiEvent::WikiJobProgress {
                repo_key: repo_key.to_string(),
                job_id,
                current_target: slug.clone(),
                done: idx,
                total,
                phase_message: khaslana::ui_i18n::encode(
                    messages::QUEUE_PROGRESS_TEXT,
                    &[
                        ("current", &(idx + 1).to_string()),
                        ("total", &total.to_string()),
                        ("title", &page.title),
                    ],
                ),
                delta_content: None,
                reset_preview: true,
            },
        );

        let inc_base = incremental
            .then(|| page.base_commit_oid.as_str())
            .filter(|s| !s.is_empty());
        let page_deps = deps_by_page.get(&slug).map(Vec::as_slice).unwrap_or(&[]);
        let tx_ev = tx.clone();
        let rk = repo_key.to_string();
        let generate = || {
            generate_wiki_page(
                repo_path,
                &commit_oid,
                snapshot_db.as_deref(),
                Some(data_dir),
                &page,
                page_deps,
                &pages,
                &cluster_graph,
                &state.glossary_summary,
                inc_base,
                service,
                client,
                model,
                languages,
                cancelled,
                |ev| emit_agent_progress(&tx_ev, &rk, job_id, &slug, idx, total, ev),
            )
        };

        let mut attempt_result = generate();
        // 遇到 429 限流时自动退避重试一次。
        if let Err(ref err) = attempt_result
            && is_rate_limit_error(err)
            && !cancelled.load(Ordering::Relaxed)
        {
            for _ in 0..30 {
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if !cancelled.load(Ordering::Acquire) {
                attempt_result = head.verify(repo_path).and_then(|_| generate());
            }
        }

        match if cancelled.load(Ordering::Acquire) {
            Ok(None)
        } else {
            attempt_result
        } {
            Ok(Some(outcome)) => {
                store.save_page_result(&outcome.page, &outcome.deps)?;
                deps_by_page.insert(outcome.page.slug.clone(), outcome.deps);
                if let Some(glossary) = outcome.glossary_summary {
                    state.glossary_summary = glossary;
                    state.updated_at_millis = now_unix_millis();
                    store.save_state(&state)?;
                }
                pages[page_pos] = outcome.page.clone();
                done_count += 1;
                consecutive_failures = 0;
                send_ui_event(
                    tx,
                    UiEvent::WikiPageFinished {
                        repo_key: repo_key.to_string(),
                        job_id,
                        page: Box::new(outcome.page),
                        glossary: (!state.glossary_summary.is_empty())
                            .then(|| state.glossary_summary.clone()),
                    },
                );
            }
            Ok(None) => {
                // 取消时回退当前页至原状态并同步通知 UI，保留已有已完成页面。
                let restore = if !page.markdown.trim().is_empty() {
                    WikiPageStatus::Ready
                } else {
                    prev_status
                };
                store.update_page_status(&slug, restore, "")?;
                let mut reverted = page;
                reverted.status = restore;
                send_ui_event(
                    tx,
                    UiEvent::WikiPageFinished {
                        repo_key: repo_key.to_string(),
                        job_id,
                        page: Box::new(reverted),
                        glossary: None,
                    },
                );
                break;
            }
            Err(err) => {
                let msg = wiki_error_text(err);
                let mut updated = page;
                updated.status = if !updated.markdown.trim().is_empty() {
                    WikiPageStatus::Ready
                } else {
                    WikiPageStatus::Failed
                };
                updated.error_message = msg.clone();
                store.update_page_status(&slug, updated.status, &msg)?;
                failed_count += 1;
                consecutive_failures += 1;
                send_ui_event(
                    tx,
                    UiEvent::WikiPageFinished {
                        repo_key: repo_key.to_string(),
                        job_id,
                        page: Box::new(updated),
                        glossary: None,
                    },
                );
                if consecutive_failures >= WIKI_QUEUE_MAX_CONSECUTIVE_FAILURES {
                    return Ok(Some(khaslana::ui_i18n::encode(
                        messages::BATCH_PAUSED_FAILURES,
                        &[("count", &consecutive_failures.to_string())],
                    )));
                }
            }
        }
    }

    let mut protected = store.protected_snapshot_commits()?;
    protected.insert(commit_oid);
    let _ = prune_commit_snapshots(
        data_dir,
        repo_path,
        &protected,
        DEFAULT_MAX_COMMIT_SNAPSHOTS,
    );

    if total > 1 {
        Ok(Some(khaslana::ui_i18n::encode(
            messages::BATCH_FINISHED_SUMMARY,
            &[
                ("done", &done_count.to_string()),
                ("failed", &failed_count.to_string()),
            ],
        )))
    } else {
        Ok(None)
    }
}

#[allow(clippy::too_many_arguments)]
fn run_symbol_note_job(
    repo_path: &Path,
    repo_key: &str,
    data_dir: &Path,
    job_id: u64,
    head: &WikiHead,
    lens: SymbolLensModel,
    service: &khaslana::GitService,
    client: &ChatClient,
    model: &str,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
    tx: &async_channel::Sender<UiEvent>,
) -> khaslana::Result<()> {
    if lens.commit_oid != head.oid {
        return Err(workspace_changed());
    }
    let target_oid = head.oid.clone();
    let snapshot =
        WikiSnapshot::prepare(data_dir, repo_path, &target_oid, cancelled, |_| {}, |_| {})?;
    let snapshot_db = snapshot.as_ref().map(|s| s.db_path.as_path());
    head.verify(repo_path)?;
    if cancelled.load(Ordering::Acquire) {
        return Ok(());
    }
    let store = WikiStore::open(data_dir, repo_path)?;
    let state = authorize_symbol_wiki(&store, repo_path, head, languages.output, model)?;
    let effective_lens = lens;
    let tx_ev = tx.clone();
    let rk = repo_key.to_string();
    let qn = effective_lens.qualified_name.clone();
    if let Some(note) = generate_symbol_note(
        repo_path,
        &target_oid,
        snapshot_db,
        Some(data_dir),
        &effective_lens,
        &state.glossary_summary,
        service,
        client,
        model,
        languages,
        cancelled,
        |ev| emit_agent_progress(&tx_ev, &rk, job_id, &qn, 0, 1, ev),
    )? && !cancelled.load(Ordering::Acquire)
    {
        store.save_symbol_note(&note)?;
        send_ui_event(
            tx,
            UiEvent::WikiSymbolNoteFinished {
                repo_key: repo_key.to_string(),
                job_id,
                note: Box::new(note),
            },
        );
    }
    Ok(())
}

fn emit_agent_progress(
    tx: &async_channel::Sender<UiEvent>,
    repo_key: &str,
    job_id: u64,
    target: &str,
    done: usize,
    total: usize,
    event: WikiAgentEvent,
) {
    match event {
        // 新一轮请求开始或流中断自动重试时置 `reset_preview = true`，清空上一轮过渡/半截残文。
        WikiAgentEvent::Progress(msg) => send_ui_event(
            tx,
            UiEvent::WikiJobProgress {
                repo_key: repo_key.to_string(),
                job_id,
                current_target: target.to_string(),
                done,
                total,
                phase_message: msg,
                delta_content: None,
                reset_preview: true,
            },
        ),
        WikiAgentEvent::ToolActivity(summary) => send_ui_event(
            tx,
            UiEvent::WikiJobProgress {
                repo_key: repo_key.to_string(),
                job_id,
                current_target: target.to_string(),
                done,
                total,
                phase_message: summary,
                delta_content: None,
                reset_preview: true,
            },
        ),
        WikiAgentEvent::Delta {
            content: Some(delta),
            ..
        } => send_ui_event(
            tx,
            UiEvent::WikiJobProgress {
                repo_key: repo_key.to_string(),
                job_id,
                current_target: target.to_string(),
                done,
                total,
                phase_message: String::new(),
                delta_content: Some(delta),
                reset_preview: false,
            },
        ),
        WikiAgentEvent::Delta { content: None, .. } => {}
    }
}
