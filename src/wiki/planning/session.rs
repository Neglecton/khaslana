//! 一次规划只创建一个执行器。纠错和子树补全沿用已核对的证据，不再扫描或重放整个仓库。
use std::cell::RefCell;
use std::sync::Arc;

use super::*;
use crate::ai::commit_tools::{CommitReadOnlyTools, CommitToolsConfig};

pub(super) struct Session<'a> {
    pub repo_path: &'a Path,
    pub config: &'a PlanConfig,
    pub split: Option<split::Target>,
    pub runtime: WikiLoop<'a>,
}

impl Session<'_> {
    fn request_config(&self) -> &PlanConfig {
        self.split.as_ref().map_or(self.config, |target| &target.config)
    }

    fn messages(&self) -> Result<Vec<AgentChatMessage>> {
        let WikiLoop { options, languages, .. } = &self.runtime;
        match &self.split {
            Some(target) => target.messages(*languages, options),
            None => prompt::messages(self.config, *languages, options),
        }
    }

    fn stage(&self, step: u8, message: String) {
        let options = self.runtime.options;
        if let Some(activity) = &options.activity {
            activity(WikiPlanActivity::Stage { step, done: 0, total: 1, message: message.clone() });
        }
        if let Some(progress) = &options.progress { progress(message); }
    }

    fn verify(&self, head: &WikiHead) -> Result<()> {
        checkpoint(&self.runtime.options.policy, self.runtime.cancelled)?;
        head.verify(self.repo_path)
    }

    pub fn run(
        &self, commit: &str, snapshot_db: Option<&Path>, graph: &RepoClusterGraph,
        previous: &WikiCatalog, pages: &[WikiPageRecord],
    ) -> Result<PlanPreview> {
        let WikiLoop { options, languages, cancelled, client } = &self.runtime;
        let policy = &options.policy;
        self.config.validate()?;
        self.stage(0, encode(msg::PREPARING, &[]));
        checkpoint(policy, cancelled)?;
        let head = WikiHead::read(self.repo_path)?;
        if head.paused || head.oid != commit || (!graph.commit_oid.is_empty() && graph.commit_oid != commit) {
            return Err(error(msg::SOURCE));
        }
        let repo = GitService::open_repository(self.repo_path)?;
        let request_config = self.request_config();
        evidence::validate_scope(&repo, commit, request_config, policy, cancelled)?;
        let tree = repo.find_commit(crate::git::object_id::full_oid(repo.object_format(), commit)?)?.tree()?;
        let mut draft = PlanPreview::begin(self.repo_path, head.clone(), previous, pages, self.config, languages.output, policy,
            self.split.as_ref().map(|target| target.slug.as_str()))?;
        if policy.is_restricted() { draft.warnings.push(encode(msg::LIMITED, &[])); }
        if snapshot_db.is_none() { draft.warnings.push(encode(msg::NO_INDEX, &[])); }
        let service = GitService::new(
            Arc::new(crate::credentials::PromptCredentialProvider::memory_only(|_| Ok(None))),
            Arc::new(crate::git::NoopProgress),
        );
        let budget = options.preferences.page;
        // 沿用启动任务时选定的快照目录，避免切换数据目录后误用另一处索引。执行器仍按仓库和提交反查并比对完整路径。
        let data_dir = snapshot_db.and_then(|db| db.ancestors().nth(4)).map(Path::to_owned);
        let mut executor = CommitReadOnlyTools::new(self.repo_path.to_owned(), commit.into(), snapshot_db.map(Path::to_owned), data_dir,
            CommitToolsConfig { max_result_chars: budget.max_result_chars, block_sensitive_paths: true });
        executor.set_wiki_policy(policy.clone());
        executor.configure_wiki_tools(languages.system);
        let tools = executor.configure_planning();
        let messages = self.messages()?;
        let evidence = RefCell::new(Evidence::default());
        self.stage(1, encode(msg::EXPLORING, &[]));
        let mut final_request = None;
        let first = self.runtime.plan(messages, &tools, budget, |call, cap| {
            executor.set_wiki_result_limit(cap);
            executor.dispatch_in(&service, &repo, &call.name, &call.arguments, cancelled, languages.system)
        }, |tool, content| evidence.borrow_mut().observe(&tree, policy, tool, content), || {
            self.verify(&head)?;
            let mut evidence = evidence.borrow_mut();
            if evidence.files.is_empty() { return Err(error(msg::NO_EVIDENCE)); }
            self.stage(2, encode(msg::ORGANIZING, &[]));
            let request = if self.split.is_some() {
                let instruction = match languages.system {
                    Language::ZhCn => "探索结束。只交当前章节下可独立成文的直接子页，使用已查证的路径。",
                    Language::En => "Exploration complete. Return only independent direct child pages of this chapter using verified paths.",
                };
                json!({"final":instruction,"file_hints":evidence.hints(12_000)}).to_string()
            } else {
                evidence.offer_pages(&tree, previous, pages, policy, &draft.plan_id[..8], cancelled)?;
                prompt::final_request(&evidence, languages.system, client.max_output_tokens())
            };
            final_request = Some(request.clone());
            Ok(request)
        }, || self.verify(&head));
        self.verify(&head)?;
        let evidence = evidence.into_inner();
        // 只有最终目录触及输出上限才允许改为精简骨架。探索和网络错误不冒充格式错误。
        let initial = match first {
            Err(err) if final_request.is_some() && err.is_message(crate::ai::client::AgentStreamError::OUTPUT_LIMIT_KEY) => Err(err),
            other => Ok(other?.ok_or_else(|| error(msg::REQUEST))?),
        };
        let request = final_request.ok_or_else(|| error(msg::REQUEST))?;
        let mut retries = options.preferences.outline_retries;
        let mut plan = self.complete(&head, &evidence, &request, Some(initial), &mut retries)?;
        for index in 0..plan.nodes.len() {
            let node = &plan.nodes[index];
            if node.expand.is_empty() { continue; }
            self.stage(2, encode(msg::EXPANDING, &[("title", &node.title)]));
            let group = evidence.for_group(&node.expand, &plan.reused);
            let request = prompt::subtree(&plan, node, &group, languages.system);
            let subtree = self.complete(&head, &group, &request, None, &mut retries)?;
            plan.attach(index, subtree).map_err(|failure| failure.error)?;
        }
        self.verify(&head)?;
        self.stage(3, encode(msg::CHECKING, &[]));
        if evidence.limited || options.stats().finish_reason.is_some() { draft.warnings.push(encode(msg::BUDGET, &[])); }
        draft.finish(plan, evidence, languages.output)?;
        self.verify(&head)?;
        Ok(draft)
    }

    fn complete(
        &self, head: &WikiHead, evidence: &Evidence, request: &str, mut initial: Option<Result<String>>, retries: &mut usize,
    ) -> Result<contract::Plan> {
        let subtree = initial.is_none();
        let options = self.runtime.options;
        let languages = self.runtime.languages;
        let mut correction: Option<String> = None;
        loop {
            self.verify(head)?;
            let result = if let Some(first) = initial.take() { first } else {
                let mut messages = self.messages()?;
                // 约束与最终请求都放在不可裁掉的前两条消息内，避免小窗口移除子树目标。
                if let AgentChatMessage::System(system) = &mut messages[0] {
                    if let Some(hint) = &correction { system.push('\n'); system.push_str(hint); }
                }
                if let AgentChatMessage::User(payload) = &mut messages[1] {
                    let mut data: serde_json::Value = serde_json::from_str(payload).map_err(|_| error(msg::CONFIG))?;
                    data["task"] = serde_json::from_str(request).map_err(|_| error(msg::CONFIG))?;
                    *payload = data.to_string();
                }
                self.runtime.plain_guarded(messages, correction.is_some(), true, || self.verify(head))
                    .and_then(|raw| raw.ok_or_else(|| error(msg::REQUEST)))
            };
            self.verify(head)?;
            let (err, hint) = match result {
                Ok(raw) => match contract::parse(&raw, evidence, self.request_config(), &options.policy, subtree) {
                    Ok(plan) => {
                        if let Some(target) = &self.split { target.check(&plan)?; }
                        return Ok(plan);
                    }
                    Err(failure) if self.split.is_some() && failure.kind == "empty_plan" => return Err(error(msg::SPLIT_ITEMS)),
                    Err(failure) => {
                        tracing::warn!(target: "khaslana::wiki", kind = failure.kind, "Wiki 目录建议未通过校验");
                        let hint = failure.correction(languages.system);
                        (failure.error, hint)
                    }
                },
                Err(err) if err.is_message(crate::ai::client::AgentStreamError::OUTPUT_LIMIT_KEY) => {
                    let message = if self.split.is_some() { msg::SPLIT_SHORTEN } else { msg::SHORTEN };
                    (err, text_in(languages.system, message).to_owned())
                }
                Err(err) => return Err(err),
            };
            if *retries == 0 { return Err(err); }
            *retries -= 1;
            correction = Some(hint);
            let attempt = (options.preferences.outline_retries - *retries).to_string();
            self.stage(2, encode(msg::CORRECTING, &[("attempt", &attempt)]));
        }
    }
}
